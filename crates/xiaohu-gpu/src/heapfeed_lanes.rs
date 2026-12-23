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
    EVENTS, Event, Feed, QUEUED, Queued, RANGE, can_coalesce_span, feed, heapfeed_fast, no_upload_memory,
    take,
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
}

impl LaneState {
    fn new() -> Self {
        Self {
            chunk: None,
            entries: Vec::with_capacity(64),
            event_counts: [0; 2 * EVENTS],
        }
    }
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
                let Some(m) = want.make() else {
                    no_upload_memory();
                    return None;
                };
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

    // Copy title bytes directly into this thread's WC upload slice while
    // holding only this thread's private uncontended `lane.state`.
    let seq = stamped(crate::perf_flags::feed_lane_handover(), || take(from, dst, copy_len));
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
    super::QUEUED_BYTES.fetch_add(len_u64, Ordering::Relaxed);
    lane.mark_dirty();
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
        let dst = unsafe { data_ptr.add(used) };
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
        super::QUEUED_BYTES.fetch_add(len_u64, Ordering::Relaxed);
    }
    if let Some(c) = g.chunk.as_mut() {
        c.used = used;
    }
    if !g.entries.is_empty() {
        lane.mark_dirty();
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
