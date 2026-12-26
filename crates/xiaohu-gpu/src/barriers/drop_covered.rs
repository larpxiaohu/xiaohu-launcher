//! Cross-list dropping of empty and covered barrier-only command lists within
//! a single `ExecuteCommandLists` submission group (`XIAOHU_BARRIER_DROP_COVERED`,
//! default OFF).
//!
//! Each standalone command list boundary carrying only global barriers adds a
//! small GPU idle bubble (several microseconds) even when the preceding kept
//! list ends with, or the following kept list begins with, global barriers that
//! already enforce every synchronization and cache-visibility edge.
//!
//! Safety invariants enforced here and in `crate::host`:
//! - Only title-owned command lists whose recorded GPU commands are exclusively
//!   enhanced global barriers (or completely empty) and resubmitted title sync
//!   lists (`Host::sync_list`) are candidates.
//! - Lists containing any GPU work (draws, dispatches, indirect executions,
//!   copies, clears, resolves, queries, markers, ray-tracing builds/copies),
//!   any texture barrier, any legacy or resource-scoped barrier, any fence
//!   signal / bottom-of-pipe write (`ends_at_write`), or any layer-owned pass
//!   are never dropped.
//! - Dropping operates strictly inside a single `ExecuteCommandLists` slice on
//!   a single host queue (never across `scopes::Scopes` cuts, `ends` fence
//!   signals, or cross-queue waits).
//! - Global barrier coverage follows D3D12 Enhanced Barrier semantics strictly:
//!   `ACCESS_COMMON` covers buffer and `COMMON`-layout texture accesses only
//!   (never render-target, depth-stencil, resolve, shading-rate, or RTAS
//!   accesses), and split barriers are never covered.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use super::{
    ACCESS_COMMON, ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_INDIRECT_ARGUMENT, ACCESS_NO_ACCESS,
    ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, FULL, Global, SYNC_ALL, SYNC_ALL_SHADING,
    SYNC_COMPUTE_SHADING, SYNC_DEPTH_STENCIL, SYNC_NONE, SYNC_PIXEL_SHADING, SYNC_RENDER_TARGET, Texture,
};
use crate::host::HostList;

// Composite and additional D3D12_BARRIER_SYNC bits.
const SYNC_DRAW: u32 = 0x2;
const SYNC_INDEX_INPUT: u32 = 0x4;
const SYNC_VERTEX_SHADING: u32 = 0x8;
const SYNC_RAYTRACING: u32 = 0x100;
const SYNC_NON_PIXEL_SHADING: u32 = 0x2000;
const SYNC_SPLIT: u32 = 0x8000_0000;

// Buffer accesses (which have no layout) and COMMON-layout texture accesses:
// the exact set of specific access bits covered by `D3D12_BARRIER_ACCESS_COMMON`
// in an enhanced global barrier. Render-target, depth-stencil, resolve,
// shading-rate, and RTAS accesses are deliberately excluded.
const ACCESS_VERTEX_BUFFER: u32 = 0x1;
const ACCESS_CONSTANT_BUFFER: u32 = 0x2;
const ACCESS_INDEX_BUFFER: u32 = 0x4;
const ACCESS_STREAM_OUTPUT: u32 = 0x100;
const COMMON_COVERED_ACCESSES: u32 = ACCESS_VERTEX_BUFFER
    | ACCESS_CONSTANT_BUFFER
    | ACCESS_INDEX_BUFFER
    | ACCESS_UNORDERED_ACCESS
    | ACCESS_SHADER_RESOURCE
    | ACCESS_STREAM_OUTPUT
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_DEST
    | ACCESS_COPY_SOURCE;

/// Expands composite `D3D12_BARRIER_SYNC` bits (`DRAW`, `ALL_SHADING`,
/// `NON_PIXEL_SHADING`) into their constituent stage bits so subset checks are
/// exact across equivalent encodings.
#[inline]
const fn expand_sync(sync: u32) -> u32 {
    let mut out = sync;
    if out & SYNC_DRAW != 0 {
        out = (out & !SYNC_DRAW)
            | SYNC_INDEX_INPUT
            | SYNC_VERTEX_SHADING
            | SYNC_PIXEL_SHADING
            | SYNC_DEPTH_STENCIL
            | SYNC_RENDER_TARGET;
    }
    if out & SYNC_ALL_SHADING != 0 {
        out = (out & !SYNC_ALL_SHADING)
            | SYNC_VERTEX_SHADING
            | SYNC_PIXEL_SHADING
            | SYNC_COMPUTE_SHADING
            | SYNC_RAYTRACING;
    }
    if out & SYNC_NON_PIXEL_SHADING != 0 {
        out = (out & !SYNC_NON_PIXEL_SHADING) | SYNC_VERTEX_SHADING | SYNC_COMPUTE_SHADING | SYNC_RAYTRACING;
    }
    out
}

/// Whether `covering` enforces every pipeline-stage dependency of `covered`.
#[inline]
const fn sync_covers(covering: u32, covered: u32) -> bool {
    if (covering | covered) & SYNC_SPLIT != 0 {
        return false;
    }
    if covered == SYNC_NONE {
        return true;
    }
    if covering & SYNC_ALL != 0 {
        return true;
    }
    let a = expand_sync(covering);
    let b = expand_sync(covered);
    (b & !a) == 0
}

/// Whether `covering` enforces every cache flush/invalidation scope of `covered`
/// in an enhanced global barrier.
#[inline]
const fn access_covers(covering: u32, covered: u32) -> bool {
    if covering == covered || covered == ACCESS_NO_ACCESS {
        return true;
    }
    if covering == ACCESS_NO_ACCESS {
        return false;
    }
    if covering == ACCESS_COMMON {
        return (covered & !COMMON_COVERED_ACCESSES) == 0;
    }
    if covered == ACCESS_COMMON {
        return false;
    }
    (covered & !covering) == 0
}

/// Whether global barrier `covering` strictly covers every synchronization and
/// memory-visibility edge enforced by `covered` when no GPU work runs between
/// them on the same queue within the same `ExecuteCommandLists` group.
#[inline]
pub(crate) const fn global_covers(covering: Global, covered: Global) -> bool {
    sync_covers(covering.sync[0], covered.sync[0])
        && sync_covers(covering.sync[1], covered.sync[1])
        && access_covers(covering.access[0], covered.access[0])
        && access_covers(covering.access[1], covered.access[1])
}

/// Maximum distinct global barriers tracked inline in a single edge run.
/// Runs exceeding this cap become conservative (`overflow = true`): they cover
/// nothing and are covered by nothing, avoiding heap allocation on hot paths.
const MAX_GLOBALS: usize = 16;

const EMPTY_GLOBAL: Global = Global { sync: [0, 0], access: [0, 0] };

/// Compact, allocation-free set of global barriers recorded with no intervening
/// GPU work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BarrierRun {
    globals: [Global; MAX_GLOBALS],
    len: u8,
    overflow: bool,
    has_cp_read: bool,
}

impl Default for BarrierRun {
    fn default() -> Self {
        Self::empty()
    }
}

impl BarrierRun {
    #[inline]
    pub(crate) const fn empty() -> Self {
        Self { globals: [EMPTY_GLOBAL; MAX_GLOBALS], len: 0, overflow: false, has_cp_read: false }
    }

    #[inline]
    pub(crate) const fn full() -> Self {
        let mut globals = [EMPTY_GLOBAL; MAX_GLOBALS];
        globals[0] = FULL;
        Self { globals, len: 1, overflow: false, has_cp_read: false }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.len = 0;
        self.overflow = false;
        self.has_cp_read = false;
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0 && !self.overflow
    }

    #[inline]
    pub(crate) fn has_cp_read(&self) -> bool {
        self.has_cp_read
    }

    #[inline]
    pub(crate) fn slice(&self) -> &[Global] {
        &self.globals[..usize::from(self.len)]
    }

    /// Adds a single global barrier, maintaining a minimal incomparable set
    /// under [`global_covers`] to keep the inline buffer compact.
    pub(crate) fn push(&mut self, g: Global) {
        if g.targets_cp_read() {
            self.has_cp_read = true;
        }
        if self.overflow {
            return;
        }
        let len = usize::from(self.len);
        if self.globals[..len].iter().any(|&existing| global_covers(existing, g)) {
            return;
        }
        let mut write = 0usize;
        for i in 0..len {
            if !global_covers(g, self.globals[i]) {
                self.globals[write] = self.globals[i];
                write += 1;
            }
        }
        if write < MAX_GLOBALS {
            self.globals[write] = g;
            self.len = (write + 1) as u8;
        } else {
            self.overflow = true;
        }
    }

    pub(crate) fn add(&mut self, globals: &[Global]) {
        for &g in globals {
            self.push(g);
        }
    }

    pub(crate) fn join(&mut self, other: &Self) {
        self.has_cp_read |= other.has_cp_read;
        if other.overflow {
            self.overflow = true;
            return;
        }
        self.add(other.slice());
    }

    /// Whether every global barrier in `self` is covered by at least one global
    /// barrier in `other`.
    pub(crate) fn covered_by(&self, other: &Self) -> bool {
        if self.is_empty() || other.is_empty() || self.overflow || other.overflow {
            return false;
        }
        self.slice()
            .iter()
            .all(|&g| other.slice().iter().any(|&o| global_covers(o, g)))
    }

    /// Whether every global barrier in `self` is covered by at least one global
    /// barrier in either `left` or `right`.
    pub(crate) fn covered_by_pair(&self, left: &Self, right: &Self) -> bool {
        if self.is_empty() || self.overflow || left.overflow || right.overflow {
            return false;
        }
        if left.is_empty() && right.is_empty() {
            return false;
        }
        self.slice().iter().all(|&g| {
            left.slice().iter().any(|&o| global_covers(o, g))
                || right.slice().iter().any(|&o| global_covers(o, g))
        })
    }
}

/// Snapshot of a closed command list's barrier edges, read at submission time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EdgeSnapshot {
    pub(crate) works: u32,
    pub(crate) opaque: bool,
    pub(crate) has_textures: bool,
    pub(crate) head: BarrierRun,
    pub(crate) tail: BarrierRun,
}

#[derive(Default)]
struct Edges {
    works: u32,
    opaque: bool,
    has_textures: bool,
    head_closed: bool,
    head: BarrierRun,
    tail: BarrierRun,
}

// Fast-path atomic states for `OnList` so repeated draws/dispatches and resets
// of untouched lists avoid acquiring `OnList::inner`.
const STATE_EMPTY: u8 = 0;
const STATE_BARRIERS_ONLY: u8 = 1;
const STATE_WORK_CLEAN: u8 = 2;
const STATE_WORK_DIRTY: u8 = 3;
const STATE_OPAQUE: u8 = 4;

/// The first count of a recording ([`recorded`]): no two recordings share one.
fn new_count() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1 << 32);
    NEXT.fetch_add(1 << 32, Ordering::Relaxed)
}

/// A count that changes with every barrier and every piece of work recorded into `list` and with
/// its reset, and that no other recording has. Kept while `crate::fuse_groups` is on, which
/// alone asks.
pub(crate) fn recorded(list: &HostList) -> u64 {
    list.barrier_edges.recorded.load(Ordering::Relaxed)
}

/// Counts for [`recorded`], where somebody asks.
#[inline]
fn count(list: &HostList) {
    if crate::fuse_groups::enabled() {
        list.barrier_edges.recorded.fetch_add(1, Ordering::Relaxed);
    }
}

/// Per-`HostList` barrier-edge tracker.
pub(crate) struct OnList {
    /// [`recorded`].
    recorded: AtomicU64,
    state: AtomicU8,
    inner: Mutex<Edges>,
}

impl Default for OnList {
    fn default() -> Self {
        Self {
            recorded: AtomicU64::new(new_count()),
            state: AtomicU8::new(STATE_EMPTY),
            inner: Mutex::new(Edges::default()),
        }
    }
}

impl OnList {
    /// Resets edge tracking when a `HostList` is cleared for reuse.
    #[inline]
    pub(crate) fn reset(&self) {
        self.recorded.store(new_count(), Ordering::Relaxed);
        if self.state.load(Ordering::Acquire) == STATE_EMPTY {
            return;
        }
        let mut e = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        *e = Edges::default();
        self.state.store(STATE_EMPTY, Ordering::Release);
    }

    /// Notes that GPU work (or another non-barrier command) was recorded.
    #[inline]
    pub(crate) fn note_work(&self) {
        let s = self.state.load(Ordering::Acquire);
        if s == STATE_WORK_CLEAN || s == STATE_OPAQUE {
            return;
        }
        let mut e = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if e.opaque {
            self.state.store(STATE_OPAQUE, Ordering::Release);
            return;
        }
        e.works = e.works.saturating_add(1);
        e.head_closed = true;
        e.tail.clear();
        self.state.store(STATE_WORK_CLEAN, Ordering::Release);
    }

    /// Notes a legacy barrier, resource-scoped barrier, or other command whose
    /// ordering semantics are opaque to global-barrier subsumption.
    #[inline]
    pub(crate) fn note_opaque(&self) {
        if self.state.load(Ordering::Acquire) == STATE_OPAQUE {
            return;
        }
        let mut e = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        e.opaque = true;
        e.head_closed = true;
        e.tail.clear();
        self.state.store(STATE_OPAQUE, Ordering::Release);
    }

    /// Notes an enhanced `Barrier` call containing `globals` and `textures`
    /// (already normalized for the list's queue type).
    pub(crate) fn note_barrier(&self, globals: &[Global], textures: &[Texture]) {
        if globals.is_empty() && textures.is_empty() {
            return;
        }
        if self.state.load(Ordering::Acquire) == STATE_OPAQUE {
            return;
        }
        let mut e = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if e.opaque {
            self.state.store(STATE_OPAQUE, Ordering::Release);
            return;
        }
        if textures.is_empty() {
            if !e.head_closed {
                e.head.add(globals);
            }
            e.tail.add(globals);
        } else {
            e.has_textures = true;
            // A mixed global+texture Barrier() call executes both groups at the
            // same synchronization point. Only allow its globals on an edge if
            // no texture uses SYNC_NONE or ACCESS_NO_ACCESS; never let later
            // calls after textures extend `head` or earlier calls survive in `tail`.
            let safe_mixed = textures.iter().all(|t| {
                t.sync[0] != SYNC_NONE
                    && t.sync[1] != SYNC_NONE
                    && t.access[0] != ACCESS_NO_ACCESS
                    && t.access[1] != ACCESS_NO_ACCESS
            });
            if safe_mixed && !globals.is_empty() {
                if !e.head_closed {
                    e.head.add(globals);
                }
                e.head_closed = true;
                e.tail.clear();
                e.tail.add(globals);
            } else {
                e.head_closed = true;
                e.tail.clear();
            }
        }
        let next = if e.works > 0 {
            if e.tail.is_empty() { STATE_WORK_CLEAN } else { STATE_WORK_DIRTY }
        } else {
            STATE_BARRIERS_ONLY
        };
        self.state.store(next, Ordering::Release);
    }

    /// Reads the list's finalized edges at submission time.
    pub(crate) fn snapshot(&self) -> EdgeSnapshot {
        if self.state.load(Ordering::Acquire) == STATE_EMPTY {
            return EdgeSnapshot::default();
        }
        let e = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        EdgeSnapshot {
            works: e.works,
            opaque: e.opaque,
            has_textures: e.has_textures,
            head: e.head,
            tail: e.tail,
        }
    }
}

/// Records GPU work on `list` when `XIAOHU_BARRIER_DROP_COVERED` is enabled.
#[inline]
pub(crate) fn work(list: &HostList) {
    count(list);
    if crate::perf_flags::barrier_drop_covered() {
        list.barrier_edges.note_work();
    }
}

/// Records an opaque barrier/command on `list` when `XIAOHU_BARRIER_DROP_COVERED`
/// is enabled.
#[inline]
pub(crate) fn opaque(list: &HostList) {
    count(list);
    if crate::perf_flags::barrier_drop_covered() {
        list.barrier_edges.note_opaque();
    }
}

/// Records an enhanced barrier call on `list` when `XIAOHU_BARRIER_DROP_COVERED`
/// is enabled (applying `compute_global` when `list` is a compute-typed list so
/// the tracked barriers match what D3D12 actually received).
#[inline]
pub(crate) fn barrier(list: &HostList, globals: &[Global], textures: &[Texture]) {
    count(list);
    if !crate::perf_flags::barrier_drop_covered() {
        return;
    }
    if globals.is_empty() && textures.is_empty() {
        return;
    }
    if crate::queues::compute_typed() && list.is_compute() && !globals.is_empty() {
        let mut mapped = [EMPTY_GLOBAL; MAX_GLOBALS];
        if globals.len() <= MAX_GLOBALS {
            for (dst, &src) in mapped.iter_mut().zip(globals.iter()) {
                *dst = super::compute_global(src);
            }
            list.barrier_edges.note_barrier(&mapped[..globals.len()], textures);
        } else {
            let mapped: Vec<Global> = globals.iter().map(|&g| super::compute_global(g)).collect();
            list.barrier_edges.note_barrier(&mapped, textures);
        }
    } else {
        list.barrier_edges.note_barrier(globals, textures);
    }
}

/// Classification of one command list inside a single `ExecuteCommandLists`
/// slice on one host queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListKind {
    /// Layer list (prelude, pool-init, copyback, compare, `own`) or opaque
    /// title list: never dropped, breaks barrier coverage across it.
    Opaque,
    /// Non-droppable list (work, texture transitions, fence write, queries,
    /// etc.) with known leading and trailing global barriers.
    Work { head: BarrierRun, tail: BarrierRun },
    /// Completely empty title list (zero GPU commands, zero barriers).
    Empty,
    /// Title list (or resubmitted title `sync_list`) holding only global
    /// barriers.
    Barriers { run: BarrierRun, is_sync: bool },
}

/// Decision for each entry in an `ExecuteCommandLists` slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropReason {
    Kept,
    Empty,
    CoveredByPrev,
    CoveredByNext,
}

impl DropReason {
    #[inline]
    pub(crate) fn is_dropped(self) -> bool {
        self != Self::Kept
    }
}

/// Plans which lists in a single `ExecuteCommandLists` slice can be omitted
/// without changing any synchronization or memory-visibility ordering.
///
/// Two-pass algorithm over `entries`:
/// 1. Forward pass (left to right): drops `Empty` lists and any `Barriers` list
///    fully covered by the accumulated trailing barriers of earlier kept lists
///    in the same work-free interval; records `prev_before[i]` for each entry
///    kept in pass 1.
/// 2. Backward pass (right to left): among `Barriers` lists kept by pass 1,
///    drops any list fully covered by `prev_before[i]` union the accumulated
///    leading barriers of permanently-kept later lists in the same work-free
///    interval.
///
/// Because pass 2 finalizes kept lists strictly right-to-left and `prev_before`
/// flows strictly left-to-right from anchors, two mutually covering lists can
/// never both be dropped.
pub(crate) fn plan_execute_group(entries: &[ListKind], decisions: &mut Vec<DropReason>) -> bool {
    plan_execute_group_for(entries, decisions, crate::perf_flags::barrier_keep_indirect_reads())
}

/// Same as [`plan_execute_group`], parameterized by `keep_cp_reads`
/// (`XIAOHU_BARRIER_KEEP_INDIRECT_READS`). When `keep_cp_reads` is true, any
/// barrier-only list whose barriers target a command-processor or copy-engine
/// read (indirect arguments, index buffers, copy sources) is never dropped.
pub(crate) fn plan_execute_group_for(
    entries: &[ListKind],
    decisions: &mut Vec<DropReason>,
    keep_cp_reads: bool,
) -> bool {
    decisions.clear();
    decisions.resize(entries.len(), DropReason::Kept);
    if entries.is_empty() {
        return false;
    }

    // Stack-backed scratch for common group sizes, heap fallback for huge submissions.
    let mut prev_before_inline = [BarrierRun::empty(); 64];
    let mut prev_before_heap: Vec<BarrierRun>;
    let prev_before: &mut [BarrierRun] = if entries.len() <= prev_before_inline.len() {
        &mut prev_before_inline[..entries.len()]
    } else {
        prev_before_heap = vec![BarrierRun::empty(); entries.len()];
        &mut prev_before_heap[..]
    };

    let mut any_dropped = false;
    let mut prev_tail = BarrierRun::empty();

    // Pass 1: forward (empty lists + covered by preceding lists).
    for (i, entry) in entries.iter().enumerate() {
        match *entry {
            ListKind::Opaque => {
                prev_tail.clear();
            }
            ListKind::Work { tail, .. } => {
                prev_tail = tail;
            }
            ListKind::Empty => {
                decisions[i] = DropReason::Empty;
                any_dropped = true;
            }
            ListKind::Barriers { run, .. } => {
                if run.covered_by(&prev_tail) {
                    if keep_cp_reads && run.has_cp_read() {
                        super::note_kept_drop_covered();
                        prev_before[i] = prev_tail;
                        prev_tail.join(&run);
                    } else {
                        decisions[i] = DropReason::CoveredByPrev;
                        any_dropped = true;
                    }
                } else {
                    prev_before[i] = prev_tail;
                    prev_tail.join(&run);
                }
            }
        }
    }

    // Pass 2: backward (covered by following kept lists, or jointly by prev + next).
    let mut next_head = BarrierRun::empty();
    for i in (0..entries.len()).rev() {
        if decisions[i].is_dropped() {
            continue;
        }
        match entries[i] {
            ListKind::Opaque => {
                next_head.clear();
            }
            ListKind::Work { head, .. } => {
                next_head = head;
            }
            ListKind::Empty => {}
            ListKind::Barriers { run, .. } => {
                if run.covered_by_pair(&prev_before[i], &next_head) {
                    if keep_cp_reads && run.has_cp_read() {
                        if !run.covered_by(&prev_before[i]) {
                            super::note_kept_drop_covered();
                        }
                        next_head.join(&run);
                    } else {
                        decisions[i] = DropReason::CoveredByNext;
                        any_dropped = true;
                    }
                } else {
                    next_head.join(&run);
                }
            }
        }
    }

    any_dropped
}

// Per-second telemetry counters (read and reset once per second by `report_second`).
const C_SEEN: usize = 0;
const C_DROPPED_PREV: usize = 1;
const C_DROPPED_NEXT: usize = 2;
const C_DROPPED_SYNC: usize = 3;
const C_DROPPED_EMPTY: usize = 4;
const C_KEPT_BARE: usize = 5;
const C_COUNT: usize = 6;

static COUNTERS: [AtomicU64; C_COUNT] = [const { AtomicU64::new(0) }; C_COUNT];

/// Records outcomes of one planned `ExecuteCommandLists` slice into the
/// per-second counters.
pub(crate) fn record_plan(entries: &[ListKind], decisions: &[DropReason]) {
    let mut seen = 0u64;
    let mut prev = 0u64;
    let mut next = 0u64;
    let mut sync = 0u64;
    let mut empty = 0u64;
    let mut kept_bare = 0u64;
    for (entry, &decision) in entries.iter().zip(decisions.iter()) {
        seen += 1;
        match decision {
            DropReason::Empty => empty += 1,
            DropReason::CoveredByPrev => {
                prev += 1;
                if matches!(entry, ListKind::Barriers { is_sync: true, .. }) {
                    sync += 1;
                }
            }
            DropReason::CoveredByNext => {
                next += 1;
                if matches!(entry, ListKind::Barriers { is_sync: true, .. }) {
                    sync += 1;
                }
            }
            DropReason::Kept => {
                if matches!(entry, ListKind::Barriers { .. }) {
                    kept_bare += 1;
                }
            }
        }
    }
    if seen > 0 {
        COUNTERS[C_SEEN].fetch_add(seen, Ordering::Relaxed);
    }
    if prev > 0 {
        COUNTERS[C_DROPPED_PREV].fetch_add(prev, Ordering::Relaxed);
    }
    if next > 0 {
        COUNTERS[C_DROPPED_NEXT].fetch_add(next, Ordering::Relaxed);
    }
    if sync > 0 {
        COUNTERS[C_DROPPED_SYNC].fetch_add(sync, Ordering::Relaxed);
    }
    if empty > 0 {
        COUNTERS[C_DROPPED_EMPTY].fetch_add(empty, Ordering::Relaxed);
    }
    if kept_bare > 0 {
        COUNTERS[C_KEPT_BARE].fetch_add(kept_bare, Ordering::Relaxed);
    }
}

/// Logs one summary line per second when `XIAOHU_BARRIER_DROP_COVERED` is on.
/// Called from `Meter::frame_at`'s 1-second background report job.
pub(crate) fn report_second(frames: f64) {
    if !crate::perf_flags::barrier_drop_covered() {
        return;
    }
    let denom = frames.max(1.0);
    let take = |idx: usize| COUNTERS[idx].swap(0, Ordering::Relaxed);
    let seen = take(C_SEEN);
    let prev = take(C_DROPPED_PREV);
    let next = take(C_DROPPED_NEXT);
    let sync = take(C_DROPPED_SYNC);
    let empty = take(C_DROPPED_EMPTY);
    let kept_bare = take(C_KEPT_BARE);
    let dropped_total = prev + next + empty;
    tracing::info!(
        "barriers: drop covered (XIAOHU_BARRIER_DROP_COVERED) per frame ({frames:.0} f): \
         dropped {:.1} (by prev {:.1}, by next {:.1}, sync {:.1}, empty {:.1}) of {:.1} lists; \
         kept barrier-only {:.1}",
        dropped_total as f64 / denom,
        prev as f64 / denom,
        next as f64 / denom,
        sync as f64 / denom,
        empty as f64 / denom,
        seen as f64 / denom,
        kept_bare as f64 / denom,
    );
}

#[cfg(test)]
mod tests {
    use super::super::{
        ACCESS_DEPTH_STENCIL_READ, ACCESS_DEPTH_STENCIL_WRITE, ACCESS_RENDER_TARGET, ACCESS_RESOLVE_DEST,
        ACCESS_RESOLVE_SOURCE, ACCESS_SHADING_RATE_SOURCE, LAYOUT_COMMON, LAYOUT_RENDER_TARGET, SYNC_COPY,
        SYNC_EXECUTE_INDIRECT, SYNC_RESOLVE,
    };
    use super::*;

    const UAV: Global = Global {
        sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
    };

    const COPY_TO_COMPUTE: Global = Global {
        sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
        access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
    };

    const COMPUTE_TO_COPY: Global = Global {
        sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
    };

    const INDIRECT_CLAMP: Global = Global {
        sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
    };

    fn run_of(globals: &[Global]) -> BarrierRun {
        let mut r = BarrierRun::empty();
        r.add(globals);
        r
    }

    fn safe_tex() -> Texture {
        Texture {
            sync: [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING],
            access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_COMMON],
            resource: std::ptr::null_mut(),
            sub: [0; 6],
            flags: 0,
        }
    }

    fn sync_none_tex() -> Texture {
        Texture {
            sync: [SYNC_NONE, SYNC_PIXEL_SHADING],
            access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_COMMON, LAYOUT_COMMON],
            resource: std::ptr::null_mut(),
            sub: [0; 6],
            flags: 0,
        }
    }

    #[test]
    fn global_covers_strict_d3d12_sync_and_access_semantics() {
        // FULL covers common buffer/compute/copy/indirect barriers, never the reverse.
        assert!(global_covers(FULL, FULL));
        assert!(global_covers(FULL, UAV));
        assert!(global_covers(FULL, COPY_TO_COMPUTE));
        assert!(global_covers(FULL, COMPUTE_TO_COPY));
        assert!(global_covers(FULL, INDIRECT_CLAMP));
        assert!(!global_covers(UAV, FULL));
        assert!(!global_covers(COPY_TO_COMPUTE, COMPUTE_TO_COPY));

        // ACCESS_COMMON must NOT cover non-COMMON texture or RTAS accesses.
        const RTAS_READ: u32 = 0x4000;
        const RTAS_WRITE: u32 = 0x8000;
        for forbidden in [
            ACCESS_RENDER_TARGET,
            ACCESS_DEPTH_STENCIL_WRITE,
            ACCESS_DEPTH_STENCIL_READ,
            ACCESS_RESOLVE_DEST,
            ACCESS_RESOLVE_SOURCE,
            ACCESS_SHADING_RATE_SOURCE,
            RTAS_READ,
            RTAS_WRITE,
        ] {
            let before_only = Global { sync: [SYNC_ALL, SYNC_ALL], access: [forbidden, ACCESS_COMMON] };
            let after_only = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, forbidden] };
            assert!(!global_covers(FULL, before_only), "FULL must not cover before={forbidden:#x}");
            assert!(!global_covers(FULL, after_only), "FULL must not cover after={forbidden:#x}");
            // Exact match still covers itself.
            assert!(global_covers(before_only, before_only));
        }

        // Composite sync expansion: ALL_SHADING and DRAW.
        let all_shading = Global {
            sync: [SYNC_ALL_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE],
        };
        assert!(global_covers(all_shading, UAV));
        let non_pixel = Global {
            sync: [SYNC_NON_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        assert!(global_covers(all_shading, non_pixel));
        assert!(!global_covers(non_pixel, all_shading));
        assert!(!global_covers(all_shading, COPY_TO_COMPUTE));

        let draw_sync = Global {
            sync: [SYNC_DRAW, SYNC_DRAW],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
        };
        let pixel_sync = Global {
            sync: [SYNC_PIXEL_SHADING, SYNC_VERTEX_SHADING],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
        };
        assert!(global_covers(draw_sync, pixel_sync));
        assert!(!global_covers(draw_sync, UAV));

        // SYNC_SPLIT is never covered and never covers.
        let split = Global {
            sync: [SYNC_ALL | SYNC_SPLIT, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        assert!(!global_covers(FULL, split));
        assert!(!global_covers(split, UAV));
        assert!(!global_covers(split, split));

        // ACCESS_NO_ACCESS is covered by any access, covers only NO_ACCESS.
        let no_acc = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS],
        };
        assert!(global_covers(UAV, no_acc));
        assert!(!global_covers(no_acc, UAV));

        // Specific access never covers ACCESS_COMMON.
        let common_compute = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        assert!(global_covers(common_compute, UAV));
        assert!(!global_covers(UAV, common_compute));
    }

    #[test]
    fn barrier_run_overflow_is_conservative() {
        let mut big = BarrierRun::empty();
        // Construct > MAX_GLOBALS pairwise-incomparable global barriers.
        let syncs = [
            SYNC_INDEX_INPUT,
            SYNC_VERTEX_SHADING,
            SYNC_PIXEL_SHADING,
            SYNC_DEPTH_STENCIL,
            SYNC_RENDER_TARGET,
            SYNC_COMPUTE_SHADING,
            SYNC_RAYTRACING,
            SYNC_COPY,
            SYNC_RESOLVE,
            SYNC_EXECUTE_INDIRECT,
        ];
        for i in 0..syncs.len() {
            for j in 0..syncs.len() {
                if i != j {
                    big.push(Global {
                        sync: [syncs[i], syncs[j]],
                        access: [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
                    });
                }
            }
        }
        assert!(big.overflow);
        assert!(!big.covered_by(&BarrierRun::full()));
        assert!(!run_of(&[UAV]).covered_by(&big));
        assert!(!big.covered_by_pair(&BarrierRun::full(), &BarrierRun::full()));
    }

    #[test]
    fn on_list_tracks_head_tail_work_textures_and_opaque() {
        let tracker = OnList::default();
        assert_eq!(tracker.snapshot(), EdgeSnapshot::default());

        // Pure global barrier before work populates both head and tail.
        tracker.note_barrier(&[UAV], &[]);
        let s = tracker.snapshot();
        assert_eq!(s.works, 0);
        assert!(!s.opaque);
        assert!(!s.has_textures);
        assert_eq!(s.head, run_of(&[UAV]));
        assert_eq!(s.tail, run_of(&[UAV]));

        // Work preserves head and clears tail; repeated work stays clean.
        tracker.note_work();
        tracker.note_work();
        let s = tracker.snapshot();
        assert!(s.works >= 1);
        assert_eq!(s.head, run_of(&[UAV]));
        assert!(s.tail.is_empty());

        // Barrier after work populates tail without touching head.
        tracker.note_barrier(&[COPY_TO_COMPUTE], &[]);
        let s = tracker.snapshot();
        assert_eq!(s.head, run_of(&[UAV]));
        assert_eq!(s.tail, run_of(&[COPY_TO_COMPUTE]));

        // Pure global followed by safe mixed texture+global: head keeps earlier + mixed,
        // closes head, tail keeps only mixed globals.
        tracker.reset();
        tracker.note_barrier(&[UAV], &[]);
        tracker.note_barrier(&[COPY_TO_COMPUTE], &[safe_tex()]);
        tracker.note_barrier(&[COMPUTE_TO_COPY], &[]);
        let s = tracker.snapshot();
        assert!(s.has_textures);
        assert_eq!(s.head, run_of(&[UAV, COPY_TO_COMPUTE]));
        assert_eq!(s.tail, run_of(&[COPY_TO_COMPUTE, COMPUTE_TO_COPY]));

        // Texture barrier with SYNC_NONE closes head without adding its globals and clears tail.
        tracker.reset();
        tracker.note_barrier(&[FULL], &[sync_none_tex()]);
        let s = tracker.snapshot();
        assert!(s.has_textures);
        assert!(s.head.is_empty());
        assert!(s.tail.is_empty());

        // Opaque sticks until reset.
        tracker.reset();
        tracker.note_barrier(&[FULL], &[]);
        tracker.note_opaque();
        tracker.note_barrier(&[UAV], &[]);
        let s = tracker.snapshot();
        assert!(s.opaque);
        assert!(s.tail.is_empty());

        tracker.reset();
        assert_eq!(tracker.snapshot(), EdgeSnapshot::default());
    }

    #[test]
    fn plan_execute_group_covering_and_safety_cases() {
        let mut dec = Vec::new();

        // 1. Standalone barrier-only list is NEVER dropped.
        let entries = [ListKind::Barriers { run: BarrierRun::full(), is_sync: false }];
        assert!(!plan_execute_group(&entries, &mut dec));
        assert_eq!(dec, [DropReason::Kept]);

        // 2. Covered by preceding work list's tail (including across an Empty list).
        let entries = [
            ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::full() },
            ListKind::Empty,
            ListKind::Barriers { run: run_of(&[UAV]), is_sync: false },
            ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::empty() },
        ];
        assert!(plan_execute_group(&entries, &mut dec));
        assert_eq!(dec, [DropReason::Kept, DropReason::Empty, DropReason::CoveredByPrev, DropReason::Kept]);

        // 3. Covered by following work list's head.
        let entries = [
            ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::empty() },
            ListKind::Barriers { run: run_of(&[UAV]), is_sync: false },
            ListKind::Work { head: BarrierRun::full(), tail: BarrierRun::empty() },
        ];
        assert!(plan_execute_group(&entries, &mut dec));
        assert_eq!(dec, [DropReason::Kept, DropReason::CoveredByNext, DropReason::Kept]);

        // 4. Two identical FULL barrier-only lists: keeps ONE, never drops both!
        let entries = [
            ListKind::Barriers { run: BarrierRun::full(), is_sync: true },
            ListKind::Barriers { run: BarrierRun::full(), is_sync: false },
        ];
        assert!(plan_execute_group(&entries, &mut dec));
        assert_eq!(dec, [DropReason::Kept, DropReason::CoveredByPrev]);

        // 5. Escalating chain [UAV, COPY_TO_COMPUTE, FULL]: drops both narrows, keeps FULL.
        let entries = [
            ListKind::Barriers { run: run_of(&[UAV]), is_sync: false },
            ListKind::Barriers { run: run_of(&[COPY_TO_COMPUTE]), is_sync: false },
            ListKind::Barriers { run: BarrierRun::full(), is_sync: false },
        ];
        assert!(plan_execute_group(&entries, &mut dec));
        assert_eq!(dec, [DropReason::CoveredByNext, DropReason::CoveredByNext, DropReason::Kept]);

        // 6. Split coverage: prev tail covers A, next head covers B -> middle (A, B) dropped.
        let entries = [
            ListKind::Work { head: BarrierRun::empty(), tail: run_of(&[COPY_TO_COMPUTE]) },
            ListKind::Barriers { run: run_of(&[COPY_TO_COMPUTE, COMPUTE_TO_COPY]), is_sync: false },
            ListKind::Work { head: run_of(&[COMPUTE_TO_COPY]), tail: BarrierRun::empty() },
        ];
        assert!(plan_execute_group(&entries, &mut dec));
        assert_eq!(dec, [DropReason::Kept, DropReason::CoveredByNext, DropReason::Kept]);

        // 7. Incomparable middle barrier is NOT dropped.
        let entries = [
            ListKind::Work { head: BarrierRun::empty(), tail: run_of(&[COPY_TO_COMPUTE]) },
            ListKind::Barriers { run: run_of(&[COMPUTE_TO_COPY]), is_sync: false },
            ListKind::Work { head: run_of(&[COPY_TO_COMPUTE]), tail: BarrierRun::empty() },
        ];
        assert!(!plan_execute_group(&entries, &mut dec));
        assert_eq!(dec, [DropReason::Kept, DropReason::Kept, DropReason::Kept]);

        // 8. Opaque list breaks coverage in both directions.
        let entries = [
            ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::full() },
            ListKind::Opaque,
            ListKind::Barriers { run: run_of(&[UAV]), is_sync: false },
            ListKind::Opaque,
            ListKind::Work { head: BarrierRun::full(), tail: BarrierRun::empty() },
        ];
        assert!(!plan_execute_group(&entries, &mut dec));
        assert_eq!(dec, [DropReason::Kept; 5]);
    }

    #[test]
    fn plan_execute_group_preserves_every_barrier_across_random_sequences() {
        let palette = [
            BarrierRun::empty(),
            run_of(&[UAV]),
            run_of(&[COPY_TO_COMPUTE]),
            run_of(&[COMPUTE_TO_COPY]),
            run_of(&[INDIRECT_CLAMP]),
            run_of(&[COPY_TO_COMPUTE, COMPUTE_TO_COPY]),
            BarrierRun::full(),
        ];
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        let mut dec = Vec::new();
        for _ in 0..1000 {
            let len = (next() as usize % 12) + 1;
            let mut entries = Vec::with_capacity(len);
            for _ in 0..len {
                let kind = next() % 10;
                let entry = match kind {
                    0 => ListKind::Opaque,
                    1..=3 => ListKind::Work {
                        head: palette[next() as usize % palette.len()],
                        tail: palette[next() as usize % palette.len()],
                    },
                    4 => ListKind::Empty,
                    _ => {
                        let r = palette[1 + (next() as usize % (palette.len() - 1))];
                        ListKind::Barriers { run: r, is_sync: next() & 1 != 0 }
                    }
                };
                entries.push(entry);
            }

            plan_execute_group(&entries, &mut dec);
            assert_eq!(dec.len(), entries.len());

            // Invariant 1: Work and Opaque are never dropped.
            for (entry, &d) in entries.iter().zip(dec.iter()) {
                match entry {
                    ListKind::Opaque | ListKind::Work { .. } => assert_eq!(d, DropReason::Kept),
                    ListKind::Empty => assert_eq!(d, DropReason::Empty),
                    ListKind::Barriers { .. } => {}
                }
            }

            // Invariant 2: Within every work-free interval between anchors
            // (Work / Opaque / slice ends), every global barrier originally
            // executed in that interval is covered by the kept barriers in the
            // same interval.
            let mut idx = 0;
            while idx <= entries.len() {
                let mut orig = BarrierRun::empty();
                let mut kept = BarrierRun::empty();
                if idx > 0 {
                    if let ListKind::Work { tail, .. } = entries[idx - 1] {
                        orig.join(&tail);
                        kept.join(&tail);
                    }
                }
                while idx < entries.len() {
                    match entries[idx] {
                        ListKind::Empty => {}
                        ListKind::Barriers { run, .. } => {
                            orig.join(&run);
                            if !dec[idx].is_dropped() {
                                kept.join(&run);
                            }
                        }
                        ListKind::Work { head, .. } => {
                            orig.join(&head);
                            kept.join(&head);
                            idx += 1;
                            break;
                        }
                        ListKind::Opaque => {
                            idx += 1;
                            break;
                        }
                    }
                    idx += 1;
                }
                if !orig.is_empty() {
                    assert!(
                        orig.covered_by(&kept),
                        "interval barrier coverage lost!\nentries={entries:?}\ndecisions={dec:?}\norig={orig:?}\nkept={kept:?}"
                    );
                }
                if idx == entries.len() {
                    break;
                }
            }
        }
    }

    #[test]
    fn keep_cp_reads_preserves_cp_read_barrier_lists_while_dropping_shader_only_and_empty() {
        let index_read = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_INDEX_INPUT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDEX_BUFFER],
        };
        let mut mixed_full_and_indirect = BarrierRun::empty();
        mixed_full_and_indirect.push(FULL);
        mixed_full_and_indirect.push(INDIRECT_CLAMP);
        assert!(mixed_full_and_indirect.has_cp_read(), "FULL must not erase has_cp_read");

        for cp_run in [
            run_of(&[INDIRECT_CLAMP]),
            run_of(&[COMPUTE_TO_COPY]),
            run_of(&[index_read]),
            mixed_full_and_indirect,
        ] {
            // Covered by preceding FULL work tail (Pass 1).
            let entries_prev = [
                ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::full() },
                ListKind::Barriers { run: cp_run, is_sync: false },
                ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::empty() },
            ];
            let mut dec = Vec::new();
            assert!(plan_execute_group_for(&entries_prev, &mut dec, false));
            assert_eq!(dec, [DropReason::Kept, DropReason::CoveredByPrev, DropReason::Kept]);

            assert!(!plan_execute_group_for(&entries_prev, &mut dec, true));
            assert_eq!(dec, [DropReason::Kept, DropReason::Kept, DropReason::Kept]);

            // Covered by following FULL work head (Pass 2).
            let entries_next = [
                ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::empty() },
                ListKind::Barriers { run: cp_run, is_sync: false },
                ListKind::Work { head: BarrierRun::full(), tail: BarrierRun::empty() },
            ];
            assert!(plan_execute_group_for(&entries_next, &mut dec, false));
            assert_eq!(dec, [DropReason::Kept, DropReason::CoveredByNext, DropReason::Kept]);

            assert!(!plan_execute_group_for(&entries_next, &mut dec, true));
            assert_eq!(dec, [DropReason::Kept, DropReason::Kept, DropReason::Kept]);
        }

        // Shader-only UAV barriers and empty lists are still dropped with keep_cp_reads=true.
        let entries_shader = [
            ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::full() },
            ListKind::Empty,
            ListKind::Barriers { run: run_of(&[UAV]), is_sync: false },
            ListKind::Work { head: BarrierRun::empty(), tail: BarrierRun::empty() },
        ];
        let mut dec = Vec::new();
        assert!(plan_execute_group_for(&entries_shader, &mut dec, true));
        assert_eq!(
            dec,
            [DropReason::Kept, DropReason::Empty, DropReason::CoveredByPrev, DropReason::Kept]
        );
    }
}
