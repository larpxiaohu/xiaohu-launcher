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
//! arenas are cut from only under it.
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
//! copy holds later bytes whichever threads make them. Or the copy is queued
//! there and the bytes are read with the lock let go, under a slot of an
//! [`InFlightTable`] taken in that section: whoever takes the copy, or cuts a
//! piece for the same bytes, waits for the slot first.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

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
        // The bit first: once the slot is free it may be claimed again, and
        // clearing the bit then would hide the new copy from the lanes.
        self.active_bits.fetch_and(!(1u64 << idx), Ordering::Release);
        let prev = self.slots[idx]
            .state
            .swap((expected_gen << 2) | SLOT_FREE, Ordering::AcqRel);
        if (prev & SLOT_STATE_MASK) == SLOT_WAITERS {
            let _g = self.wake_mu.lock().unwrap_or_else(|e| e.into_inner());
            self.wake_cv.notify_all();
        }
    }

    /// Claims a free slot and returns an RAII guard that always finishes the
    /// slot on drop, preventing waiters in [`wait_slot`] from hanging if the
    /// unlocked copy unwinds.
    #[inline]
    pub(crate) fn claim_guard(
        &self,
        active_mask: &mut u64,
        from: usize,
        to: usize,
    ) -> Option<InFlightGuard<'_>> {
        let (idx, expected_gen) = self.claim(active_mask, from, to)?;
        Some(InFlightGuard {
            table: self,
            idx,
            expected_gen,
        })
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

/// RAII guard for a claimed [`InFlightTable`] slot; guarantees [`InFlightTable::finish`]
/// runs even if the unlocked staging copy unwinds.
pub(crate) struct InFlightGuard<'a> {
    table: &'a InFlightTable,
    idx: usize,
    expected_gen: u64,
}

impl Drop for InFlightGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.table.finish(self.idx, self.expected_gen);
    }
}

/// Legacy bytes of an upload arena (when `XIAOHU_CARD_STAGING_32MB` is off).
const ARENA_LEGACY: u64 = 16 << 20;
/// Legacy piece threshold above which an upload gets a buffer of its own.
const ARENA_PIECE_MOST_LEGACY: u64 = 4 << 20;
/// Bytes of an upload arena when `XIAOHU_CARD_STAGING_32MB` is enabled.
const ARENA_CARD_32MB: u64 = 32 << 20;
/// Piece threshold when `XIAOHU_CARD_STAGING_32MB` is enabled.
const ARENA_PIECE_MOST_CARD_32MB: u64 = 16 << 20;
const IDLE_MS: u64 = 5_000;
/// Spare-arena idle timeout under `XIAOHU_VRAM_WATERMARKS` `low_reserve` (1 s).
const LOW_RESERVE_IDLE_MS: u64 = 1_000;

#[inline]
const fn arena_bytes_for(card_32mb: bool) -> u64 {
    if card_32mb { ARENA_CARD_32MB } else { ARENA_LEGACY }
}

#[inline]
const fn arena_piece_most_for(card_32mb: bool) -> u64 {
    if card_32mb { ARENA_PIECE_MOST_CARD_32MB } else { ARENA_PIECE_MOST_LEGACY }
}

#[cfg(test)]
#[inline]
fn arena_bytes() -> u64 {
    arena_bytes_for(crate::perf_flags::card_staging_32mb())
}

#[inline]
fn arena_piece_most() -> u64 {
    arena_piece_most_for(crate::perf_flags::card_staging_32mb())
}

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

/// Arenas beside the current one that stay however long they lie idle, with
/// `XIAOHU_STAGING_KEEP` and memory to spare. An arena of 32 MiB in card memory
/// the CPU maps takes 12 ms to make, on the thread that wanted a piece of it
/// (52 of them in 26 minutes of play on 24 Dec 2026). Uploads that fill one in
/// more than [`IDLE_MS`] let the other go just before its turn and had it made
/// again: the picture then came 7 ms late at the card.
const KEPT_SPARES: usize = 1;
/// Free card memory with which a spare in it stays.
const KEEP_CARD_FREE: u64 = 1 << 30;

/// How many idle spares stay: none under pressure (`squeezed`), none without
/// `room` where the arenas lie.
fn kept_spares(on: bool, squeezed: bool, room: impl FnOnce() -> bool) -> usize {
    if on && !squeezed && room() { KEPT_SPARES } else { 0 }
}

/// Whether there is memory to spare where the arenas lie: the card's, or the
/// PC's where the card's does not take them. (The card's figures are being
/// looked at by another thread now and then: that alone lets nothing go.)
fn room_to_keep() -> bool {
    if crate::perf_flags::card_staging_on_card() {
        crate::cardmem::last_figures()
            .is_none_or(|f| crate::alloc_bg::has_vram_headroom(f.budget, f.used, 0, KEEP_CARD_FREE))
    } else {
        crate::heaps::sampled_free_ram().is_some_and(|free| free >= crate::alloc_bg::RAM_PREALLOC_RESERVE)
    }
}

/// `XIAOHU_STAGING_KEEP`, or what `staging_keep` of `XIAOHU_AT` said last.
fn keeps_spare() -> bool {
    crate::live_words::STAGING_KEEP.asked().unwrap_or_else(crate::perf_flags::staging_keep)
}

/// The making of an arena or of a buffer for one upload that is told of.
const SLOW_MAKE: Duration = Duration::from_millis(4);

fn note_slow_make(name: &str, own: bool, bytes: u64, took: Duration) {
    static TOLD: AtomicU64 = AtomicU64::new(0);
    let times = TOLD.fetch_add(1, Relaxed) + 1;
    if times <= 512 {
        tracing::info!(
            name,
            own,
            mb = bytes >> 20,
            us = took.as_micros() as u64,
            frame = crate::frame::current(),
            kept = keeps_spare(),
            times,
            "staging: upload memory took long to make"
        );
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
    /// Total capacity of this arena in bytes (`ARENA_LEGACY` or `ARENA_CARD_32MB`).
    len: u64,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArenaPick {
    Reuse(usize),
    Tail(usize),
}

/// Choose an arena for `piece`: first a reusable arena (rewound to `used = 0`),
/// otherwise the tightest unused tail of a busy arena (`used > 0`), preserving
/// all outstanding waits and submission numbers.
fn pick_arena_slot(
    slots: impl Iterator<Item = Option<(u64, u64, bool)>>,
    piece: u64,
) -> Option<ArenaPick> {
    let mut tail: Option<(u64, usize)> = None;
    for (i, slot) in slots.enumerate() {
        let Some((len, used, reusable)) = slot else {
            continue;
        };
        if reusable && piece <= len {
            return Some(ArenaPick::Reuse(i));
        }
        // No arena can restart yet. Append only to never-issued bytes,
        // preserving all outstanding waits and submission numbers.
        // Prefer the tightest fit to leave larger tails intact.
        if used > 0
            && let Some(left) = len.checked_sub(used).and_then(|rem| rem.checked_sub(piece))
            && tail.is_none_or(|best| (left, i) < best)
        {
            tail = Some((left, i));
        }
    }
    tail.map(|(_, i)| ArenaPick::Tail(i))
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
        let card_32mb = crate::perf_flags::card_staging_32mb();
        self.cut_with_mode(len, card_32mb)
    }

    #[inline]
    fn cut_with_mode(&mut self, len: u64, card_32mb: bool) -> Result<Piece, Want> {
        if len > arena_piece_most_for(card_32mb) {
            return Err(Want { len, own: true, card_32mb, name: self.name, made: self.made });
        }
        if crate::perf_flags::heapfeed_trim_fast() {
            let piece = (len.max(1) + 15) & !15;
            if let Some(i) = self.current
                && let Some(a) = self.arenas[i].as_mut()
                && a.used + piece <= a.len
            {
                let at = a.used;
                a.used = at + piece;
                a.usage.waiting += 1;
                a.usage.idle_since = None;
                // SAFETY: inside the arena's mapping (`a.len` bytes).
                return Ok(Piece {
                    buffer: a.buffer.clone(),
                    offset: at,
                    data: unsafe { a.data.add(at as usize) },
                    arena: Some(i),
                });
            }
            return self.cut_slow(len, piece, card_32mb);
        }
        let (name, made) = (self.name, self.made);
        let want = |own| Want { len, own, card_32mb, name, made };
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            let finished = crate::host::finished();
            if self.select_arena(piece, finished).is_none() {
                return Err(want(false));
            }
        }
        Ok(self.cut_current(piece))
    }

    #[cold]
    fn cut_slow(&mut self, len: u64, piece: u64, card_32mb: bool) -> Result<Piece, Want> {
        let finished = crate::host::finished();
        if self.select_arena(piece, finished).is_none() {
            return Err(Want { len, own: false, card_32mb, name: self.name, made: self.made });
        }
        Ok(self.cut_current(piece))
    }

    /// Upload memory for `len` bytes from `made` (a [`Want`]'s, made with
    /// no lock held): a buffer of its own is the piece; an arena is added
    /// to the arenas, becomes the current one if that has no room for the
    /// piece, and the piece is cut from the current one. `Err(made)`, with
    /// nothing changed, where `made` cannot hold the piece (an arena for a
    /// piece over the active piece threshold, a buffer of its own shorter than
    /// `len`): never for the `len` of the [`Want`] it was made for. The
    /// caller drops it with its lock let go.
    pub(crate) fn cut_with(&mut self, len: u64, made: Made) -> Result<Piece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            return Ok(Piece { buffer: made.buffer, offset: 0, data: made.data, arena: None });
        }
        let piece = len.max(1).next_multiple_of(16);
        if len > arena_piece_most() || piece > made.len {
            return Err(made);
        }
        let arena = Some(Arena { buffer: made.buffer, data: made.data, len: made.len, used: 0, usage: Usage::default() });
        let i = self.arenas.iter().position(Option::is_none).unwrap_or(self.arenas.len());
        if i == self.arenas.len() {
            self.arenas.push(arena);
        } else {
            self.arenas[i] = arena;
        }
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
        let card_32mb = crate::perf_flags::card_staging_32mb();
        if len > arena_piece_most_for(card_32mb) {
            return Err(Want { len, own: true, card_32mb, name: self.name, made: self.made });
        }
        if crate::perf_flags::heapfeed_trim_fast() {
            let piece = (len.max(1) + 15) & !15;
            if let Some(i) = self.current
                && let Some(a) = self.arenas[i].as_mut()
                && a.used + piece <= a.len
            {
                let at = a.used;
                a.used = at + piece;
                a.usage.waiting += 1;
                a.usage.idle_since = None;
                // SAFETY: inside the arena's mapping (`a.len` bytes).
                return Ok(RawPiece { own: None, offset: at, data: unsafe { a.data.add(at as usize) }, arena: Some(i) });
            }
            return self.cut_raw_slow(len, piece, card_32mb);
        }
        let (name, made) = (self.name, self.made);
        let want = |own| Want { len, own, card_32mb, name, made };
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            let finished = crate::host::finished();
            if self.select_arena(piece, finished).is_none() {
                return Err(want(false));
            }
        }
        Ok(self.cut_current_raw(piece))
    }

    #[cold]
    fn cut_raw_slow(&mut self, len: u64, piece: u64, card_32mb: bool) -> Result<RawPiece, Want> {
        let finished = crate::host::finished();
        if self.select_arena(piece, finished).is_none() {
            return Err(Want { len, own: false, card_32mb, name: self.name, made: self.made });
        }
        Ok(self.cut_current_raw(piece))
    }

    fn select_arena(&mut self, piece: u64, finished: u64) -> Option<usize> {
        match pick_arena_slot(
            self.arenas
                .iter()
                .map(|slot| slot.as_ref().map(|a| (a.len, a.used, a.usage.reusable(finished)))),
            piece,
        )? {
            ArenaPick::Reuse(i) => {
                self.arenas[i].as_mut().unwrap().used = 0;
                self.current = Some(i);
                Some(i)
            }
            ArenaPick::Tail(i) => {
                self.current = Some(i);
                Some(i)
            }
        }
    }

    fn cut_with_raw(&mut self, len: u64, made: Made) -> Result<RawPiece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            return Ok(RawPiece { own: Some(made.buffer), offset: 0, data: made.data, arena: None });
        }
        let piece = len.max(1).next_multiple_of(16);
        if len > arena_piece_most() || piece > made.len {
            return Err(made);
        }
        let arena = Some(Arena { buffer: made.buffer, data: made.data, len: made.len, used: 0, usage: Usage::default() });
        let i = self.arenas.iter().position(Option::is_none).unwrap_or(self.arenas.len());
        if i == self.arenas.len() {
            self.arenas.push(arena);
        } else {
            self.arenas[i] = arena;
        }
        if !self.has_room(piece) {
            self.current = Some(i);
        }
        Ok(self.cut_current_raw(piece))
    }

    fn has_room(&self, piece: u64) -> bool {
        self.current.is_some_and(|i| {
            let a = self.arenas[i].as_ref().unwrap();
            a.used + piece <= a.len
        })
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
        let trim_pressure = crate::cardmem::trim_pressure() || crate::vram_stock::should_trim_spares();
        let low_reserve = crate::cardmem::low_reserve() || crate::vram_stock::should_pause_pregrow();
        let idle_ms = effective_idle_ms(trim_pressure, low_reserve);
        let squeezed = trim_pressure || low_reserve;
        self.trim_with(finished, now, idle_ms, squeezed, || kept_spares(keeps_spare(), squeezed, room_to_keep))
    }

    /// `keep` is asked once, and only where an arena would go.
    fn trim_with(
        &mut self,
        finished: u64,
        now: u64,
        idle_ms: u64,
        squeezed: bool,
        keep: impl FnOnce() -> usize,
    ) -> Vec<ID3D12Resource> {
        let mut keep = Some(keep);
        let mut may_stay = 0;
        let mut released = Vec::new();
        let mut released_bytes = 0u64;
        for (i, slot) in self.arenas.iter_mut().enumerate() {
            if Some(i) != self.current && slot.as_mut().is_some_and(|a| a.usage.expired_after(finished, now, idle_ms)) {
                if let Some(keep) = keep.take() {
                    may_stay = keep();
                }
                if may_stay > 0 {
                    may_stay -= 1;
                    continue;
                }
                let arena = slot.take().unwrap();
                released_bytes = released_bytes.saturating_add(arena.len);
                released.push(arena.buffer);
            }
        }
        // Only discard the absent suffix: queued cuts and pins keep the
        // indices of all live arenas, and the next install still takes the
        // first hole (or appends at that same index if it was in the suffix).
        while self.arenas.last().is_some_and(Option::is_none) {
            self.arenas.pop();
        }
        if !released.is_empty() {
            tracing::debug!(
                arenas = released.len(),
                bytes_mb = released_bytes >> 20,
                name = self.name,
                "staging: trimmed idle upload arenas"
            );
            if squeezed {
                crate::cardmem::note_watermark_saved(
                    crate::cardmem::WatermarkConsumer::Staging,
                    released_bytes,
                );
            }
        }
        released
    }
}

/// Upload memory a [`Staging::cut`] wants made: an arena, or a buffer of
/// its own of `len` bytes.
pub(crate) struct Want {
    len: u64,
    own: bool,
    card_32mb: bool,
    name: &'static str,
    made: fn(bool, u64),
}

impl Want {
    /// Bytes of the allocation this request will make.
    fn bytes(&self) -> u64 {
        if self.own { self.len } else { arena_bytes_for(self.card_32mb) }
    }

    /// The heap it is asked from. `on_card`: whether this card's memory takes
    /// staging arenas at all (`perf_flags::decide_card_staging`); where not, the
    /// arenas of 32 MiB lie in the PC's memory, as those a full card refuses.
    fn target(&self, on_card: bool, on_wine: bool, staging_host: bool) -> UploadTarget {
        choose_upload_target(self.card_32mb && on_card, on_wine, staging_host)
    }
}

/// Concrete host heap chosen for a staging allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UploadTarget {
    /// Prefer `GPU_UPLOAD` / NVAPI CVV, falling back to `UPLOAD`.
    CardMapped,
    /// Standard `D3D12_HEAP_TYPE_UPLOAD`.
    Upload,
    /// Explicit `CUSTOM`/`L0` system memory the CPU caches (write-back), via
    /// `Host::shared_scratch` (`XIAOHU_STAGING_HOST=1`, Wine only): keeps CPU
    /// staging writes in host RAM so the copy engine pulls them across narrow
    /// PCIe links instead of stalling write-combining flushes.
    SystemL0,
}

const fn choose_upload_target(card_mapped: bool, on_wine: bool, staging_host: bool) -> UploadTarget {
    if on_wine && staging_host {
        UploadTarget::SystemL0
    } else if card_mapped {
        UploadTarget::CardMapped
    } else {
        UploadTarget::Upload
    }
}

/// Opt-in `XIAOHU_STAGING_HOST=1` (off by default, alias `VICTORY_STAGING_HOST`):
/// routes bulk staging arenas (`heapfeed`, `shadow`) to explicit `L0` system
/// memory while keeping GPU-hot bind tables in card-mapped VRAM. Read only under
/// Wine; ignored on native Windows.
fn staging_host_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on_either("XIAOHU_STAGING_HOST", "VICTORY_STAGING_HOST"))
}

/// Where a [`Want::make`] upload allocation was placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Placement {
    CardMapped = 0,
    UploadFallback = 1,
    UploadOverBudget = 2,
    /// `XIAOHU_STAGING_HOST=1`: L0 system memory (`Host::shared_scratch`).
    SystemL0 = 3,
    /// `XIAOHU_STAGING_HOST=1`, but the L0 heap was refused: `UPLOAD`.
    UploadL0Refused = 4,
}

/// How many [`Placement`] variants there are.
const PLACES: usize = 5;

#[repr(align(64))]
struct PaddedCounter(AtomicU64);

static PLACEMENTS: [PaddedCounter; PLACES] = [const { PaddedCounter(AtomicU64::new(0)) }; PLACES];
static PLACEMENT_LOGGED: [AtomicBool; PLACES] = [const { AtomicBool::new(false) }; PLACES];

/// Records `placement` in `counts`.
fn record_placement(counts: &[PaddedCounter; PLACES], placement: Placement) {
    counts[placement as usize].0.fetch_add(1, Relaxed);
}

/// Returns `true` only the first time `placement` is observed in `flags`.
fn should_log_once(flags: &[AtomicBool; PLACES], placement: Placement) -> bool {
    let flag = &flags[placement as usize];
    !flag.load(Relaxed) && !flag.swap(true, Relaxed)
}

fn log_placement_once(placement: Placement, bytes: u64) {
    if !should_log_once(&PLACEMENT_LOGGED, placement) {
        return;
    }
    match placement {
        Placement::CardMapped => {
            tracing::info!(
                bytes,
                "staging: upload arenas placed in card-mapped memory (XIAOHU_CARD_STAGING_32MB, said once)"
            );
        }
        Placement::UploadFallback => {
            tracing::info!(
                bytes,
                "staging: card-mapped upload allocation unavailable; fell back to host UPLOAD memory (XIAOHU_CARD_STAGING_32MB, said once)"
            );
        }
        Placement::UploadOverBudget => {
            tracing::info!(
                bytes,
                "staging: local card memory near budget; routing upload allocation to host UPLOAD memory (XIAOHU_CARD_STAGING_32MB, said once)"
            );
        }
        Placement::SystemL0 => {
            tracing::info!(
                bytes,
                "staging: upload arenas in L0 system memory (XIAOHU_STAGING_HOST=1; said once)"
            );
        }
        Placement::UploadL0Refused => {
            tracing::warn!(
                bytes,
                "staging: XIAOHU_STAGING_HOST=1 but the L0 system-memory heap was refused; that arena uses UPLOAD \
                 (said once)"
            );
        }
    }
}

fn drain_placements(counts: &[PaddedCounter; PLACES]) -> [u64; PLACES] {
    std::array::from_fn(|i| counts[i].0.swap(0, Relaxed))
}

/// Drains per-placement staging allocation counters since the last report, in
/// [`Placement`] order: `[card_mapped, upload_fallback, upload_over_budget,
/// system_l0, upload_l0_refused]`.
pub(crate) fn take_placement_counts() -> [u64; PLACES] {
    drain_placements(&PLACEMENTS)
}

/// Allocates CPU-written (write-combined), GPU-read staging memory where it may
/// lie on the card (`XIAOHU_CARD_STAGING_32MB`, `perf_flags::decide_card_staging`).
///
/// While local card memory stays within the placeable budget
/// (`reserve_budget()` returns `Some(token)`, i.e. `cardmem::reserve_place`),
/// prefers a card-mapped buffer (`D3D12_HEAP_TYPE_GPU_UPLOAD` / ReBAR or NVAPI
/// CVV, allocated unpooled to avoid double-holding with `XIAOHU_BUF_COMMIT_POOL`).
/// If card-mapped allocation returns `None`, `release_budget(token)` refunds the
/// unused reservation before falling back to a standard `UPLOAD` buffer.
fn allocate_staging<T, R>(
    reserve_budget: impl FnOnce() -> Option<R>,
    release_budget: impl FnOnce(R),
    try_card: impl FnOnce() -> Option<T>,
    try_upload: impl FnOnce() -> Option<T>,
) -> Option<(T, Placement)> {
    struct ReleaseOnDrop<R, F: FnOnce(R)> {
        state: Option<(R, F)>,
    }

    impl<R, F: FnOnce(R)> Drop for ReleaseOnDrop<R, F> {
        fn drop(&mut self) {
            if let Some((reservation, release)) = self.state.take() {
                release(reservation);
            }
        }
    }

    if let Some(reservation) = reserve_budget() {
        let mut guard = ReleaseOnDrop {
            state: Some((reservation, release_budget)),
        };
        if let Some(buf) = try_card() {
            guard.state = None;
            Some((buf, Placement::CardMapped))
        } else {
            drop(guard);
            try_upload().map(|buf| (buf, Placement::UploadFallback))
        }
    } else {
        try_upload().map(|buf| (buf, Placement::UploadOverBudget))
    }
}

impl Want {
    /// Makes it on the host, with no lock of the user's held (the host's
    /// call may wait). `None` if the host made no upload buffer.
    pub(crate) fn make(self) -> Option<Made> {
        let host = host()?;
        let bytes = self.bytes();
        let on_wine = crate::host::on_wine();
        let on_card = crate::perf_flags::card_staging_on_card();
        let target = self.target(on_card, on_wine, on_wine && staging_host_on());
        let began = Instant::now();
        let (buffer, data) = match target {
            UploadTarget::CardMapped => {
                let slot = std::cell::RefCell::new(None);
                let ((buffer, data), placement) = allocate_staging(
                    || {
                        let res = crate::cardmem::reserve_committed_card(bytes)?;
                        *slot.borrow_mut() = Some(res);
                        Some(())
                    },
                    |()| {
                        slot.borrow_mut().take();
                    },
                    || {
                        let res = slot.borrow_mut().take()?;
                        host.card_mapped_unpooled_with_reservation(crate::hostmem::Pool::Upload, bytes, res)
                    },
                    || host.upload_buffer(crate::hostmem::Pool::Upload, bytes),
                )?;
                record_placement(&PLACEMENTS, placement);
                log_placement_once(placement, bytes);
                (buffer, data)
            }
            UploadTarget::SystemL0 => {
                // System memory the CPU caches, instead of card-mapped or
                // vkd3d-proton BAR1 UPLOAD memory; falls back to UPLOAD if the
                // custom heap is refused. Counted on the card-budget line and
                // logged once per outcome, after the allocation.
                let (buf, placement) = match host.shared_scratch(crate::hostmem::Pool::Upload, bytes) {
                    Some(l0) => (l0, Placement::SystemL0),
                    None => (
                        host.upload_buffer(crate::hostmem::Pool::Upload, bytes)?,
                        Placement::UploadL0Refused,
                    ),
                };
                record_placement(&PLACEMENTS, placement);
                log_placement_once(placement, bytes);
                buf
            }
            UploadTarget::Upload => host.upload_buffer(crate::hostmem::Pool::Upload, bytes)?,
        };
        let took = began.elapsed();
        if took >= SLOW_MAKE {
            note_slow_make(self.name, self.own, bytes, took);
        }
        if !self.own {
            let name = self.name;
            crate::host::name(&buffer, || name.into());
        }
        (self.made)(!self.own, bytes);
        Some(Made { buffer, data, own: self.own, len: bytes })
    }

    /// [`Want::make`] for a caller that owes the bytes to a later submission
    /// where there is none (`crate::heapfeed`, `crate::shadow`, `pay_owed`).
    /// `XIAOHU_TEST_UPLOAD_REFUSE` refuses here (and `crate::pieces`' own asks):
    /// what is asked for by [`Want::make`] itself has no second way.
    pub(crate) fn make_or_owe(self) -> Option<Made> {
        static ASKED: AtomicU64 = AtomicU64::new(0);
        if let Some(each) = crate::perf_flags::test_upload_refuse()
            && !ASKED.fetch_add(1, Relaxed).is_multiple_of(each)
        {
            return None;
        }
        self.make()
    }
}

/// Upload memory made for a [`Want`], for [`Staging::cut_with`].
pub(crate) struct Made {
    buffer: ID3D12Resource,
    data: *mut u8,
    own: bool,
    len: u64,
}

/// Bounded wait for a sibling thread coalescing behind an active upload arena maker.
const UPLOAD_SINGLEFLIGHT_WAIT_MOST: Duration = Duration::from_millis(250);

/// Single-maker coalescing gate per upload arena kind (`XIAOHU_UPLOAD_SINGLEFLIGHT`).
///
/// Never held across D3D12 allocations: callers keep the returned [`UploadTicket`]
/// across creation and drop it after installing the new arena and dropping the
/// pool mutex.
pub(crate) struct UploadGate {
    state: Mutex<UploadGateState>,
    moved: Condvar,
    #[cfg(test)]
    waiting_cv: Condvar,
    waits: AtomicU64,
    timeouts: AtomicU64,
}

struct UploadGateState {
    making: Vec<&'static str>,
    waiting: usize,
}

/// Exclusive right to create an upload arena for `kind`.
///
/// Dropping the ticket releases `kind` and wakes all coalesced waiters (including
/// on allocation failure or unwind).
pub(crate) struct UploadTicket<'a> {
    gate: &'a UploadGate,
    kind: &'static str,
}

impl Drop for UploadTicket<'_> {
    fn drop(&mut self) {
        let mut g = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        g.making.retain(|&k| k != self.kind);
        drop(g);
        self.gate.moved.notify_all();
    }
}

/// Decision returned by [`UploadGate::turn_with`] for a thread that missed an upload arena.
pub(crate) enum UploadTurn<'a> {
    /// This thread allocates now: with an [`UploadTicket`] if it became the single
    /// maker, or `None` if coalescing is off or the bounded wait expired.
    Make(Option<UploadTicket<'a>>),
    /// Another maker finished meanwhile: recheck the pool once before falling back inline.
    Again,
}

impl UploadGate {
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(UploadGateState {
                making: Vec::new(),
                waiting: 0,
            }),
            moved: Condvar::new(),
            #[cfg(test)]
            waiting_cv: Condvar::new(),
            waits: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
        }
    }

    pub(crate) fn waits(&self) -> u64 {
        self.waits.load(Relaxed)
    }

    pub(crate) fn timeouts(&self) -> u64 {
        self.timeouts.load(Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn wait_until_waiting(&self, expected: usize, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while g.waiting < expected {
            let Some(left) = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                return false;
            };
            g = self.waiting_cv.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn try_ticket(&self, kind: &'static str) -> Option<UploadTicket<'_>> {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if g.making.iter().any(|&k| k == kind) {
            return None;
        }
        g.making.push(kind);
        Some(UploadTicket { gate: self, kind })
    }

    pub(crate) fn turn_with(&self, kind: &'static str, most: Duration) -> UploadTurn<'_> {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !g.making.iter().any(|&k| k == kind) {
            g.making.push(kind);
            return UploadTurn::Make(Some(UploadTicket { gate: self, kind }));
        }
        self.waits.fetch_add(1, Relaxed);
        let until = Instant::now() + most;
        g.waiting += 1;
        #[cfg(test)]
        self.waiting_cv.notify_all();
        let turn = loop {
            if !g.making.iter().any(|&k| k == kind) {
                break UploadTurn::Again;
            }
            let Some(left) = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                self.timeouts.fetch_add(1, Relaxed);
                break UploadTurn::Make(None);
            };
            g = self.moved.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        };
        g.waiting -= 1;
        turn
    }
}

static UPLOAD_GATE: UploadGate = UploadGate::new();

/// Coalesces an exhausted upload-arena caller for `kind` when
/// `XIAOHU_UPLOAD_SINGLEFLIGHT` is on; otherwise falls straight back to inline creation.
pub(crate) fn turn_upload_singleflight(kind: &'static str) -> UploadTurn<'static> {
    if crate::perf_flags::upload_singleflight() {
        UPLOAD_GATE.turn_with(kind, UPLOAD_SINGLEFLIGHT_WAIT_MOST)
    } else {
        UploadTurn::Make(None)
    }
}

/// Returns `(waits, timeouts)` recorded by the upload singleflight gate since startup.
pub(crate) fn upload_singleflight_counts() -> (u64, u64) {
    (UPLOAD_GATE.waits(), UPLOAD_GATE.timeouts())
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
        let arena = arena_bytes();
        let piece_most = arena_piece_most();
        let make = || Want { len: piece_most, own: false, card_32mb: false, name: "test upload", made: |_, _| {} }.make().unwrap();
        let first = staging.cut_with(piece_most, make()).ok().unwrap();
        for _ in 1..arena / piece_most {
            let piece = staging.cut(piece_most).ok().unwrap();
            staging.taken(piece.arena, 7);
        }
        let active = staging.cut_with(piece_most, make()).ok().unwrap();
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
        let _ = staging.cut_with(piece_most, make()).ok().unwrap();
        assert_eq!(staging.arenas.len(), 2);
        assert_eq!(staging.arenas[1].as_ref().unwrap().usage.sent_in, 9);
    }

    #[test]
    fn a_spare_stays_while_there_is_memory_to_spare() {
        assert_eq!(kept_spares(true, false, || true), 1);
        assert_eq!(kept_spares(true, false, || false), 0, "no room");
        assert_eq!(kept_spares(true, true, || panic!("under pressure nothing is asked")), 0);
        assert_eq!(kept_spares(false, false, || panic!("off: nothing is asked")), 0);

        let mut staging = Staging::new("test upload", |_, _| {});
        let piece_most = arena_piece_most();
        let make = || Want { len: piece_most, own: false, card_32mb: false, name: "test upload", made: |_, _| {} }.make().unwrap();
        // Three arenas, the last one current; all that was cut has finished.
        let fill = |staging: &mut Staging| {
            let piece = staging.cut_with(piece_most, make()).ok().unwrap();
            staging.taken(piece.arena, 7);
            for _ in 1..arena_bytes() / piece_most {
                let piece = staging.cut(piece_most).ok().unwrap();
                staging.taken(piece.arena, 7);
            }
        };
        for _ in 0..3 {
            // (Nothing has finished yet: no arena is used again.)
            fill(&mut staging);
        }
        let live = |staging: &Staging| staging.arenas.iter().flatten().count();
        assert_eq!(live(&staging), 3);
        let never = || -> usize { panic!("asked though nothing would go") };
        assert!(staging.trim_with(7, 1_000, IDLE_MS, false, never).is_empty());
        let late = 1_000 + IDLE_MS;
        assert_eq!(staging.trim_with(7, late, IDLE_MS, false, || 1).len(), 1);
        assert_eq!(live(&staging), 2, "the current one and one beside it");
        // It stays, also as more time goes by, until there is no room for it.
        assert!(staging.trim_with(7, late * 9, IDLE_MS, false, || 1).is_empty());
        assert_eq!(staging.trim_with(7, late * 9, 0, true, || 0).len(), 1);
        assert_eq!(live(&staging), 1);
    }

    #[test]
    fn allocate_staging_releases_reservation_on_try_card_panic_unwind() {
        let mut released = None;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = allocate_staging(
                || Some(55u32),
                |token| released = Some(token),
                || -> Option<&str> { panic!("simulated panic in card allocation") },
                || Some("upload"),
            );
        }));
        assert!(result.is_err());
        assert_eq!(released, Some(55));
    }

    #[test]
    fn allocate_staging_prefers_card_mapped_within_budget_and_falls_back_to_upload() {
        let mut fallback_called = false;
        let mut released = None;
        let got = allocate_staging(
            || Some(42u32),
            |token| released = Some(token),
            || Some("card_mapped"),
            || {
                fallback_called = true;
                Some("upload")
            },
        );
        assert_eq!(got, Some(("card_mapped", Placement::CardMapped)));
        assert!(
            !fallback_called,
            "fallback must not run when card-mapped allocation succeeds"
        );
        assert_eq!(
            released, None,
            "successful card-mapped allocation must keep its budget reservation"
        );

        let mut released = None;
        let got = allocate_staging(
            || Some(7u32),
            |token| released = Some(token),
            || None,
            || Some("upload"),
        );
        assert_eq!(got, Some(("upload", Placement::UploadFallback)));
        assert_eq!(
            released,
            Some(7),
            "card-mapped fallback must release its budget reservation"
        );

        let mut released = None;
        let got: Option<(&str, Placement)> = allocate_staging(
            || Some(9u32),
            |token| released = Some(token),
            || None,
            || None,
        );
        assert_eq!(got, None);
        assert_eq!(
            released,
            Some(9),
            "oom after card-mapped failure must still release its reservation"
        );

        // Over local VRAM budget: must skip card-mapped and stay on host UPLOAD.
        let mut card_called = false;
        let mut released_over = false;
        let got = allocate_staging(
            || None::<u32>,
            |_| released_over = true,
            || {
                card_called = true;
                Some("card_mapped")
            },
            || Some("upload"),
        );
        assert_eq!(got, Some(("upload", Placement::UploadOverBudget)));
        assert!(
            !card_called,
            "over-budget path must not try card-mapped allocation"
        );
        assert!(
            !released_over,
            "skipped card-mapped path holds no reservation to release"
        );
    }

    #[test]
    fn staging_cut_respects_legacy_16mib_default_and_opt_in_32mib_mode() {
        assert_eq!(arena_bytes_for(false), 16 << 20);
        assert_eq!(arena_piece_most_for(false), 4 << 20);
        assert_eq!(arena_bytes_for(true), 32 << 20);
        assert_eq!(arena_piece_most_for(true), 16 << 20);

        let mut staging = Staging::new("test upload", |_, _| {});

        // Default off: 16 MiB arenas, 4 MiB piece threshold.
        let Err(legacy_arena) = staging.cut_with_mode(ARENA_PIECE_MOST_LEGACY, false) else {
            panic!("empty staging must request an arena at 4 MiB when off");
        };
        assert!(!legacy_arena.own);
        assert_eq!(legacy_arena.bytes(), ARENA_LEGACY);

        let Err(legacy_own) = staging.cut_with_mode(ARENA_PIECE_MOST_LEGACY + 1, false) else {
            panic!("staging must request its own buffer above 4 MiB when off");
        };
        assert!(legacy_own.own);
        assert_eq!(legacy_own.bytes(), ARENA_PIECE_MOST_LEGACY + 1);

        // Opt-in on: 32 MiB arenas, 16 MiB piece threshold.
        let Err(arena_edge) = staging.cut_with_mode(ARENA_PIECE_MOST_CARD_32MB, true) else {
            panic!("empty staging must request an arena at 16 MiB when on");
        };
        assert!(!arena_edge.own, "16 MiB must fit inside a 32 MiB arena");
        assert_eq!(arena_edge.bytes(), ARENA_CARD_32MB);

        let Err(own_edge) = staging.cut_with_mode(ARENA_PIECE_MOST_CARD_32MB + 1, true) else {
            panic!("staging must request its own buffer above 16 MiB when on");
        };
        assert!(own_edge.own, "16 MiB + 1 must allocate its own buffer");
        assert_eq!(own_edge.bytes(), ARENA_PIECE_MOST_CARD_32MB + 1);
    }

    /// A card under 10 GB with `auto`: arenas as large as ever, in the PC's memory.
    #[test]
    fn a_small_card_gets_its_arenas_in_the_pcs_memory() {
        let mut staging = Staging::new("test upload", |_, _| {});
        for (vram, target) in [(6_144, UploadTarget::Upload), (8_192, UploadTarget::Upload), (12_288, UploadTarget::CardMapped)] {
            let (on_card, _) = crate::perf_flags::decide_card_staging(None, Some(vram));
            for len in [1 << 10, ARENA_PIECE_MOST_CARD_32MB, ARENA_PIECE_MOST_CARD_32MB + 1] {
                let Err(want) = staging.cut_with_mode(len, true) else {
                    panic!("no arena yet");
                };
                assert_eq!(want.target(on_card, false, false), target, "{vram} MiB, {len} bytes");
            }
            let Err(want) = staging.cut_with_mode(1 << 10, true) else {
                panic!("no arena yet");
            };
            assert_eq!(want.bytes(), ARENA_CARD_32MB, "{vram} MiB");
        }
    }

    #[test]
    fn staging_host_routes_only_wine_staging_to_system_l0() {
        for (card_32mb, on_wine, staging_host, expected) in [
            (false, false, false, UploadTarget::Upload),
            (false, false, true, UploadTarget::Upload),
            (true, false, false, UploadTarget::CardMapped),
            (true, false, true, UploadTarget::CardMapped),
            (false, true, false, UploadTarget::Upload),
            (false, true, true, UploadTarget::SystemL0),
            (true, true, false, UploadTarget::CardMapped),
            (true, true, true, UploadTarget::SystemL0),
        ] {
            assert_eq!(
                choose_upload_target(card_32mb, on_wine, staging_host),
                expected,
                "card_32mb={card_32mb} on_wine={on_wine} staging_host={staging_host}"
            );
        }
    }

    #[test]
    fn record_placement_counts_and_drains_each_variant() {
        assert!(std::mem::align_of::<PaddedCounter>() >= 64);
        assert!(std::mem::size_of::<PaddedCounter>() >= 64);
        let counts: [PaddedCounter; PLACES] = [const { PaddedCounter(AtomicU64::new(0)) }; PLACES];
        record_placement(&counts, Placement::CardMapped);
        record_placement(&counts, Placement::CardMapped);
        record_placement(&counts, Placement::UploadFallback);
        record_placement(&counts, Placement::UploadOverBudget);
        record_placement(&counts, Placement::SystemL0);
        record_placement(&counts, Placement::SystemL0);
        record_placement(&counts, Placement::SystemL0);
        record_placement(&counts, Placement::UploadL0Refused);
        assert_eq!(counts[Placement::CardMapped as usize].0.load(Relaxed), 2);
        assert_eq!(
            counts[Placement::UploadFallback as usize].0.load(Relaxed),
            1
        );
        assert_eq!(
            counts[Placement::UploadOverBudget as usize].0.load(Relaxed),
            1
        );
        assert_eq!(drain_placements(&counts), [2, 1, 1, 3, 1]);
        assert_eq!(drain_placements(&counts), [0; PLACES]);
    }

    #[test]
    fn should_log_once_stays_latched_after_drain() {
        let counts: [PaddedCounter; PLACES] = [const { PaddedCounter(AtomicU64::new(0)) }; PLACES];
        let logged: [AtomicBool; PLACES] = [const { AtomicBool::new(false) }; PLACES];

        record_placement(&counts, Placement::CardMapped);
        assert!(should_log_once(&logged, Placement::CardMapped));
        assert!(!should_log_once(&logged, Placement::CardMapped));
        assert_eq!(drain_placements(&counts), [1, 0, 0, 0, 0]);

        record_placement(&counts, Placement::CardMapped);
        assert!(!should_log_once(&logged, Placement::CardMapped));
        assert!(should_log_once(&logged, Placement::UploadFallback));
        assert!(!should_log_once(&logged, Placement::UploadFallback));
        assert!(should_log_once(&logged, Placement::UploadOverBudget));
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

    #[test]
    fn upload_gate_coalesces_siblings_handles_timeout_and_releases_on_panic() {
        use std::sync::Arc;

        let gate = Arc::new(UploadGate::new());
        let UploadTurn::Make(Some(ticket)) = gate.turn_with("test-arena", Duration::from_secs(1)) else {
            panic!("first caller must acquire ticket");
        };
        // A sibling hitting a short timeout falls back inline without acquiring a ticket.
        assert!(matches!(
            gate.turn_with("test-arena", Duration::from_millis(5)),
            UploadTurn::Make(None)
        ));
        assert_eq!(gate.waits(), 1);
        assert_eq!(gate.timeouts(), 1);

        // Coalesced sibling wakes with Turn::Again once ticket drops.
        let g2 = Arc::clone(&gate);
        let waiter = std::thread::spawn(move || {
            matches!(g2.turn_with("test-arena", Duration::from_secs(5)), UploadTurn::Again)
        });
        assert!(gate.wait_until_waiting(1, Duration::from_secs(5)));
        drop(ticket);
        assert!(waiter.join().unwrap());
        assert_eq!(gate.waits(), 2);
        assert_eq!(gate.timeouts(), 1);

        // A panicking maker still releases the ticket and wakes parked siblings.
        let g3 = Arc::clone(&gate);
        let (tx, rx) = std::sync::mpsc::channel();
        let panicker = std::thread::spawn(move || {
            let UploadTurn::Make(Some(_ticket)) = g3.turn_with("panic-arena", Duration::from_secs(1)) else {
                panic!("must acquire ticket");
            };
            tx.send(()).unwrap();
            assert!(g3.wait_until_waiting(1, Duration::from_secs(5)));
            panic!("simulated allocation panic");
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let g4 = Arc::clone(&gate);
        let parked = std::thread::spawn(move || {
            matches!(g4.turn_with("panic-arena", Duration::from_secs(5)), UploadTurn::Again)
        });
        assert!(panicker.join().is_err());
        assert!(parked.join().unwrap());
        assert!(gate.try_ticket("panic-arena").is_some());
    }

    #[test]
    fn a_busy_tail_can_be_appended_but_never_rewound() {
        // Arena 0: busy with 128 B tail (used = 896 / 1024).
        // Arena 1: busy and full (used = 1024 / 1024).
        let slots = [Some((1024, 896, false)), Some((1024, 1024, false))];
        assert_eq!(pick_arena_slot(slots.into_iter(), 128), Some(ArenaPick::Tail(0)));
        assert_eq!(pick_arena_slot(slots.into_iter(), 129), None);

        // Tightest fit is chosen to leave larger tails intact; `used == 0` is skipped.
        let multi = [
            Some((1024, 0, false)),
            Some((1024, 512, false)),
            None,
            Some((1024, 800, false)),
        ];
        assert_eq!(pick_arena_slot(multi.into_iter(), 200), Some(ArenaPick::Tail(3)));
        assert_eq!(pick_arena_slot(multi.into_iter(), 300), Some(ArenaPick::Tail(1)));

        // A reusable arena always wins over a busy tail and rewinds.
        let with_reusable = [Some((1024, 896, false)), Some((1024, 1024, true))];
        assert_eq!(pick_arena_slot(with_reusable.into_iter(), 128), Some(ArenaPick::Reuse(1)));
    }

    #[test]
    fn in_flight_guard_finishes_slot_and_wakes_waiter_on_unwind() {
        use std::sync::{Arc, Mutex};

        let table = Arc::new(InFlightTable::new());
        let active = Arc::new(Mutex::new(0u64));
        let (tx, rx) = std::sync::mpsc::channel();
        let t_copy = Arc::clone(&table);
        let a_copy = Arc::clone(&active);
        let copier = std::thread::spawn(move || {
            let guard = {
                let mut mask = a_copy.lock().unwrap();
                t_copy.claim_guard(&mut mask, 0x1000, 0x2000).expect("free slot")
            };
            let slot = (guard.idx, guard.expected_gen);
            tx.send(slot).unwrap();
            std::thread::sleep(Duration::from_millis(10));
            let _keep = guard;
            panic!("simulated copy unwind");
        });
        let (idx, epoch) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        table.wait_slot(idx, epoch);
        assert!(copier.join().is_err());
        let mut mask = active.lock().unwrap();
        assert_eq!(table.reap_and_find_overlap(&mut mask, 0x1000, 0x2000), None);
        assert_eq!(*mask, 0);
    }
}
