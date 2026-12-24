//! Per-thread staging lanes for `heapfeed` (`XIAOHU_FEED_TLS_LANES`, default ON):
//! eliminates cross-worker `FEED` mutex contention on the draw-packet build job
//! (`victory::heap_events::{written_back, drawpacket_built}`) and subrender
//! recorders while preserving bit-identical bytes and exact global ordering.
//!
//! Each worker thread leases a 32 KiB upload chunk from `Feed::staging` once
//! under `FEED`, then serves subsequent `<= 4 KiB` announcements directly into
//! its own uncontended `ThreadLane` (zero global `FEED` lock, zero cross-worker
//! contention, immediate fault-safe copy directly into WC upload memory). Every
//! entry carries a monotonic `seq` from `COPY_SEQ`, and safe points
//! (`take_for_send`, `cards_own`, chunk refill, thread exit) merge lane entries
//! into `Feed::queued` in exact global `seq` order while conserving `Staging`
//! arena piece counts 1-for-1.
//!
//! Lock ordering (strictly deadlock-free):
//! `lane.state` -> `FEED` (a hand-over, [`hand_over`]); no thread that holds
//! `FEED` takes a lane. No thread holds two lanes, and `LANES_REG` is let go
//! before the first.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};

use crate::staging::{Made, Want};

use super::{
    EVENTS, Event, Feed, QUEUED, Queued, RANGE, can_coalesce_span, feed, heapfeed_fast, take,
};

/// Size of each per-thread upload chunk leased from `Feed::staging` (32 KiB
/// holds ~350 × 92-byte drawpackets per `FEED` acquisition, 0.2% of a 16 MiB arena).
const TLS_CHUNK_BYTES: usize = 32 * 1024;

/// Announcements up to this size use the thread's local staging chunk; larger
/// announcements use `IN_FLIGHT` unlocked slots under `FEED`.
pub(super) const TLS_MAX_COPY: usize = 4 * 1024;

/// `XIAOHU_FEED_TLS_LANES` (or `VICTORY_FEED_TLS_LANES`, default ON): pure
/// contention removal — lease per-thread 32 KiB staging chunks for `<= 4 KiB`
/// fed-heap announcements and automatically use the 64-slot unlocked `IN_FLIGHT`
/// table for `>= 4 KiB` announcements (unless `XIAOHU_FEED_SLOTS=0`).
#[inline]
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_FEED_TLS_LANES")
            .or_else(|_| std::env::var("VICTORY_FEED_TLS_LANES"))
            .ok();
        let flag_on = !matches!(
            val.as_deref().map(str::trim),
            Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO")
        );
        #[cfg(feature = "diagnostics")]
        let model_off = !super::check_on();
        #[cfg(not(feature = "diagnostics"))]
        let model_off = true;
        flag_on && model_off && heapfeed_fast()
    })
}

/// Cache-line aligned global monotonic sequence counter so entries from
/// concurrent per-thread lanes and direct `FEED` calls merge in exact global
/// chronological order at `take_for_send`.
#[repr(align(64))]
struct AlignedSeq(AtomicU64);

static COPY_SEQ: AlignedSeq = AlignedSeq(AtomicU64::new(1));

#[inline(always)]
pub(super) fn next_seq() -> u64 {
    COPY_SEQ.0.fetch_add(1, Ordering::AcqRel)
}

/// Number of `ThreadLane`s that currently hold >= 1 unflushed queued entry.
static ANY_LANE_DIRTY: AtomicUsize = AtomicUsize::new(0);

#[inline(always)]
pub(super) fn any_dirty() -> bool {
    ANY_LANE_DIRTY.load(Ordering::Acquire) != 0
}

// --- Lock-free seqlock mirror of `Feed::cards_own` (frame heaps 4 & 5, typically 2–6 ranges) ---

const CARDS_OWN_CAP: usize = 8;

struct CardsOwnMirror {
    /// Even = stable; odd = update in progress (workers fall back to `FEED`).
    seq: AtomicU64,
    /// Number of valid ranges (`> CARDS_OWN_CAP` means overflow -> fall back to `FEED`).
    len: AtomicUsize,
    ranges: [[AtomicUsize; 2]; CARDS_OWN_CAP],
}

impl CardsOwnMirror {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            len: AtomicUsize::new(0),
            ranges: [const { [const { AtomicUsize::new(0) }; 2] }; CARDS_OWN_CAP],
        }
    }

    /// Marks an update in progress (odd seqlock) so workers bypass TLS lanes
    /// while `cards_own()` drains active lanes and swaps ranges.
    fn begin_update(&self) {
        let s = self.seq.load(Ordering::Relaxed);
        debug_assert_eq!(s & 1, 0);
        self.seq.store(s.wrapping_add(1), Ordering::SeqCst);
    }

    /// Publishes new sorted ranges and finishes the update (even seqlock).
    fn finish_update(&self, joined: &[(usize, usize)]) {
        if joined.len() <= CARDS_OWN_CAP {
            for (i, &(a, b)) in joined.iter().enumerate() {
                self.ranges[i][0].store(a, Ordering::Relaxed);
                self.ranges[i][1].store(b, Ordering::Relaxed);
            }
            self.len.store(joined.len(), Ordering::Relaxed);
        } else {
            self.len.store(usize::MAX, Ordering::Relaxed);
        }
        let s = self.seq.load(Ordering::Relaxed);
        debug_assert_eq!(s & 1, 1);
        self.seq.store(s.wrapping_add(1), Ordering::Release);
    }

    /// Lock-free check: returns `Some(true)` if `[from, to)` is definitely
    /// disjoint from `cards_own`, `Some(false)` if it overlaps, or `None` if an
    /// update is in progress or overflowed (caller should take `FEED`).
    #[inline]
    fn is_disjoint(&self, from: usize, to: usize) -> Option<bool> {
        let s1 = self.seq.load(Ordering::Acquire);
        if (s1 & 1) != 0 {
            return None;
        }
        let n = self.len.load(Ordering::Relaxed);
        if n > CARDS_OWN_CAP {
            return None;
        }
        let mut disjoint = true;
        for i in 0..n {
            let a = self.ranges[i][0].load(Ordering::Relaxed);
            let b = self.ranges[i][1].load(Ordering::Relaxed);
            if a < to && from < b {
                disjoint = false;
                break;
            }
        }
        std::sync::atomic::fence(Ordering::Acquire);
        if self.seq.load(Ordering::Relaxed) != s1 {
            return None;
        }
        Some(disjoint)
    }
}

static CARDS_OWN_MIRROR: CardsOwnMirror = CardsOwnMirror::new();

pub(super) fn begin_cards_own_update() {
    CARDS_OWN_MIRROR.begin_update();
}

pub(super) fn finish_cards_own_update(joined: &[(usize, usize)]) {
    CARDS_OWN_MIRROR.finish_update(joined);
}

#[inline]
pub(super) fn cards_own_disjoint(from: usize, to: usize) -> Option<bool> {
    CARDS_OWN_MIRROR.is_disjoint(from, to)
}

// --- Per-thread staging chunk & lane ---

struct TlsChunk {
    arena: usize,
    base_offset: u64,
    data: *mut u8,
    used: usize,
    cap: usize,
}

// SAFETY: `data` points into a mapped upload arena owned by `Feed::staging`
// whose `waiting` count is held at >= 1 until this chunk is detached/retired.
// Only accessed while holding `ThreadLane::state`.
unsafe impl Send for TlsChunk {}

struct LaneState {
    chunk: Option<TlsChunk>,
    entries: Vec<Queued>,
    event_counts: [u64; 2 * EVENTS],
    /// With `XIAOHU_FEED_LANE_NEAR`: ordinary memory of a chunk's size, which
    /// the announcements' bytes go to first, each to its place in the chunk.
    /// [`LaneState::land`] writes them to the chunk, before `FEED` has them.
    near: Option<Box<[u8]>>,
    /// Bytes of announcements not yet in `QUEUED_BYTES` (only with `near`).
    uncounted: u64,
}

/// With `XIAOHU_FEED_LANE_NEAR` a lane tells `QUEUED_BYTES`, which every thread
/// that announces writes and reads, of its bytes this many at a time.
const COUNT_TOGETHER: u64 = 4 * 1024;

impl LaneState {
    fn new() -> Self {
        Self {
            chunk: None,
            entries: Vec::with_capacity(64),
            event_counts: [0; 2 * EVENTS],
            near: crate::perf_flags::feed_lane_near().then(near_chunk),
            uncounted: 0,
        }
    }

    /// Writes what `near` gathered to the chunk's upload memory. A chunk is
    /// handed over once, with all its bytes, so this is one write from its
    /// start. Written there one by one, each announcement's bytes are followed
    /// by a locked instruction (the lane's lock, the counts), which waits until
    /// the write-combining buffers they lie in have been emptied, half full.
    fn land(&mut self) {
        if let (Some(near), Some(chunk)) = (&self.near, &self.chunk) {
            assert!(chunk.used <= near.len());
            // SAFETY: `data` maps `cap >= used` bytes of upload memory only
            // this lane writes, under its lock; `near` holds as many.
            unsafe { std::ptr::copy_nonoverlapping(near.as_ptr(), chunk.data, chunk.used) };
        }
    }

    /// Counts `len` bytes announced; those to add to `QUEUED_BYTES` now.
    fn due(&mut self, len: u64) -> u64 {
        if self.near.is_none() {
            return len;
        }
        self.uncounted += len;
        if self.uncounted < COUNT_TOGETHER { 0 } else { std::mem::take(&mut self.uncounted) }
    }

    fn count_queued(&mut self, len: u64) {
        let due = self.due(len);
        if due != 0 {
            super::QUEUED_BYTES.fetch_add(due, Ordering::Relaxed);
        }
    }
}

fn near_chunk() -> Box<[u8]> {
    vec![0; TLS_CHUNK_BYTES].into_boxed_slice()
}

/// Cache-line isolated per-thread lane so concurrent draw-packet workers never
/// share a mutex or cache line.
#[repr(align(64))]
struct ThreadLane {
    /// Whether the lane holds announcements `FEED` does not have yet. Cleared
    /// under `state`, and only once `FEED` has them ([`hand_over`]): a drain
    /// passes over a clean lane without its lock.
    dirty: AtomicBool,
    dead: AtomicBool,
    state: Mutex<LaneState>,
}

impl ThreadLane {
    fn new() -> Self {
        Self {
            dirty: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            state: Mutex::new(LaneState::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, LaneState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn mark_dirty(&self) {
        if !self.dirty.swap(true, Ordering::AcqRel) {
            ANY_LANE_DIRTY.fetch_add(1, Ordering::Release);
        }
    }

    fn clear_dirty(&self) {
        if self.dirty.swap(false, Ordering::AcqRel) {
            ANY_LANE_DIRTY.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

static LANES_REG: RwLock<Vec<Arc<ThreadLane>>> = RwLock::new(Vec::new());

struct TlsHandle {
    lane: Arc<ThreadLane>,
}

impl TlsHandle {
    fn new() -> Self {
        let lane = Arc::new(ThreadLane::new());
        LANES_REG
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(lane.clone());
        Self { lane }
    }
}

impl Drop for TlsHandle {
    fn drop(&mut self) {
        let ((), g) = hand_over(&self.lane, self.lane.lock(), crate::perf_flags::feed_lane_handover(), |old| {
            if !old.is_empty() {
                old.commit(&mut feed());
            }
        });
        self.lane.dead.store(true, Ordering::Release);
        drop(g);
    }
}

thread_local! {
    static MY_LANE: TlsHandle = TlsHandle::new();
}

/// What was taken out of one lane or several, on its way to `FEED`.
#[derive(Default)]
struct Detached {
    /// Of each lane, the last entry has `pieces = 1` (the chunk's one
    /// `Staging` waiting count) and those before it `pieces = 0`.
    entries: Vec<Queued>,
    /// Arenas of chunks given back unused.
    unused: Vec<usize>,
    counts: [u64; 2 * EVENTS],
    /// How many of `entries` are counted in [`UNDER_WAY`].
    under_way: u64,
}

impl Detached {
    fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.unused.is_empty() && self.counts.iter().all(|&c| c == 0)
    }

    fn join(&mut self, other: Detached) {
        self.entries.extend(other.entries);
        self.unused.extend(other.unused);
        for (sum, n) in self.counts.iter_mut().zip(other.counts) {
            *sum += n;
        }
        self.under_way += other.under_way;
    }

    /// The entries are in no lane any more and not in `FEED` either (the old
    /// order only).
    fn set_out(&mut self) {
        self.under_way = self.entries.len() as u64;
        UNDER_WAY.fetch_add(self.under_way, Ordering::AcqRel);
    }

    fn arrived(&self) {
        if self.under_way != 0 {
            UNDER_WAY.fetch_sub(self.under_way, Ordering::AcqRel);
        }
    }

    /// Into the feed (zero bytes copied).
    fn commit(self, f: &mut Feed) {
        self.arrived();
        for arena in self.unused {
            f.staging.taken_n(Some(arena), 1, 0);
        }
        for (sum, n) in f.event_counts.iter_mut().zip(self.counts) {
            *sum += n;
        }
        if !self.entries.is_empty() {
            let was_empty = f.queued.is_empty();
            f.queued.extend(self.entries);
            f.has_tls_entries = true;
            if was_empty {
                QUEUED.store(true, Ordering::Release);
            }
        }
    }
}

/// Announcements taken out of a lane that `FEED` does not have yet. Always 0
/// but with `XIAOHU_FEED_LANE_HANDOVER=0`.
static UNDER_WAY: AtomicU64 = AtomicU64::new(0);

/// A submission has just taken what `FEED` holds, or found nothing to take:
/// with the old order, finished announcements it could not see are counted.
#[inline]
pub(super) fn note_missed() {
    let missed = UNDER_WAY.load(Ordering::Acquire);
    if missed != 0 {
        say_missed(missed);
    }
}

#[cold]
#[inline(never)]
fn say_missed(missed: u64) {
    static TIMES: AtomicU64 = AtomicU64::new(0);
    let times = TIMES.fetch_add(1, Ordering::Relaxed) + 1;
    if times <= 8 || times.is_power_of_two() {
        tracing::warn!(
            times,
            missed,
            "the fed graphics heap: a submission went to the card while finished announcements were on their way from \
             a thread's lane to the feed: the card reads the bytes before them (XIAOHU_FEED_LANE_HANDOVER=0)"
        );
    }
}

/// Takes a lane's entries, with their chunk, and its counts out of it. With
/// `release_empty_chunk` a chunk without entries too (needed at a refill, on
/// thread exit and for `cards_own`); otherwise it stays for the thread's next
/// announcements. The lane's `dirty` is the caller's.
fn unhook(g: &mut LaneState, release_empty_chunk: bool) -> Detached {
    let mut out = Detached { counts: std::mem::take(&mut g.event_counts), ..Detached::default() };
    if !g.entries.is_empty() {
        g.land();
        let rest = std::mem::take(&mut g.uncounted);
        if rest != 0 {
            super::QUEUED_BYTES.fetch_add(rest, Ordering::Relaxed);
        }
        out.entries = std::mem::replace(&mut g.entries, Vec::with_capacity(64));
        // Assign the chunk's single Staging waiting count to the last entry.
        if let Some(last) = out.entries.last_mut() {
            last.pieces = 1;
        }
        g.chunk = None;
    } else if release_empty_chunk {
        out.unused.extend(g.chunk.take().map(|c| c.arena));
    }
    out
}

/// Empties a lane into `commit`, which puts what it held into `FEED`.
///
/// `held` (`XIAOHU_FEED_LANE_HANDOVER`, default on): the lane keeps its lock
/// and its `dirty` until that is done. An announcement is a promise to every
/// submission made after it; between lane and `FEED` it is in neither, so a
/// submission that drains then must find the lane dirty and wait for its
/// lock. Without it (the old order) that submission passes over the lane, and
/// its lists read what the card had there before: draw records of an earlier
/// frame, whose offsets lead the title's culling programs to numbers that are
/// no counts.
fn hand_over<'a, R>(
    lane: &'a ThreadLane,
    mut g: MutexGuard<'a, LaneState>,
    held: bool,
    commit: impl FnOnce(Detached) -> R,
) -> (R, MutexGuard<'a, LaneState>) {
    let mut old = unhook(&mut g, true);
    if held {
        test_stall(&old);
        let done = commit(old);
        lane.clear_dirty();
        return (done, g);
    }
    old.set_out();
    lane.clear_dirty();
    drop(g);
    test_stall(&old);
    let done = commit(old);
    (done, lane.lock())
}

/// `XIAOHU_TEST_FEED_HANDOVER_STALL_MS` (test only): every 64th hand-over
/// that has entries takes this long, as on a thread the system takes off its
/// processor.
fn test_stall(old: &Detached) {
    static TURN: AtomicU64 = AtomicU64::new(0);
    if let Some(stall) = crate::perf_flags::test_feed_handover_stall()
        && !old.entries.is_empty()
        && TURN.fetch_add(1, Ordering::Relaxed) % 64 == 0
    {
        std::thread::sleep(stall);
    }
}

/// What came of asking `Feed::staging` for a chunk.
enum Cut {
    Chunk(TlsChunk),
    /// The fed heap is not made yet.
    NoHeap,
    /// Upload memory has to be made first, with no lock held.
    Wants(Want),
}

/// Commits `old` and cuts a fresh 32 KiB upload chunk in the same `FEED` lock.
fn commit_and_cut(old: Detached, made: &mut Option<Made>) -> Cut {
    let mut f = feed();
    old.commit(&mut f);
    if f.heap.is_none() {
        return Cut::NoHeap;
    }
    match f.staging.cut_from_raw(TLS_CHUNK_BYTES as u64, made) {
        Ok(piece) => Cut::Chunk(TlsChunk {
            // `TLS_CHUNK_BYTES` (32 KiB) << `ARENA_PIECE_MOST` (4 MiB), so
            // `cut_from_raw` always returns an arena piece with `arena = Some(i)`.
            arena: piece.arena.expect("TLS chunk cut from staging arena"),
            base_offset: piece.offset,
            data: piece.data,
            used: 0,
            cap: TLS_CHUNK_BYTES,
        }),
        Err(want) => Cut::Wants(want),
    }
}

/// Hands over what the lane holds and gives it a fresh chunk. `None` if the
/// fed heap is not made yet or upload memory could not be had.
fn refill<'a>(lane: &'a ThreadLane, g: MutexGuard<'a, LaneState>) -> Option<MutexGuard<'a, LaneState>> {
    let held = crate::perf_flags::feed_lane_handover();
    let (mut cut, mut g) = hand_over(lane, g, held, |old| commit_and_cut(old, &mut None));
    loop {
        match cut {
            Cut::Chunk(fresh) => {
                if let Some(stale) = g.chunk.replace(fresh) {
                    // Unreachable in practice because only this thread installs chunks.
                    drop(g);
                    Detached { unused: vec![stale.arena], ..Detached::default() }.commit(&mut feed());
                    g = lane.lock();
                }
                return Some(g);
            }
            Cut::NoHeap => return None,
            Cut::Wants(want) => {
                drop(g);
                // (The caller then goes by `FEED`, which asks again and keeps
                // the announcement if it is refused: `super::owe`.)
                let m = want.make_or_owe()?;
                let mut made = Some(m);
                cut = commit_and_cut(Detached::default(), &mut made);
                drop(made);
                g = lane.lock();
            }
        }
    }
}

/// Reads an announcement's bytes (`read`) and gives it its place in the order
/// of all copies. `first`: the place before the bytes. Then of two threads'
/// announcements of the same bytes the later one has read them later too; the
/// other way round a thread held up in between puts old bytes over new ones.
#[inline]
fn stamped(first: bool, read: impl FnOnce()) -> u64 {
    if first {
        let seq = next_seq();
        read();
        seq
    } else {
        read();
        next_seq()
    }
}

/// [`stamped`] for a copy into `lane`, whose lock the caller holds: the lane
/// is marked first. A submission that takes its own place in the order
/// ([`cut`]) after this copy's then finds the mark and waits for the lock.
#[inline]
fn place(lane: &ThreadLane, read: impl FnOnce()) -> u64 {
    lane.mark_dirty();
    stamped(crate::perf_flags::feed_lane_handover(), read)
}

/// The place a taker of the queued copies has among them, asked before it
/// drains the lanes: it takes the copies before it and leaves those after it
/// to the next taker ([`hold_back`]). `None` (`XIAOHU_FEED_TAKE_ORDER=0`, or
/// without the hand-over it builds on): the old order, it takes what it finds.
///
/// A drain looks at the lanes one after the other. Of two threads'
/// announcements of the same bytes made meanwhile, the first can go into a
/// lane it has passed and the second into one it has yet to look at (or into
/// the feed): the later bytes go up now, and with the next submission the
/// older ones over them, for good if nobody announces them again (a
/// material's constants). A copy before the cut cannot be missed: its lane was
/// marked ([`place`]) or its `FEED` lock taken before the cut was given.
#[inline]
pub(super) fn cut() -> Option<u64> {
    (enabled() && crate::perf_flags::feed_lane_handover() && crate::perf_flags::feed_take_order()).then(next_seq)
}

/// Takes the copies from place `cut` on out of `queued`, for the next taker.
/// Each was announced by a call that had not returned when the cut was given,
/// so nothing the taker sends relies on it. No copy lies on both sides: only
/// neighbours in the order are joined, and the cut's own place is between.
pub(super) fn hold_back(queued: &mut Vec<Queued>, cut: u64) -> Vec<Queued> {
    if queued.iter().all(|q| q.seq < cut) {
        return Vec::new();
    }
    queued.extract_if(.., |q| q.seq >= cut).collect()
}

/// A taker left `copies` to the next one ([`hold_back`]): how often that
/// happens, told at powers of two.
pub(super) fn note_held_back(copies: usize) {
    static TIMES: AtomicU64 = AtomicU64::new(0);
    let times = TIMES.fetch_add(1, Ordering::Relaxed) + 1;
    if times.is_power_of_two() {
        tracing::info!(
            times,
            copies,
            "the fed graphics heap: copies announced while a submission took its own were left to the next one \
             (XIAOHU_FEED_TAKE_ORDER)"
        );
    }
}

/// The place for a copy whose bytes are read next under `FEED`, where the
/// order counts (`None`: it is given when the copy is queued).
#[inline]
pub(super) fn seq_before_bytes() -> Option<u64> {
    (enabled() && crate::perf_flags::feed_lane_handover()).then(next_seq)
}

/// Fast path for a single `<= TLS_MAX_COPY` announcement: copies bytes into
/// this thread's own 32 KiB staging chunk without acquiring global `FEED`.
/// Returns `true` if handled, `false` if the caller should fall back to `FEED`.
#[inline]
pub(super) fn try_write_one(address: usize, len: usize, event: Event) -> bool {
    if len == 0 || len > TLS_MAX_COPY || !enabled() {
        return false;
    }
    let heap_start = RANGE[0].load(Ordering::Acquire) as usize;
    let heap_end = RANGE[1].load(Ordering::Acquire) as usize;
    if heap_end == 0 {
        return false;
    }
    let from = address.max(heap_start);
    let to = address.saturating_add(len).min(heap_end);
    if from >= to {
        return true;
    }
    let copy_len = to - from;
    if CARDS_OWN_MIRROR.is_disjoint(from, to) != Some(true) {
        return false;
    }
    super::IN_FLIGHT.wait_overlapping_lockfree(from, to);

    MY_LANE
        .try_with(|handle| write_into_lane(&handle.lane, heap_start, from, copy_len, event))
        .unwrap_or(false)
}

/// Fast path for a coalesced batch of small ranges (`all <= TLS_MAX_COPY` and
/// disjoint): writes every eligible range into this thread's `ThreadLane` under
/// one `lane.state` lock and one shared `COPY_SEQ` stamp. Returns `true` if the
/// entire batch was handled, `false` to fall back to `FEED`.
// Out of line on purpose: see the note on inlining at `[profile.release]` in Cargo.toml.
#[inline(never)]
pub(super) fn try_write_batch(ranges: &[(usize, usize)], event: Event) -> bool {
    if ranges.is_empty() || !enabled() {
        return false;
    }
    let heap_start = RANGE[0].load(Ordering::Acquire) as usize;
    let heap_end = RANGE[1].load(Ordering::Acquire) as usize;
    if heap_end == 0 {
        return false;
    }
    let mut total_bytes = 0usize;
    for &(a, b) in ranges {
        let from = a.max(heap_start);
        let to = b.min(heap_end);
        if from >= to {
            continue;
        }
        let n = to - from;
        if n > TLS_MAX_COPY || CARDS_OWN_MIRROR.is_disjoint(from, to) != Some(true) {
            return false;
        }
        total_bytes = total_bytes.saturating_add(n);
    }
    if total_bytes == 0 {
        return true;
    }
    if total_bytes > TLS_CHUNK_BYTES {
        return false;
    }
    for &(a, b) in ranges {
        let from = a.max(heap_start);
        let to = b.min(heap_end);
        if from < to {
            super::IN_FLIGHT.wait_overlapping_lockfree(from, to);
        }
    }
    MY_LANE
        .try_with(|handle| write_batch_into_lane(&handle.lane, heap_start, heap_end, ranges, total_bytes, event))
        .unwrap_or(false)
}

// Out of line on purpose: see the note on inlining at `[profile.release]` in Cargo.toml.
#[inline(never)]
fn write_into_lane(
    lane: &ThreadLane,
    heap_start: usize,
    from: usize,
    copy_len: usize,
    event: Event,
) -> bool {
    let mut g = lane.state.lock().unwrap_or_else(|e| e.into_inner());
    let need_chunk = match &g.chunk {
        Some(c) => c.cap - c.used < copy_len,
        None => true,
    };
    if need_chunk {
        let Some(filled) = refill(lane, g) else {
            return false;
        };
        g = filled;
    }
    // Re-check seqlock under final `lane.state` hold so `cards_own`
    // (`begin_update` -> `drain_all_into_feed`) strictly linearizes against us.
    if CARDS_OWN_MIRROR.is_disjoint(from, from + copy_len) != Some(true) {
        return false;
    }
    let chunk = g.chunk.as_mut().expect("chunk installed");
    let off = chunk.used;
    chunk.used = off + copy_len;
    let dst = unsafe { chunk.data.add(off) };
    let arena = chunk.arena;
    let upload_offset = chunk.base_offset + off as u64;
    // Or into its `near` memory, for [`LaneState::land`].
    // SAFETY: `near` is as large as a chunk, and `off + copy_len` lies in it.
    let dst = g.near.as_mut().map_or(dst, |near| unsafe { near.as_mut_ptr().add(off) });

    // Copy title bytes directly into this thread's WC upload slice while
    // holding only this thread's private uncontended `lane.state`.
    let seq = place(lane, || take(from, dst, copy_len));
    let at = (from - heap_start) as u64;
    let len_u64 = copy_len as u64;
    if let Some(prev) = g.entries.last_mut()
        && prev.seq.wrapping_add(1) == seq
        && let Some(merged_len) =
            can_coalesce_span(prev.arena, prev.offset, prev.at, prev.len, prev.pieces, Some(arena), upload_offset, at, len_u64)
    {
        prev.len = merged_len;
        prev.seq = seq;
    } else {
        g.entries.push(Queued {
            buffer: None,
            offset: upload_offset,
            arena: Some(arena),
            at,
            len: len_u64,
            pieces: 0,
            seq,
        });
    }
    g.event_counts[2 * event as usize] += 1;
    g.event_counts[2 * event as usize + 1] += len_u64;
    g.count_queued(len_u64);
    true
}

fn write_batch_into_lane(
    lane: &ThreadLane,
    heap_start: usize,
    heap_end: usize,
    ranges: &[(usize, usize)],
    total_bytes: usize,
    event: Event,
) -> bool {
    let mut g = lane.state.lock().unwrap_or_else(|e| e.into_inner());
    let need_chunk = match &g.chunk {
        Some(c) => c.cap - c.used < total_bytes,
        None => true,
    };
    if need_chunk {
        let Some(filled) = refill(lane, g) else {
            return false;
        };
        g = filled;
    }
    // Re-check seqlock under final `lane.state` hold for strict linearization with `cards_own`.
    for &(a, b) in ranges {
        let from = a.max(heap_start);
        let to = b.min(heap_end);
        if from < to && CARDS_OWN_MIRROR.is_disjoint(from, to) != Some(true) {
            return false;
        }
    }
    // All ranges in `ranges` are coalesced and mutually disjoint, so they share
    // one global `seq` stamp (1 atomic fetch_add for the whole drawpacket batch!).
    // The lane is marked before it, as in `place`.
    lane.mark_dirty();
    let seq = next_seq();
    let (arena, base_offset, data_ptr, mut used) = {
        let c = g.chunk.as_ref().expect("chunk installed");
        (c.arena, c.base_offset, c.data, c.used)
    };
    for &(a, b) in ranges {
        let from = a.max(heap_start);
        let to = b.min(heap_end);
        if from >= to {
            continue;
        }
        let copy_len = to - from;
        // Re-derive the `near` pointer each iteration so no raw pointer into
        // `Box<[u8]>` stays live across `&mut LaneState` calls below.
        // SAFETY: `used + copy_len <= cap == near.len()`.
        let dst = g
            .near
            .as_mut()
            .map_or(unsafe { data_ptr.add(used) }, |near| unsafe { near.as_mut_ptr().add(used) });
        let upload_offset = base_offset + used as u64;
        used += copy_len;
        take(from, dst, copy_len);
        let at = (from - heap_start) as u64;
        let len_u64 = copy_len as u64;
        g.entries.push(Queued {
            buffer: None,
            offset: upload_offset,
            arena: Some(arena),
            at,
            len: len_u64,
            pieces: 0,
            seq,
        });
        g.event_counts[2 * event as usize] += 1;
        g.event_counts[2 * event as usize + 1] += len_u64;
        g.count_queued(len_u64);
    }
    if let Some(c) = g.chunk.as_mut() {
        c.used = used;
    }
    true
}

/// Drains all dirty (or all, when `release_empty_chunks` is true) thread lanes
/// into `FEED` in a single batch commit. Called at safe points (`take_for_send`,
/// `cards_own`, `line`, `trim_uploads`) with NO `FEED` lock held.
pub(super) fn drain_all_into_feed(release_empty_chunks: bool) {
    if !release_empty_chunks && !any_dirty() {
        return;
    }
    let snapshot: Vec<Arc<ThreadLane>> = {
        let reg = LANES_REG.read().unwrap_or_else(|e| e.into_inner());
        if reg.is_empty() {
            return;
        }
        reg.clone()
    };
    let held = crate::perf_flags::feed_lane_handover();
    let any_dead = drain_lanes(&snapshot, release_empty_chunks, held, |all| all.commit(&mut feed()));
    if any_dead {
        let mut reg = LANES_REG.write().unwrap_or_else(|e| e.into_inner());
        reg.retain(|lane| {
            !(lane.dead.load(Ordering::Acquire) && !lane.dirty.load(Ordering::Acquire))
        });
    }
}

/// Empties `lanes` into `commit`; whether one of them is a dead thread's.
/// `held` as for [`hand_over`]: each lane stays locked and dirty until `FEED`
/// has what it held, so that a second drain (the flip's, the frame line's)
/// waits instead of missing what the first carries. Otherwise (the old order)
/// all go into one `commit`.
fn drain_lanes(
    lanes: &[Arc<ThreadLane>],
    release_empty_chunks: bool,
    held: bool,
    mut commit: impl FnMut(Detached),
) -> bool {
    let mut all = Detached::default();
    let mut any_dead = false;
    for lane in lanes {
        let dead = lane.dead.load(Ordering::Acquire);
        any_dead |= dead;
        if !release_empty_chunks && !dead && !lane.dirty.load(Ordering::Acquire) {
            continue;
        }
        let mut g = lane.lock();
        let mut one = unhook(&mut g, release_empty_chunks || dead);
        if held {
            // One lane at a time: a recording thread waits for its own lane only.
            if !one.is_empty() {
                commit(one);
            }
            lane.clear_dirty();
        } else {
            one.set_out();
            lane.clear_dirty();
            drop(g);
            all.join(one);
        }
    }
    if !all.is_empty() {
        commit(all);
    }
    any_dead
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lane with `n` finished announcements in it, places 1 to `n`.
    fn lane_with(n: u64) -> Arc<ThreadLane> {
        let lane = Arc::new(ThreadLane::new());
        lane.lock().entries.extend((1..=n).map(|seq| Queued {
            buffer: None,
            offset: 0,
            arena: Some(0),
            at: seq * 92,
            len: 92,
            pieces: 0,
            seq,
        }));
        lane.mark_dirty();
        lane
    }

    /// `carrier` takes a lane's three announcements out and is held up on the
    /// way to the feed. Meanwhile a submission drains. What it finds in the
    /// feed, and whether it had to wait for the carrier to find it.
    fn found_by_a_submission(held: bool, carrier: impl FnOnce(&Arc<ThreadLane>, &dyn Fn(Detached)) + Send) -> (usize, bool) {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let lane = lane_with(3);
        let fed = Mutex::new(Vec::<Queued>::new());
        let (out_tx, out) = channel();
        let (go, go_rx) = channel::<()>();
        let (found_tx, found) = channel();
        std::thread::scope(|s| {
            let (lane, fed) = (&lane, &fed);
            s.spawn(move || {
                carrier(lane, &|d: Detached| {
                    out_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                    d.arrived();
                    fed.lock().unwrap().extend(d.entries);
                });
            });
            out.recv().unwrap();
            s.spawn(move || {
                drain_lanes(std::slice::from_ref(lane), false, held, |d| {
                    d.arrived();
                    fed.lock().unwrap().extend(d.entries);
                });
                found_tx.send(fed.lock().unwrap().len()).unwrap();
            });
            let early = found.recv_timeout(Duration::from_millis(if held { 200 } else { 10_000 }));
            go.send(()).unwrap();
            match early {
                Ok(n) => (n, false),
                Err(_) => (found.recv().unwrap(), true),
            }
        })
    }

    #[test]
    fn lane_handover_a_submission_finds_what_a_refill_carries() {
        let refill = |held| {
            move |lane: &Arc<ThreadLane>, commit: &dyn Fn(Detached)| {
                let ((), g) = hand_over(lane, lane.lock(), held, |d| commit(d));
                assert!(g.entries.is_empty());
            }
        };
        assert_eq!(found_by_a_submission(true, refill(true)), (3, true));
        // The old order: the lane looks clean, the feed has nothing yet.
        assert_eq!(found_by_a_submission(false, refill(false)), (0, false));
    }

    #[test]
    fn lane_handover_a_submission_finds_what_another_drain_carries() {
        let drain = |held| {
            move |lane: &Arc<ThreadLane>, commit: &dyn Fn(Detached)| {
                drain_lanes(std::slice::from_ref(lane), true, held, |d| commit(d));
            }
        };
        assert_eq!(found_by_a_submission(true, drain(true)), (3, true));
        assert_eq!(found_by_a_submission(false, drain(false)), (0, false));
    }

    #[test]
    fn lane_handover_leaves_the_lane_clean_and_its_chunk_counted_once() {
        let lane = lane_with(3);
        let (pieces, g) = hand_over(&lane, lane.lock(), true, |d| d.entries.iter().map(|q| q.pieces).collect::<Vec<_>>());
        assert_eq!(pieces, [0, 0, 1]);
        assert!(g.chunk.is_none() && !lane.dirty.load(Ordering::Acquire));
    }

    /// The bytes gathered in ordinary memory are in the chunk when the feed
    /// gets the announcements, and a lane's next chunk starts afresh.
    #[test]
    fn lane_near_bytes_are_in_the_chunk_before_the_feed_has_them() {
        let lane = lane_with(2);
        let mut upload = vec![0u8; TLS_CHUNK_BYTES];
        let mut g = lane.lock();
        for (used, byte) in [(184usize, 7u8), (92, 9)] {
            upload.fill(0);
            let mut near = near_chunk();
            near[..used].fill(byte);
            near[used..].fill(0xEE);
            g.near = Some(near);
            g.chunk = Some(TlsChunk {
                arena: 0,
                base_offset: 0,
                data: upload.as_mut_ptr(),
                used,
                cap: TLS_CHUNK_BYTES,
            });
            if g.entries.is_empty() {
                let more = lane_with(1);
                more.clear_dirty();
                g.entries.append(&mut more.lock().entries);
            }
            let landed;
            (landed, g) = hand_over(&lane, g, true, |_| {
                // SAFETY: `upload` lives and nothing writes it now.
                unsafe { std::slice::from_raw_parts(upload.as_ptr(), TLS_CHUNK_BYTES) }.to_vec()
            });
            assert!(landed[..used].iter().all(|&b| b == byte), "the feed has them before their bytes");
            assert!(landed[used..].iter().all(|&b| b == 0), "bytes of no announcement");
            assert!(g.chunk.is_none());
        }
    }

    #[test]
    fn lane_near_counts_bytes_together_and_loses_none() {
        let mut lane = LaneState::new();
        lane.near = None;
        assert_eq!(lane.due(92), 92, "without it each at once");
        lane.near = Some(near_chunk());
        let told: u64 = (0..100).map(|_| lane.due(92)).sum();
        assert_eq!(told % 92, 0);
        assert!(told >= 9_200 - COUNT_TOGETHER);
        assert_eq!(told + lane.uncounted, 9_200);
    }

    /// `cargo test --release -p xiaohu-gpu --lib -- --ignored --nocapture bench_lane_near`
    #[test]
    #[ignore = "a measurement"]
    fn bench_lane_near() {
        use std::time::Instant;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, PAGE_WRITECOMBINE, VirtualAlloc, VirtualFree,
        };
        const LANES: usize = 8;
        const EACH: usize = 92;
        const N: usize = 200_000;
        static SHARED: AlignedSeq = AlignedSeq(AtomicU64::new(0));
        // SAFETY: memory of this test's own, freed below.
        let wc = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                LANES * TLS_CHUNK_BYTES,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE | PAGE_WRITECOMBINE,
            )
        } as usize;
        assert_ne!(wc, 0);
        let run = |gather: bool| {
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for lane in 0..LANES {
                    s.spawn(move || {
                        let title = vec![lane as u8; 1 << 20];
                        let chunk = (wc + lane * TLS_CHUNK_BYTES) as *mut u8;
                        let mut near = near_chunk();
                        let (mut used, mut told) = (0, 0u64);
                        for i in 0..N {
                            if used + EACH > TLS_CHUNK_BYTES {
                                if gather {
                                    // SAFETY: both are of a chunk's size.
                                    unsafe { std::ptr::copy_nonoverlapping(near.as_ptr(), chunk, used) };
                                }
                                used = 0;
                            }
                            SHARED.0.fetch_add(1, Ordering::AcqRel);
                            let from = title[i * 256 % (title.len() - EACH)..].as_ptr();
                            let to = if gather { near.as_mut_ptr() } else { chunk };
                            // SAFETY: `used + EACH` lies in both.
                            take(from as usize, unsafe { to.add(used) }, EACH);
                            used += EACH;
                            told += EACH as u64;
                            if !gather || told >= COUNT_TOGETHER {
                                SHARED.0.fetch_add(std::mem::take(&mut told), Ordering::Relaxed);
                            }
                        }
                    });
                }
            });
            t0.elapsed().as_nanos() as f64 / N as f64
        };
        for _ in 0..3 {
            let (each, together) = (run(false), run(true));
            eprintln!("bench_lane_near: {LANES} threads, {EACH} bytes: {each:.1} ns an announcement, gathered {together:.1} ns");
        }
        // SAFETY: allocated above.
        unsafe { VirtualFree(wc as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn lane_handover_later_bytes_have_the_later_place() {
        // While this thread reads its bytes, another announces the same ones.
        let mut other = 0;
        let mine = stamped(true, || other = next_seq());
        assert!(mine < other, "bytes read before the other's go over them");
        let mine = stamped(false, || other = next_seq());
        assert!(mine > other, "the old order");
    }

    #[test]
    fn lane_order_a_lane_is_marked_before_its_bytes_are_read() {
        let lane = ThreadLane::new();
        let g = lane.lock();
        let seq = place(&lane, || {
            assert!(lane.dirty.load(Ordering::Acquire), "a drain passes over the lane while its bytes are read");
        });
        assert!(seq < next_seq());
        lane.clear_dirty();
        drop(g);
    }

    /// Two threads announce the same bytes while a submission drains: the
    /// first into a lane the drain has passed, the second into one it has yet
    /// to look at. The places of the two, and the order in which the
    /// submission and the next one send them.
    fn sent_in_two_submissions(with_cut: bool) -> ((u64, u64), Vec<u64>) {
        const SAME: u64 = 0x5000;
        let announce = |lane: &ThreadLane| {
            let mut g = lane.lock();
            let seq = place(lane, || ());
            g.entries.push(Queued { buffer: None, offset: 0, arena: Some(0), at: SAME, len: 92, pieces: 0, seq });
            seq
        };
        let lanes = [Arc::new(ThreadLane::new()), lane_with(1), Arc::new(ThreadLane::new())];
        let mut order = Vec::new();
        let mut feed: Vec<Queued> = Vec::new();
        let mut places = None;
        for _ in 0..2 {
            let cut = next_seq();
            drain_lanes(&lanes, false, true, |d| {
                // The drain is at the lane in the middle.
                if places.is_none() {
                    places = Some((announce(&lanes[0]), announce(&lanes[2])));
                }
                feed.extend(d.entries);
            });
            let later = if with_cut { hold_back(&mut feed, cut) } else { Vec::new() };
            feed.sort_unstable_by_key(|q| q.seq);
            order.extend(feed.iter().filter(|q| q.at == SAME).map(|q| q.seq));
            feed = later;
        }
        assert!(feed.is_empty(), "the second submission takes what the first left");
        (places.unwrap(), order)
    }

    #[test]
    fn lane_order_older_bytes_do_not_go_up_after_newer_ones() {
        let ((first, second), sent) = sent_in_two_submissions(true);
        assert_eq!(sent, [first, second]);
        // Without the cut the older bytes go last, and stay.
        let ((first, second), sent) = sent_in_two_submissions(false);
        assert_eq!(sent, [second, first]);
    }

    /// The claim the cut stands on: an announcement that has returned before a
    /// submission begins to take is in what that submission takes. (A record
    /// held back past the lists that read it hangs the card.) Four threads
    /// announce into their lanes without a pause while one takes.
    #[test]
    fn lane_order_nothing_promised_is_held_back() {
        const THREADS: usize = 4;
        const EACH: u64 = 20_000;
        let lanes: Vec<Arc<ThreadLane>> = (0..THREADS).map(|_| Arc::new(ThreadLane::new())).collect();
        // How many announcements of each thread have returned.
        let returned = [const { AtomicU64::new(0) }; THREADS];
        std::thread::scope(|s| {
            for (t, (lane, returned)) in lanes.iter().zip(&returned).enumerate() {
                s.spawn(move || {
                    for n in 1..=EACH {
                        let mut g = lane.lock();
                        let seq = place(lane, || ());
                        // `at` names the thread, `len` its announcement.
                        let at = t as u64;
                        g.entries.push(Queued { buffer: None, offset: 0, arena: Some(0), at, len: n, pieces: 0, seq });
                        drop(g);
                        returned.store(n, Ordering::Release);
                    }
                });
            }
            let mut feed: Vec<Queued> = Vec::new();
            let mut sent = [0u64; THREADS];
            while sent.iter().any(|&n| n < EACH) {
                let promised = returned.each_ref().map(|n| n.load(Ordering::Acquire));
                let cut = next_seq();
                drain_lanes(&lanes, false, true, |d| feed.extend(d.entries));
                let later = hold_back(&mut feed, cut);
                feed.sort_unstable_by_key(|q| q.seq);
                for q in &feed {
                    let thread = q.at as usize;
                    assert_eq!(q.len, sent[thread] + 1, "each once, in the order announced");
                    sent[thread] = q.len;
                }
                assert!(sent.iter().zip(promised).all(|(&sent, promised)| sent >= promised), "a promised copy was held back");
                feed = later;
            }
        });
    }

    #[test]
    fn lane_order_copies_before_the_cut_all_go() {
        let entry = |seq: u64| Queued { buffer: None, offset: 0, arena: Some(0), at: seq * 92, len: 92, pieces: 1, seq };
        let mut queued: Vec<Queued> = [3, 1, 7, 4, 9].into_iter().map(entry).collect();
        let later = hold_back(&mut queued, 5);
        assert_eq!(queued.iter().map(|q| q.seq).collect::<Vec<_>>(), [3, 1, 4]);
        assert_eq!(later.iter().map(|q| q.seq).collect::<Vec<_>>(), [7, 9]);
        assert!(hold_back(&mut queued, 5).is_empty() && queued.len() == 3);
    }

    #[test]
    fn cpug_cards_own_mirror_seqlock_matches_sorted_ranges() {
        let m = CardsOwnMirror::new();
        assert_eq!(m.is_disjoint(0x1000, 0x2000), Some(true));

        m.begin_update();
        // Odd seqlock forces fallback during update.
        assert_eq!(m.is_disjoint(0x1000, 0x2000), None);
        m.finish_update(&[(0x2000, 0x3000), (0x5000, 0x6000)]);

        assert_eq!(m.is_disjoint(0x1000, 0x2000), Some(true));
        assert_eq!(m.is_disjoint(0x3000, 0x5000), Some(true));
        assert_eq!(m.is_disjoint(0x6000, 0x7000), Some(true));
        assert_eq!(m.is_disjoint(0x1F00, 0x2001), Some(false));
        assert_eq!(m.is_disjoint(0x2500, 0x2600), Some(false));
        assert_eq!(m.is_disjoint(0x5FFF, 0x6100), Some(false));

        // Overflow (> 8 ranges) forces safe fallback to `FEED`.
        let many: Vec<(usize, usize)> = (0..10).map(|i| (i * 0x1000, i * 0x1000 + 0x500)).collect();
        m.begin_update();
        m.finish_update(&many);
        assert_eq!(m.is_disjoint(0x9000_0000, 0x9000_0100), None);
    }

    #[test]
    fn cpug_tls_lanes_vs_global_feed_mutex_wc_8thread_microbench_and_ordering() {
        use std::sync::Barrier;
        use std::time::Instant;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, PAGE_WRITECOMBINE, VirtualAlloc,
            VirtualFree,
        };

        // Allocate WC upload memory mimicking D3D12 upload arenas.
        let arena_bytes = 16 * 1024 * 1024usize;
        // SAFETY: OS virtual memory allocation with Write-Combining attribute.
        let wc_ptr = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                arena_bytes,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE | PAGE_WRITECOMBINE,
            )
        } as *mut u8;
        assert!(!wc_ptr.is_null());
        let wc_addr = wc_ptr as usize;

        // Synthetic drawpacket build workload: 8 worker threads × 1,000 × 92 B small writes
        // + 2 recorder threads × 50 × 128 KiB large writes (matches real game per-frame load).
        let small_threads = 8usize;
        let small_per_thread = 1_000usize;
        let small_len = 92usize;
        let large_threads = 2usize;
        let large_per_thread = 50usize;
        let large_len = 128 * 1024usize;
        let total_threads = small_threads + large_threads;

        let src_buf = Arc::new(vec![0xA5u8; 256 * 1024]);

        // 1) Legacy: single global Mutex holding WC copy for both small and large writes.
        let legacy_ms = {
            let mu = Arc::new(Mutex::new((0usize, Vec::<(usize, usize, u64)>::with_capacity(10_000))));
            let bar = Arc::new(Barrier::new(total_threads));
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for tid in 0..small_threads {
                    let mu = mu.clone();
                    let bar = bar.clone();
                    let src = src_buf.clone();
                    s.spawn(move || {
                        bar.wait();
                        for i in 0..small_per_thread {
                            let mut g = mu.lock().unwrap();
                            let off = g.0;
                            g.0 = (off + small_len) % (arena_bytes - small_len);
                            let dst = (wc_addr + off) as *mut u8;
                            crate::safecopy::copy_known(src.as_ptr(), dst, small_len);
                            g.1.push((off, tid * 10_000 + i * small_len, 0));
                        }
                    });
                }
                for tid in 0..large_threads {
                    let mu = mu.clone();
                    let bar = bar.clone();
                    let src = src_buf.clone();
                    s.spawn(move || {
                        bar.wait();
                        for i in 0..large_per_thread {
                            let mut g = mu.lock().unwrap();
                            let off = g.0;
                            g.0 = (off + large_len) % (arena_bytes - large_len);
                            let dst = (wc_addr + off) as *mut u8;
                            crate::safecopy::copy_known(src.as_ptr(), dst, large_len);
                            g.1.push((off, 0x100_0000 + tid * 0x10_0000 + i * large_len, 0));
                        }
                    });
                }
            });
            t0.elapsed().as_secs_f64() * 1000.0
        };

        // 2) TLS lanes (32 KiB per-thread chunks, zero global lock on small copies) +
        //    unlocked IN_FLIGHT slots for large copies + global COPY_SEQ ordering.
        let tls_ms = {
            let global_feed = Arc::new(Mutex::new((
                0usize,
                Vec::<(usize, usize, u64)>::with_capacity(10_000),
                0u64,
            )));
            let in_flight = Arc::new(crate::staging::InFlightTable::new());
            let seq = Arc::new(AlignedSeq(AtomicU64::new(1)));
            let bar = Arc::new(Barrier::new(total_threads));
            let t0 = Instant::now();
            std::thread::scope(|s| {
                for tid in 0..small_threads {
                    let gf = global_feed.clone();
                    let inf = in_flight.clone();
                    let seq = seq.clone();
                    let bar = bar.clone();
                    let src = src_buf.clone();
                    s.spawn(move || {
                        let mut chunk_off = 0usize;
                        let mut chunk_used = TLS_CHUNK_BYTES;
                        let mut local = Vec::<(usize, usize, u64)>::with_capacity(384);
                        bar.wait();
                        for i in 0..small_per_thread {
                            let addr = tid * 10_000 + i * small_len;
                            inf.wait_overlapping_lockfree(addr, addr + small_len);
                            if TLS_CHUNK_BYTES - chunk_used < small_len {
                                let mut g = gf.lock().unwrap();
                                g.1.extend(local.drain(..));
                                chunk_off = g.0;
                                g.0 = (chunk_off + TLS_CHUNK_BYTES) % (arena_bytes - TLS_CHUNK_BYTES);
                                chunk_used = 0;
                            }
                            let off = chunk_off + chunk_used;
                            chunk_used += small_len;
                            let dst = (wc_addr + off) as *mut u8;
                            crate::safecopy::copy_known(src.as_ptr(), dst, small_len);
                            let s_num = seq.0.fetch_add(1, Ordering::AcqRel);
                            local.push((off, addr, s_num));
                        }
                        if !local.is_empty() {
                            gf.lock().unwrap().1.extend(local);
                        }
                    });
                }
                for tid in 0..large_threads {
                    let gf = global_feed.clone();
                    let inf = in_flight.clone();
                    let seq = seq.clone();
                    let bar = bar.clone();
                    let src = src_buf.clone();
                    s.spawn(move || {
                        bar.wait();
                        for i in 0..large_per_thread {
                            let addr = 0x100_0000 + tid * 0x10_0000 + i * large_len;
                            let (off, slot) = {
                                let mut g = gf.lock().unwrap();
                                let off = g.0;
                                g.0 = (off + large_len) % (arena_bytes - large_len);
                                let slot = inf.claim(&mut g.2, addr, addr + large_len);
                                let s_num = seq.0.fetch_add(1, Ordering::AcqRel);
                                g.1.push((off, addr, s_num));
                                (off, slot)
                            };
                            let dst = (wc_addr + off) as *mut u8;
                            crate::safecopy::copy_known(src.as_ptr(), dst, large_len);
                            if let Some((idx, gen_num)) = slot {
                                inf.finish(idx, gen_num);
                            }
                        }
                    });
                }
            });
            let mut g = global_feed.lock().unwrap();
            g.1.sort_unstable_by_key(|e| e.2);
            assert_eq!(
                g.1.len(),
                small_threads * small_per_thread + large_threads * large_per_thread
            );
            t0.elapsed().as_secs_f64() * 1000.0
        };

        eprintln!(
            "bench_cpug_feed_tls_lanes [WC 8-small+2-large]: legacy_global_mutex={legacy_ms:.4} ms/f -> tls_lanes_unlocked={tls_ms:.4} ms/f ({:.2}x, saved {:.4} ms/f)",
            legacy_ms / tls_ms.max(0.0001),
            legacy_ms - tls_ms
        );

        // SAFETY: free WC test allocation.
        unsafe { VirtualFree(wc_ptr.cast(), 0, MEM_RELEASE) };
    }
}
