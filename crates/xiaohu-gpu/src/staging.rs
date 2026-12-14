//! Upload memory for bytes the CPU sends to buffers in the card's memory.
//! A user cuts a piece of `n` bytes, writes the bytes into it, and queues a
//! copy out of it; the submission that takes the copy marks the piece taken
//! by its number. Pieces are cut from arenas of [`ARENA`] bytes, and an arena
//! is cut from again once nothing waits in it and the highest submission
//! that took a piece of it has finished. A piece of more than
//! [`ARENA_PIECE_MOST`] bytes is an upload buffer of its own, which the
//! caller retires once its copy is on a queue.
//!
//! Each user keeps its own [`Staging`] behind its own lock (the buffer
//! objects' uploads, `crate::shadow`; the fed heap, `crate::heapfeed`): the
//! arenas are written only under it.
//!
//! The lock protects the arenas; the host's call that makes upload memory is
//! made with no lock held, since the submitting thread waits for the users'
//! locks. So [`Staging::cut`] never makes memory: where no arena has room
//! and none is free, or the piece is a buffer of its own, it says what is
//! wanted ([`Want`]). The user lets its lock go, has it made
//! ([`Want::make`]), takes the lock again and cuts the piece from what was
//! made ([`Staging::cut_with`]). An arena made by a thread that another
//! thread's arena overtook meanwhile is a spare. Idle spares go back
//! after the load ([`Staging::trim`]).
//!
//! What the users keep for it: a piece's bytes are read and its copy queued
//! in one section of the user's lock, the cut included, so that a later
//! copy holds later bytes whichever threads make them.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;

pub(crate) const IN_FLIGHT_SLOTS: usize = 64;
const SLOT_FREE: u64 = 0;
const SLOT_COPYING: u64 = 1;
const SLOT_WAITERS: u64 = 2;
const SLOT_STATE_MASK: u64 = 3;

struct InFlightSlot {
    from: AtomicUsize,
    to: AtomicUsize,
    /// Packed `(generation << 2) | state`, where `state` is `SLOT_FREE`,
    /// `SLOT_COPYING`, or `SLOT_WAITERS`. Generation prevents ABA on waits.
    state: AtomicU64,
}

impl InFlightSlot {
    const fn new() -> Self {
        Self {
            from: AtomicUsize::new(0),
            to: AtomicUsize::new(0),
            state: AtomicU64::new(SLOT_FREE),
        }
    }
}

/// Zero-allocation 64-slot synchronizer for unlocked staging copies: callers
/// claim a slot under the staging mutex, perform the copy unlocked, and mark
/// completion with one atomic swap (touching `wake_mu`/`wake_cv` only when a
/// waiter actually parked).
pub(crate) struct InFlightTable {
    slots: [InFlightSlot; IN_FLIGHT_SLOTS],
    /// Lock-free mirror of active slot indices so TLS feed lanes can check
    /// for concurrent large copies with one Acquire load and zero `FEED` lock.
    active_bits: AtomicU64,
    wake_mu: Mutex<()>,
    wake_cv: Condvar,
}

impl InFlightTable {
    pub(crate) const fn new() -> Self {
        Self {
            slots: [const { InFlightSlot::new() }; IN_FLIGHT_SLOTS],
            active_bits: AtomicU64::new(0),
            wake_mu: Mutex::new(()),
            wake_cv: Condvar::new(),
        }
    }

    /// Lock-free check: waits for any active in-flight copy overlapping `[from, to)`.
    /// Fast path is one Acquire load (`== 0`) when no large unlocked copy is active.
    #[inline]
    pub(crate) fn wait_overlapping_lockfree(&self, from: usize, to: usize) {
        if self.active_bits.load(Ordering::Acquire) == 0 {
            return;
        }
        self.wait_overlapping_lockfree_slow(from, to);
    }

    #[cold]
    #[inline(never)]
    fn wait_overlapping_lockfree_slow(&self, from: usize, to: usize) {
        loop {
            let mut bits = self.active_bits.load(Ordering::Acquire);
            if bits == 0 {
                return;
            }
            let mut waited = false;
            while bits != 0 {
                let idx = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let cur = self.slots[idx].state.load(Ordering::Acquire);
                if (cur & SLOT_STATE_MASK) == SLOT_FREE {
                    continue;
                }
                let s_from = self.slots[idx].from.load(Ordering::Relaxed);
                let s_to = self.slots[idx].to.load(Ordering::Relaxed);
                if s_from < to && from < s_to {
                    self.wait_slot(idx, cur >> 2);
                    waited = true;
                    break;
                }
            }
            if !waited {
                return;
            }
        }
    }

    /// Reaps finished slots from `active_mask` and returns the first still-active
    /// slot overlapping `[from, to)`, if any. Called under the owner's mutex.
    #[inline]
    pub(crate) fn reap_and_find_overlap(&self, active_mask: &mut u64, from: usize, to: usize) -> Option<(usize, u64)> {
        let mut bits = *active_mask;
        while bits != 0 {
            let idx = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let cur = self.slots[idx].state.load(Ordering::Acquire);
            if (cur & SLOT_STATE_MASK) == SLOT_FREE {
                *active_mask &= !(1u64 << idx);
                continue;
            }
            let s_from = self.slots[idx].from.load(Ordering::Relaxed);
            let s_to = self.slots[idx].to.load(Ordering::Relaxed);
            if s_from < to && from < s_to {
                return Some((idx, cur >> 2));
            }
        }
        None
    }

    /// Reaps finished slots and collects all still-active `(idx, gen)` into `out`.
    /// Called under the owner's mutex.
    pub(crate) fn collect_active(&self, active_mask: &mut u64, out: &mut [(usize, u64); IN_FLIGHT_SLOTS]) -> usize {
        let mut count = 0usize;
        let mut bits = *active_mask;
        while bits != 0 {
            let idx = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let cur = self.slots[idx].state.load(Ordering::Acquire);
            if (cur & SLOT_STATE_MASK) == SLOT_FREE {
                *active_mask &= !(1u64 << idx);
                continue;
            }
            out[count] = (idx, cur >> 2);
            count += 1;
        }
        count
    }

    /// Claims a free slot for `[from, to)`. Called under the owner's mutex.
    pub(crate) fn claim(&self, active_mask: &mut u64, from: usize, to: usize) -> Option<(usize, u64)> {
        if *active_mask == u64::MAX {
            let mut bits = *active_mask;
            while bits != 0 {
                let idx = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if (self.slots[idx].state.load(Ordering::Acquire) & SLOT_STATE_MASK) == SLOT_FREE {
                    *active_mask &= !(1u64 << idx);
                }
            }
            if *active_mask == u64::MAX {
                return None;
            }
        }
        let idx = (!*active_mask).trailing_zeros() as usize;
        let slot = &self.slots[idx];
        let prev = slot.state.load(Ordering::Relaxed);
        let next_gen = (prev >> 2).wrapping_add(1);
        slot.from.store(from, Ordering::Relaxed);
        slot.to.store(to, Ordering::Relaxed);
        slot.state.store((next_gen << 2) | SLOT_COPYING, Ordering::Release);
        self.active_bits.fetch_or(1u64 << idx, Ordering::Release);
        *active_mask |= 1u64 << idx;
        Some((idx, next_gen))
    }

    /// Marks slot `(idx, expected_gen)` complete without acquiring the owner's mutex.
    /// Only touches `wake_mu`/`wake_cv` if a waiter actually parked on this slot.
    #[inline]
    pub(crate) fn finish(&self, idx: usize, expected_gen: u64) {
        let prev = self.slots[idx]
            .state
            .swap((expected_gen << 2) | SLOT_FREE, Ordering::AcqRel);
        self.active_bits.fetch_and(!(1u64 << idx), Ordering::Release);
        if (prev & SLOT_STATE_MASK) == SLOT_WAITERS {
            let _g = self.wake_mu.lock().unwrap_or_else(|e| e.into_inner());
            self.wake_cv.notify_all();
        }
    }

    /// Waits outside the owner's mutex until slot `idx` finishes generation `expected_gen`.
    pub(crate) fn wait_slot(&self, idx: usize, expected_gen: u64) {
        let slot = &self.slots[idx];
        let cur = slot.state.load(Ordering::Acquire);
        if (cur >> 2) != expected_gen || (cur & SLOT_STATE_MASK) == SLOT_FREE {
            return;
        }
        let mut guard = self.wake_mu.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let cur = slot.state.load(Ordering::Acquire);
            if (cur >> 2) != expected_gen || (cur & SLOT_STATE_MASK) == SLOT_FREE {
                return;
            }
            if (cur & SLOT_STATE_MASK) == SLOT_COPYING
                && slot
                    .state
                    .compare_exchange(cur, (expected_gen << 2) | SLOT_WAITERS, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
            {
                continue;
            }
            guard = self.wake_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Bytes of an upload arena.
const ARENA: u64 = 16 << 20;
/// An upload of more than this gets a buffer of its own.
const ARENA_PIECE_MOST: u64 = 4 << 20;
const IDLE_MS: u64 = 5_000;
/// Spare-arena idle timeout under `XIAOHU_VRAM_WATERMARKS` `low_reserve` (1 s).
const LOW_RESERVE_IDLE_MS: u64 = 1_000;

/// Effective spare-arena idle timeout (ms) given the two lock-free VRAM
/// watermarks: `0` under `trim_pressure` (release reusable spares immediately),
/// `1000 ms` under `low_reserve`, and the original `5000 ms` otherwise.
#[inline]
const fn effective_idle_ms(trim_pressure: bool, low_reserve: bool) -> u64 {
    if trim_pressure {
        0
    } else if low_reserve {
        LOW_RESERVE_IDLE_MS
    } else {
        IDLE_MS
    }
}

/// Upload memory cut for one upload: the CPU writes the piece, and the
/// copy of the submission that takes it reads it.
pub(crate) struct Piece {
    pub(crate) buffer: ID3D12Resource,
    /// Where the piece begins in `buffer`.
    pub(crate) offset: u64,
    /// Where the CPU writes it (`buffer`'s mapping at `offset`).
    pub(crate) data: *mut u8,
    /// The arena it was cut from; none for a buffer of its own.
    pub(crate) arena: Option<usize>,
}

/// Like [`Piece`], but avoids cloning the arena's `ID3D12Resource` per cut:
/// arena pieces set `own = None` and `arena = Some(i)`, and the caller clones
/// each referenced arena buffer once per submission via [`Staging::arena_buffer`].
pub(crate) struct RawPiece {
    pub(crate) own: Option<ID3D12Resource>,
    pub(crate) offset: u64,
    pub(crate) data: *mut u8,
    pub(crate) arena: Option<usize>,
}

/// One arena of upload memory.
struct Arena {
    buffer: ID3D12Resource,
    data: *mut u8,
    /// Bytes cut since it was last (re)started.
    used: u64,
    usage: Usage,
}

#[derive(Default)]
struct Usage {
    /// Pieces cut and not yet taken by a submission.
    waiting: u32,
    /// The highest submission that took a piece of it: it is used again
    /// once that one has finished and nothing waits in it.
    sent_in: u64,
    idle_since: Option<u64>,
}

impl Usage {
    fn reusable(&self, finished: u64) -> bool {
        self.waiting == 0 && self.sent_in <= finished
    }

    fn expired_after(&mut self, finished: u64, now: u64, idle_ms: u64) -> bool {
        if !self.reusable(finished) {
            return false;
        }
        if idle_ms == 0 {
            return true;
        }
        now.saturating_sub(*self.idle_since.get_or_insert(now)) >= idle_ms
    }

    #[cfg(test)]
    fn expired(&mut self, finished: u64, now: u64) -> bool {
        self.expired_after(finished, now, IDLE_MS)
    }
}

/// A user's arenas.
pub(crate) struct Staging {
    // Keep indices stable while queued pieces still refer to them.
    arenas: Vec<Option<Arena>>,
    /// The arena pieces are cut from now.
    current: Option<usize>,
    /// The name its arenas are given on the host.
    name: &'static str,
    /// Told of every upload buffer made: whether an arena, and its bytes.
    made: fn(bool, u64),
}

// SAFETY: the arenas' mappings are written only by the holder of the
// `Staging` (each user keeps it behind its own lock); D3D12 objects are
// free-threaded.
unsafe impl Send for Staging {}

impl Staging {
    /// No arenas yet. `name`: what its arenas are called on the host;
    /// `made`: told of each upload buffer made (whether an arena, bytes).
    pub(crate) const fn new(name: &'static str, made: fn(bool, u64)) -> Staging {
        Staging { arenas: Vec::new(), current: None, name, made }
    }

    /// Upload memory for `len` bytes: from an arena, or a buffer of its own
    /// over [`ARENA_PIECE_MOST`]. Makes nothing: where that takes upload
    /// memory not yet made, what is wanted, which the caller makes with its
    /// lock let go and cuts from with [`Staging::cut_with`].
    #[inline]
    pub(crate) fn cut(&mut self, len: u64) -> Result<Piece, Want> {
        if len > ARENA_PIECE_MOST {
            return Err(Want { len, own: true, name: self.name, made: self.made });
        }
        if crate::perf_flags::heapfeed_trim_fast() {
            let piece = (len.max(1) + 15) & !15;
            if let Some(i) = self.current
                && let Some(a) = self.arenas[i].as_mut()
                && a.used + piece <= ARENA
            {
                let at = a.used;
                a.used = at + piece;
                a.usage.waiting += 1;
                a.usage.idle_since = None;
                // SAFETY: inside the arena's mapping (`ARENA` bytes).
                return Ok(Piece {
                    buffer: a.buffer.clone(),
                    offset: at,
                    data: unsafe { a.data.add(at as usize) },
                    arena: Some(i),
                });
            }
            return self.cut_slow(len, piece);
        }
        let (name, made) = (self.name, self.made);
        let want = |own| Want { len, own, name, made };
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            let finished = crate::host::finished();
            let free = self
                .arenas
                .iter()
                .position(|a| a.as_ref().is_some_and(|a| a.usage.reusable(finished)));
            let Some(i) = free else {
                return Err(want(false));
            };
            self.arenas[i].as_mut().unwrap().used = 0;
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    #[cold]
    fn cut_slow(&mut self, len: u64, piece: u64) -> Result<Piece, Want> {
        let finished = crate::host::finished();
        let free = self
            .arenas
            .iter()
            .position(|a| a.as_ref().is_some_and(|a| a.usage.reusable(finished)));
        let Some(i) = free else {
            return Err(Want { len, own: false, name: self.name, made: self.made });
        };
        self.arenas[i].as_mut().unwrap().used = 0;
        self.current = Some(i);
        Ok(self.cut_current(piece))
    }

    /// Upload memory for `len` bytes from `made` (a [`Want`]'s, made with
    /// no lock held): a buffer of its own is the piece; an arena is added
    /// to the arenas, becomes the current one if that has no room for the
    /// piece, and the piece is cut from the current one. `Err(made)`, with
    /// nothing changed, where `made` cannot hold the piece (an arena for a
    /// piece over [`ARENA_PIECE_MOST`], a buffer of its own shorter than
    /// `len`): never for the `len` of the [`Want`] it was made for. The
    /// caller drops it with its lock let go.
    pub(crate) fn cut_with(&mut self, len: u64, made: Made) -> Result<Piece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            return Ok(Piece { buffer: made.buffer, offset: 0, data: made.data, arena: None });
        }
        if len > ARENA_PIECE_MOST {
            return Err(made);
        }
        let arena = Some(Arena { buffer: made.buffer, data: made.data, used: 0, usage: Usage::default() });
        let i = self.arenas.iter().position(Option::is_none).unwrap_or(self.arenas.len());
        if i == self.arenas.len() {
            self.arenas.push(arena);
        } else {
            self.arenas[i] = arena;
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    /// [`Staging::cut_with`] of `made` where there is some and it holds the
    /// piece, else [`Staging::cut`]. What of `made` is not used stays in it,
    /// for the caller to drop with its lock let go.
    pub(crate) fn cut_from(&mut self, len: u64, made: &mut Option<Made>) -> Result<Piece, Want> {
        match made.take().map(|m| self.cut_with(len, m)) {
            Some(Ok(piece)) => Ok(piece),
            Some(Err(m)) => {
                *made = Some(m);
                self.cut(len)
            }
            None => self.cut(len),
        }
    }

    /// Like [`Staging::cut_from`], returning a [`RawPiece`] without COM
    /// `AddRef` on arena cuts.
    #[inline]
    pub(crate) fn cut_from_raw(&mut self, len: u64, made: &mut Option<Made>) -> Result<RawPiece, Want> {
        if made.is_none() {
            return self.cut_raw(len);
        }
        match made.take().map(|m| self.cut_with_raw(len, m)) {
            Some(Ok(piece)) => Ok(piece),
            Some(Err(m)) => {
                *made = Some(m);
                self.cut_raw(len)
            }
            None => self.cut_raw(len),
        }
    }

    #[inline]
    fn cut_raw(&mut self, len: u64) -> Result<RawPiece, Want> {
        if len > ARENA_PIECE_MOST {
            return Err(Want { len, own: true, name: self.name, made: self.made });
        }
        if crate::perf_flags::heapfeed_trim_fast() {
            let piece = (len.max(1) + 15) & !15;
            if let Some(i) = self.current
                && let Some(a) = self.arenas[i].as_mut()
                && a.used + piece <= ARENA
            {
                let at = a.used;
                a.used = at + piece;
                a.usage.waiting += 1;
                a.usage.idle_since = None;
                // SAFETY: inside the arena's mapping (`ARENA` bytes).
                return Ok(RawPiece { own: None, offset: at, data: unsafe { a.data.add(at as usize) }, arena: Some(i) });
            }
            return self.cut_raw_slow(len, piece);
        }
        let (name, made) = (self.name, self.made);
        let want = |own| Want { len, own, name, made };
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            let finished = crate::host::finished();
            let free = self
                .arenas
                .iter()
                .position(|a| a.as_ref().is_some_and(|a| a.usage.reusable(finished)));
            let Some(i) = free else {
                return Err(want(false));
            };
            self.arenas[i].as_mut().unwrap().used = 0;
            self.current = Some(i);
        }
        Ok(self.cut_current_raw(piece))
    }

    #[cold]
    fn cut_raw_slow(&mut self, len: u64, piece: u64) -> Result<RawPiece, Want> {
        let finished = crate::host::finished();
        let free = self
            .arenas
            .iter()
            .position(|a| a.as_ref().is_some_and(|a| a.usage.reusable(finished)));
        let Some(i) = free else {
            return Err(Want { len, own: false, name: self.name, made: self.made });
        };
        self.arenas[i].as_mut().unwrap().used = 0;
        self.current = Some(i);
        Ok(self.cut_current_raw(piece))
    }

    fn cut_with_raw(&mut self, len: u64, made: Made) -> Result<RawPiece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            return Ok(RawPiece { own: Some(made.buffer), offset: 0, data: made.data, arena: None });
        }
        if len > ARENA_PIECE_MOST {
            return Err(made);
        }
        let arena = Some(Arena { buffer: made.buffer, data: made.data, used: 0, usage: Usage::default() });
        let i = self.arenas.iter().position(Option::is_none).unwrap_or(self.arenas.len());
        if i == self.arenas.len() {
            self.arenas.push(arena);
        } else {
            self.arenas[i] = arena;
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            self.current = Some(i);
        }
        Ok(self.cut_current_raw(piece))
    }

    fn has_room(&self, piece: u64) -> bool {
        self.current.is_some_and(|i| self.arenas[i].as_ref().unwrap().used + piece <= ARENA)
    }

    /// A piece of `piece` bytes (on 16) from the current arena, which has
    /// room for it.
    fn cut_current(&mut self, piece: u64) -> Piece {
        let i = self.current.expect("an arena with room is current");
        let a = self.arenas[i].as_mut().unwrap();
        let at = a.used;
        a.used += piece;
        a.usage.waiting += 1;
        a.usage.idle_since = None;
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        Piece { buffer: a.buffer.clone(), offset: at, data: unsafe { a.data.add(at as usize) }, arena: Some(i) }
    }

    fn cut_current_raw(&mut self, piece: u64) -> RawPiece {
        let i = self.current.expect("an arena with room is current");
        let a = self.arenas[i].as_mut().unwrap();
        let at = a.used;
        a.used += piece;
        a.usage.waiting += 1;
        a.usage.idle_since = None;
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        RawPiece { own: None, offset: at, data: unsafe { a.data.add(at as usize) }, arena: Some(i) }
    }

    /// The upload resource of arena `index` (guaranteed present while any cut
    /// from it has `waiting > 0`).
    pub(crate) fn arena_buffer(&self, index: usize) -> &ID3D12Resource {
        &self.arenas[index].as_ref().expect("live arena").buffer
    }

    /// Number of arena slots currently allocated.
    pub(crate) fn arena_slots(&self) -> usize {
        self.arenas.len()
    }

    /// A piece cut from arena `arena` (a [`Piece`]'s) is taken by
    /// submission `number`: the arena is used again once that one has
    /// finished. Nothing for a buffer of its own.
    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {
        self.taken_n(arena, 1, number);
    }

    /// `pieces` cuts from arena `arena` are taken by submission `number`.
    pub(crate) fn taken_n(&mut self, arena: Option<usize>, pieces: u32, number: u64) {
        if let Some(i) = arena {
            let usage = &mut self.arenas[i].as_mut().unwrap().usage;
            usage.waiting = usage.waiting.saturating_sub(pieces);
            usage.sent_in = usage.sent_in.max(number);
        }
    }

    /// Takes spare arenas no upload has used for a while. Keep the current
    /// arena ready for the next cut. The caller drops the returned buffers
    /// outside its lock.
    pub(crate) fn trim(&mut self, finished: u64, now: u64) -> Vec<ID3D12Resource> {
        let trim_pressure = crate::cardmem::trim_pressure();
        let low_reserve = crate::cardmem::low_reserve();
        let idle_ms = effective_idle_ms(trim_pressure, low_reserve);
        let mut released = Vec::new();
        for (i, slot) in self.arenas.iter_mut().enumerate() {
            if Some(i) != self.current && slot.as_mut().is_some_and(|a| a.usage.expired_after(finished, now, idle_ms)) {
                released.push(slot.take().unwrap().buffer);
            }
        }
        if (trim_pressure || low_reserve) && !released.is_empty() {
            crate::cardmem::note_watermark_saved(
                crate::cardmem::WatermarkConsumer::Staging,
                (released.len() as u64).saturating_mul(ARENA),
            );
        }
        released
    }
}

/// Upload memory a [`Staging::cut`] wants made: an arena, or a buffer of
/// its own of `len` bytes.
pub(crate) struct Want {
    len: u64,
    own: bool,
    name: &'static str,
    made: fn(bool, u64),
}

impl Want {
    /// Makes it on the host, with no lock of the user's held (the host's
    /// call may wait). `None` if the host made no upload buffer.
    pub(crate) fn make(self) -> Option<Made> {
        let host = host()?;
        let bytes = if self.own { self.len } else { ARENA };
        let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Upload, bytes)?;
        if !self.own {
            let name = self.name;
            crate::host::name(&buffer, || name.into());
        }
        (self.made)(!self.own, bytes);
        Some(Made { buffer, data, own: self.own, len: bytes })
    }
}

/// Upload memory made for a [`Want`], for [`Staging::cut_with`].
pub(crate) struct Made {
    buffer: ID3D12Resource,
    data: *mut u8,
    own: bool,
    len: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spare_waits_for_every_piece_and_its_last_submission() {
        let mut usage = Usage { waiting: 1, sent_in: 12, idle_since: None };
        assert!(!usage.expired(12, 0));
        assert!(!usage.expired(12, IDLE_MS));
        usage.waiting = 0;
        usage.sent_in = 14;
        assert!(!usage.expired(13, 2 * IDLE_MS));
        let idle_since = 3 * IDLE_MS;
        assert!(!usage.expired(14, idle_since));
        assert!(!usage.expired(14, idle_since + IDLE_MS - 1));
        assert!(usage.expired(14, idle_since + IDLE_MS));
    }

    #[test]
    #[ignore = "requires D3D12 upload buffers"]
    fn trimming_a_spare_preserves_the_indices_of_queued_uploads() {
        let mut staging = Staging::new("test upload", |_, _| {});
        let make = || Want { len: ARENA_PIECE_MOST, own: false, name: "test upload", made: |_, _| {} }.make().unwrap();
        let first = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        for _ in 1..ARENA / ARENA_PIECE_MOST {
            let piece = staging.cut(ARENA_PIECE_MOST).ok().unwrap();
            staging.taken(piece.arena, 7);
        }
        let active = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(first.arena, Some(0));
        assert_eq!(active.arena, Some(1));

        assert!(staging.trim(7, IDLE_MS).is_empty());
        staging.taken(first.arena, 8);
        assert!(staging.trim(7, IDLE_MS * 2).is_empty());
        assert!(staging.trim(8, IDLE_MS * 3).is_empty());
        let released = staging.trim(8, IDLE_MS * 4);
        assert_eq!(released.as_slice(), &[first.buffer]);
        assert!(staging.arenas[0].is_none());
        staging.taken(active.arena, 9);
        let _ = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(staging.arenas.len(), 2);
        assert_eq!(staging.arenas[1].as_ref().unwrap().usage.sent_in, 9);
    }

    #[test]
    fn in_flight_table_overlap_and_wait_roundtrip() {
        let table = std::sync::Arc::new(InFlightTable::new());
        let mu = std::sync::Arc::new(Mutex::new(0u64));
        let (idx, epoch) = {
            let mut active = mu.lock().unwrap();
            table.claim(&mut active, 0x1000, 0x2000).unwrap()
        };
        {
            let mut active = mu.lock().unwrap();
            assert_eq!(table.reap_and_find_overlap(&mut active, 0x1800, 0x2400), Some((idx, epoch)));
            assert_eq!(table.reap_and_find_overlap(&mut active, 0x2000, 0x3000), None);
        }
        let t2 = table.clone();
        let handle = std::thread::spawn(move || {
            t2.wait_slot(idx, epoch);
        });
        std::thread::sleep(std::time::Duration::from_millis(5));
        table.finish(idx, epoch);
        handle.join().unwrap();
        let mut active = mu.lock().unwrap();
        assert_eq!(table.reap_and_find_overlap(&mut active, 0x1000, 0x2000), None);
        assert_eq!(*active, 0);
    }

    #[test]
    fn watermarks_tighten_spare_arena_idle_timeout_without_touching_in_flight() {
        assert_eq!(effective_idle_ms(false, false), IDLE_MS);
        assert_eq!(effective_idle_ms(false, true), LOW_RESERVE_IDLE_MS);
        assert_eq!(effective_idle_ms(true, false), 0);
        assert_eq!(effective_idle_ms(true, true), 0);

        // Under trim_pressure (idle_ms = 0), a busy or in-flight arena still never expires.
        let mut busy = Usage { waiting: 1, sent_in: 10, idle_since: None };
        assert!(!busy.expired_after(10, 0, 0));
        busy.waiting = 0;
        busy.sent_in = 12;
        assert!(!busy.expired_after(11, 0, 0));
        // Once submission 12 lands, it expires immediately under trim_pressure.
        assert!(busy.expired_after(12, 0, 0));

        // Under low_reserve (1000 ms), it waits 1 s instead of 5 s.
        let mut low = Usage { waiting: 0, sent_in: 12, idle_since: None };
        assert!(!low.expired_after(12, 100, LOW_RESERVE_IDLE_MS));
        assert!(!low.expired_after(12, 100 + LOW_RESERVE_IDLE_MS - 1, LOW_RESERVE_IDLE_MS));
        assert!(low.expired_after(12, 100 + LOW_RESERVE_IDLE_MS, LOW_RESERVE_IDLE_MS));
    }
}
