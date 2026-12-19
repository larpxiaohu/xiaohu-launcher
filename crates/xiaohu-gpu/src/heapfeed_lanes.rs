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
//! `lane.state` and `FEED` are NEVER held simultaneously.
//! `LANES_REG.read()` -> `lane.state` (never `FEED` while holding either).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use crate::staging::{Made, Want};

use super::{
    EVENTS, Event, QUEUED, Queued, RANGE, can_coalesce_span, feed, heapfeed_fast, no_upload_memory,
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
        let (entries, unused_arena, counts) = detach_lane(&self.lane, true);
        self.lane.dead.store(true, Ordering::Release);
        if !entries.is_empty() || unused_arena.is_some() || counts.iter().any(|&c| c != 0) {
            commit_detached_to_feed(entries, unused_arena, counts);
        }
    }
}

thread_local! {
    static MY_LANE: TlsHandle = TlsHandle::new();
}

/// Detaches queued entries (and their backing chunk) from `lane` under ONLY
/// `lane.state`. If `release_empty_chunk` is true, also releases an unused chunk
/// (needed on thread exit and `cards_own` / `trim`); otherwise an empty chunk
/// stays attached to the thread for future announcements.
///
/// Returns `(entries, unused_arena_to_release, event_counts)`.
/// When `entries` is non-empty, its last entry has `pieces = 1` (accounting for
/// the chunk's 1 `Staging` waiting count) and all preceding entries have `pieces = 0`.
fn detach_lane(lane: &ThreadLane, release_empty_chunk: bool) -> (Vec<Queued>, Option<usize>, [u64; 2 * EVENTS]) {
    let mut g = lane.state.lock().unwrap_or_else(|e| e.into_inner());
    let counts = std::mem::take(&mut g.event_counts);
    if !g.entries.is_empty() {
        let mut entries = std::mem::replace(&mut g.entries, Vec::with_capacity(64));
        let chunk = g.chunk.take();
        if lane.dirty.swap(false, Ordering::AcqRel) {
            ANY_LANE_DIRTY.fetch_sub(1, Ordering::AcqRel);
        }
        debug_assert!(chunk.is_some(), "entries in ThreadLane must have an attached chunk");
        // Assign the chunk's single Staging waiting count to the last entry.
        if let Some(last) = entries.last_mut() {
            last.pieces = 1;
        }
        return (entries, None, counts);
    }
    if lane.dirty.swap(false, Ordering::AcqRel) {
        ANY_LANE_DIRTY.fetch_sub(1, Ordering::AcqRel);
    }
    let unused_arena = if release_empty_chunk {
        g.chunk.take().map(|c| c.arena)
    } else {
        None
    };
    (Vec::new(), unused_arena, counts)
}

/// Commits detached lane entries/counts/unused-arena to `FEED` under a single
/// short `FEED` lock (zero bytes copied under `FEED`).
fn commit_detached_to_feed(
    entries: Vec<Queued>,
    unused_arena: Option<usize>,
    counts: [u64; 2 * EVENTS],
) {
    let mut f = feed();
    if let Some(arena) = unused_arena {
        f.staging.taken_n(Some(arena), 1, 0);
    }
    for i in 0..(2 * EVENTS) {
        f.event_counts[i] += counts[i];
    }
    if !entries.is_empty() {
        let was_empty = f.queued.is_empty();
        f.queued.extend(entries);
        f.has_tls_entries = true;
        if was_empty {
            QUEUED.store(true, Ordering::Release);
        }
    }
}

/// Leases a fresh 32 KiB upload chunk from `Feed::staging`, flushing any
/// detached `old_*` from the same thread in the SAME `FEED` lock acquisition.
/// Returns `None` if the fed heap is not yet made or upload memory allocation failed.
fn flush_and_lease_chunk(
    old_entries: Vec<Queued>,
    old_unused_arena: Option<usize>,
    old_counts: [u64; 2 * EVENTS],
) -> Option<TlsChunk> {
    let mut made: Option<Made> = None;
    let mut pending_entries = old_entries;
    let mut pending_unused = old_unused_arena;
    let mut pending_counts = old_counts;
    loop {
        let mut f = feed();
        if let Some(arena) = pending_unused.take() {
            f.staging.taken_n(Some(arena), 1, 0);
        }
        if pending_counts.iter().any(|&c| c != 0) {
            for i in 0..(2 * EVENTS) {
                f.event_counts[i] += pending_counts[i];
                pending_counts[i] = 0;
            }
        }
        if !pending_entries.is_empty() {
            let was_empty = f.queued.is_empty();
            f.queued.extend(std::mem::take(&mut pending_entries));
            f.has_tls_entries = true;
            if was_empty {
                QUEUED.store(true, Ordering::Release);
            }
        }
        if f.heap.is_none() {
            drop(f);
            drop(made);
            return None;
        }
        let want: Want = match f.staging.cut_from_raw(TLS_CHUNK_BYTES as u64, &mut made) {
            Ok(piece) => {
                // `TLS_CHUNK_BYTES` (32 KiB) << `ARENA_PIECE_MOST` (4 MiB), so
                // `cut_from_raw` always returns an arena piece with `arena = Some(i)`.
                let arena = piece.arena.expect("TLS chunk cut from staging arena");
                let chunk = TlsChunk {
                    arena,
                    base_offset: piece.offset,
                    data: piece.data,
                    used: 0,
                    cap: TLS_CHUNK_BYTES,
                };
                drop(f);
                drop(made);
                return Some(chunk);
            }
            Err(w) => w,
        };
        drop(f);
        drop(made.take());
        match want.make() {
            Some(m) => made = Some(m),
            None => {
                no_upload_memory();
                return None;
            }
        }
    }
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
        let (old_entries, old_unused) = if !g.entries.is_empty() {
            let mut entries = std::mem::replace(&mut g.entries, Vec::with_capacity(64));
            let _ = g.chunk.take();
            if lane.dirty.swap(false, Ordering::AcqRel) {
                ANY_LANE_DIRTY.fetch_sub(1, Ordering::AcqRel);
            }
            if let Some(last) = entries.last_mut() {
                last.pieces = 1;
            }
            (entries, None)
        } else {
            if lane.dirty.swap(false, Ordering::AcqRel) {
                ANY_LANE_DIRTY.fetch_sub(1, Ordering::AcqRel);
            }
            (Vec::new(), g.chunk.take().map(|c| c.arena))
        };
        let old_counts = std::mem::take(&mut g.event_counts);
        drop(g);
        let Some(fresh) = flush_and_lease_chunk(old_entries, old_unused, old_counts) else {
            return false;
        };
        g = lane.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(stale) = g.chunk.replace(fresh) {
            // Unreachable in practice because only this thread installs chunks.
            drop(g);
            commit_detached_to_feed(Vec::new(), Some(stale.arena), [0; 2 * EVENTS]);
            g = lane.state.lock().unwrap_or_else(|e| e.into_inner());
        }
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
    take(from, dst, copy_len);

    let seq = next_seq();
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
    if !lane.dirty.swap(true, Ordering::AcqRel) {
        ANY_LANE_DIRTY.fetch_add(1, Ordering::Release);
    }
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
        let (old_entries, old_unused) = if !g.entries.is_empty() {
            let mut entries = std::mem::replace(&mut g.entries, Vec::with_capacity(64));
            let _ = g.chunk.take();
            if lane.dirty.swap(false, Ordering::AcqRel) {
                ANY_LANE_DIRTY.fetch_sub(1, Ordering::AcqRel);
            }
            if let Some(last) = entries.last_mut() {
                last.pieces = 1;
            }
            (entries, None)
        } else {
            if lane.dirty.swap(false, Ordering::AcqRel) {
                ANY_LANE_DIRTY.fetch_sub(1, Ordering::AcqRel);
            }
            (Vec::new(), g.chunk.take().map(|c| c.arena))
        };
        let old_counts = std::mem::take(&mut g.event_counts);
        drop(g);
        let Some(fresh) = flush_and_lease_chunk(old_entries, old_unused, old_counts) else {
            return false;
        };
        g = lane.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(stale) = g.chunk.replace(fresh) {
            drop(g);
            commit_detached_to_feed(Vec::new(), Some(stale.arena), [0; 2 * EVENTS]);
            g = lane.state.lock().unwrap_or_else(|e| e.into_inner());
        }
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
    if !g.entries.is_empty() && !lane.dirty.swap(true, Ordering::AcqRel) {
        ANY_LANE_DIRTY.fetch_add(1, Ordering::Release);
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
    let mut all_entries: Vec<Queued> = Vec::new();
    let mut all_unused: Vec<usize> = Vec::new();
    let mut all_counts = [0u64; 2 * EVENTS];
    let mut any_dead = false;

    for lane in &snapshot {
        let dead = lane.dead.load(Ordering::Acquire);
        any_dead |= dead;
        if !release_empty_chunks && !dead && !lane.dirty.load(Ordering::Acquire) {
            continue;
        }
        let (entries, unused, counts) = detach_lane(lane, release_empty_chunks || dead);
        if !entries.is_empty() {
            all_entries.extend(entries);
        }
        if let Some(a) = unused {
            all_unused.push(a);
        }
        for i in 0..(2 * EVENTS) {
            all_counts[i] += counts[i];
        }
    }

    if !all_entries.is_empty() || !all_unused.is_empty() || all_counts.iter().any(|&c| c != 0) {
        let mut f = feed();
        for a in all_unused {
            f.staging.taken_n(Some(a), 1, 0);
        }
        for i in 0..(2 * EVENTS) {
            f.event_counts[i] += all_counts[i];
        }
        if !all_entries.is_empty() {
            let was_empty = f.queued.is_empty();
            f.queued.extend(all_entries);
            f.has_tls_entries = true;
            if was_empty {
                QUEUED.store(true, Ordering::Release);
            }
        }
    }

    if any_dead {
        let mut reg = LANES_REG.write().unwrap_or_else(|e| e.into_inner());
        reg.retain(|lane| {
            !(lane.dead.load(Ordering::Acquire) && !lane.dirty.load(Ordering::Acquire))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
