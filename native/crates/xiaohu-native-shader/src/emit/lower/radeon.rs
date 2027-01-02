//! What the lowering does for a Radeon alone ([`super::super::radeon`], `CURES`).
//!
//! **Ways out of loops.** Every loop has a limit, and a lane at it left the program from the loop's latch. AMD's compiler keeps the registers of
//! all that is behind the loop apart for that way out. Where the latch is a block with one way in, the branch there counts, and a lane at the
//! limit takes the loop's own way out. It says so in a word of the thread's ([`Lower::stuck_flag`]): the loops around then end at their next round
//! too, so that what comes behind a limit stays bounded.
//!
//! **Scalar reads.** The console's range check gives zero past a buffer's end. A root view of the host's has no end, and an RX 9000 stops at a
//! scalar read of memory nobody has: an offset the code computes is looked at first, and one past any buffer reads zero.

use std::collections::HashSet;

use super::super::bitcode::{Bin, pred};
use super::super::radeon;
use super::{LaneExit, Lower, V};
use crate::native::RootType;
use crate::resource::Source;

/// The bytes of a root constant buffer the host may read.
const CONSTANTS: u32 = 1 << 16;
/// Offsets from here on are ones below zero.
const NEGATIVE: u32 = 1 << 31;

impl Lower<'_> {
    /// The condition of block `b`'s branch with the iteration of the loop it ends counted in, where the way back is through a latch of its own
    /// ([`Self::own_latch`]); `None` where it is not.
    pub(super) fn counted_out(&mut self, b: usize, cond: V, taken: usize, not_taken: usize) -> Option<V> {
        if !radeon::has(radeon::CURES) {
            return None;
        }
        // (`stays`: the condition is the one to stay in the loop.)
        let (h, latch, stays) = match (self.own_latch(b, taken, not_taken), self.own_latch(b, not_taken, taken)) {
            (Some(h), _) => (h, taken, true),
            (None, Some(h)) => (h, not_taken, false),
            _ => return None,
        };
        let c = self.cur;
        let (count, _) = self.counters[&h];
        let (one, zero, no) = (self.s.m.i32(1), self.s.m.i32(0), self.s.m.bool(false));
        let next = self.s.m.bin(c, Bin::Add, count, one);
        let limit = self.iteration_limit();
        let over = self.s.m.cmp(c, pred::IUGE, next, limit);
        let flag = self.stuck_flag();
        let said = self.s.m.load(c, flag);
        let was = self.s.m.cmp(c, pred::NE, said, zero);
        let halt = self.s.m.bin(c, Bin::Or, over, was);
        let stopped = if stays { self.s.m.select(c, cond, halt, no) } else { self.s.m.select(c, cond, no, halt) };
        if super::super::loop_report() {
            let at = self.begin_guarded(Some(stopped));
            let offset = self.x.p.blocks[h].offset as u32;
            self.s.report_loop(self.cur, super::super::by_hash::current_hash(), offset);
            self.end_guarded(at, &[]);
        }
        let c = self.cur;
        let says = self.s.m.select(c, stopped, one, said);
        self.s.m.store(c, flag, says);
        self.counted_ahead.insert(latch, next);
        Some(if stays { self.s.m.select(c, halt, no, cond) } else { self.s.m.bin(c, Bin::Or, cond, halt) })
    }

    /// The header of the loop whose latch is `latch`, if that has block `from` alone before it and `other`, where the branch there goes else, lies
    /// outside the loop.
    fn own_latch(&self, from: usize, latch: usize, other: usize) -> Option<usize> {
        if latch == from || self.rpo[other] <= self.rpo[from] {
            return None;
        }
        let LaneExit::Jump(h) = self.x.st.exits[latch] else { return None };
        if !self.counters.contains_key(&h) || self.rpo[h] > self.rpo[latch] || h == latch {
            return None;
        }
        let before = |n: usize| self.x.p.blocks[n].preds.iter().copied().filter(|&q| self.block[q].is_some());
        if before(latch).any(|q| q != from) {
            return None;
        }
        let mut inside: HashSet<usize> = [h, latch].into();
        let mut work = vec![latch];
        while let Some(n) = work.pop() {
            work.extend(before(n).filter(|&q| inside.insert(q)));
        }
        (!inside.contains(&other)).then_some(h)
    }

    fn stuck_flag(&mut self) -> V {
        if let Some(flag) = self.stuck {
            return flag;
        }
        let zero = self.s.m.i32(0);
        let flag = self.s.m.private_global("loop_stuck", zero);
        self.stuck = Some(flag);
        flag
    }

    /// A computed row of a constant buffer, held to the 4096 there are. AMD's compiler (32.0.32031.5009, RDNA 4) makes the row `(16 * n - 16) >> 4` into
    /// `(n & 0xfffffff) + 0xfffffff` and shifts that left by 4 as 64 bits: the carry stays, the scalar read goes 4 GiB past the buffer, and the card
    /// stops for good. The mask behind the sum takes the carry out. (On that card alone: [`radeon::holds_rows`].)
    pub(super) fn row_within(&mut self, row: V) -> V {
        if !radeon::holds_rows() || matches!(row, V::Const(_)) {
            return row;
        }
        let last = self.s.m.i32(CONSTANTS / 16 - 1);
        self.s.m.bin(self.cur, Bin::And, row, last)
    }

    /// Whether a scalar read at `addr` of what `src` names is looked at first: one through a root view, at an offset the code computes.
    pub(super) fn is_held(&self, src: &Source, addr: V) -> bool {
        radeon::holds_scalar_reads()
            && !matches!(addr, V::Const(_))
            && matches!(src, Source::Built { address, .. }
                if self.x.native.layout.get(address.param).is_some_and(|p| p.root == RootType::Descriptor))
    }

    /// `count` dwords at `addr` of raw view `h`: zero where the offset is one below zero.
    pub(super) fn held_view_words(&mut self, h: V, shift: Option<V>, addr: V, count: u32) -> Vec<V> {
        let last = self.s.m.i32(NEGATIVE - 4 * count);
        let inside = self.s.m.cmp(self.cur, pred::IULE, addr, last);
        let at = self.begin_guarded(Some(inside));
        let mut words = Vec::with_capacity(count as usize);
        self.raw_load_dwords(self.cur, h, addr, shift, count, &mut words);
        self.or_zero(at, words)
    }

    /// `count` dwords at `addr` of constant buffer `h`: zero for each past its [`CONSTANTS`]. `rooted` as for [`Self::cbuffer_dword`].
    pub(super) fn held_constants(&mut self, h: V, addr: V, count: u32, rooted: bool) -> Vec<V> {
        let whole = self.s.m.i32(!3);
        let first = self.s.m.bin(self.cur, Bin::And, addr, whole);
        let end = self.s.m.i32(CONSTANTS);
        let inside = self.s.m.cmp(self.cur, pred::IULT, first, end);
        let at = self.begin_guarded(Some(inside));
        let zero = self.s.m.i32(0);
        let mut words = Vec::with_capacity(count as usize);
        for k in 0..count {
            let by = self.s.m.i32(4 * k);
            let a = self.s.m.bin(self.cur, Bin::Add, first, by);
            // (No sum wraps: the first lies below the end.)
            let has = self.s.m.cmp(self.cur, pred::IULT, a, end);
            let safe = self.s.m.select(self.cur, has, a, first);
            let x = self.cbuffer_dword(h, safe, rooted);
            words.push(self.s.m.select(self.cur, has, x, zero));
        }
        self.or_zero(at, words)
    }

    fn or_zero(&mut self, at: Option<(usize, usize)>, words: Vec<V>) -> Vec<V> {
        let zero = self.s.m.i32(0);
        let pairs: Vec<(V, V)> = words.into_iter().map(|w| (w, zero)).collect();
        self.end_guarded(at, &pairs)
    }
}
