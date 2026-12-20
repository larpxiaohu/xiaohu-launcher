//! Low-overhead device-removal diagnostics:
//!
//! 1. Lock-free 16-entry bound-pipeline ring per command list type (`Direct` and
//!    `Compute`), recording the bound pipeline's shader hashes and draw/dispatch
//!    kind on every host `SetPipelineState` change. Steady-state hot-path cost
//!    when enabled is one relaxed load + two relaxed atomic stores per pipeline
//!    bind (zero locks, zero `lock`-prefixed RMWs, zero allocations).
//! 2. Lightweight per-present frame duration ring to flag whether a TDR-length
//!    frame preceded the device removal.
//! 3. Concise <=400-character ERROR summary line emitted FIRST on device loss
//!    (before the existing verbose flight/DRED report), plus a single copyable
//!    `device removal summary for a report:` line and the full 16-entry ring
//!    dump per command list type.
//!
//! Default ON. Set `XIAOHU_DEVLOSS_DIAG=0` (alias `VICTORY_DEVLOSS_DIAG=0`) to
//! opt out completely (zero hot-path stores and exact pre-existing removal logs).

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::perf_flags::TexObjAheadMode;

/// Number of recent pipeline binds retained per command list type.
pub(crate) const RING_LEN: usize = 16;
const RING_MASK: usize = RING_LEN - 1;
const SEQ_MASK: u64 = 0x00FF_FFFF;

/// Hard maximum character count of the short ERROR summary line.
pub(crate) const MAX_SUMMARY_CHARS: usize = 400;

const ENV_PRIMARY: &str = "XIAOHU_DEVLOSS_DIAG";
const ENV_ALIAS: &str = "VICTORY_DEVLOSS_DIAG";

/// Fast hot-path gate (default ON; resolved once at host device creation).
static ENABLED: AtomicBool = AtomicBool::new(true);
static INIT_ONCE: OnceLock<bool> = OnceLock::new();

/// Effective wave size configured at host creation (`32` or `64`, `0` unknown).
static EFFECTIVE_WAVE: AtomicU32 = AtomicU32::new(0);

/// Returns whether device-removal diagnostics are enabled.
#[inline(always)]
pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

fn resolve_enabled_from(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    xiaohu_core::switch::asked_either_in(ENV_PRIMARY, primary, ENV_ALIAS, alias).unwrap_or(true)
}

/// Resolves `XIAOHU_DEVLOSS_DIAG` / `VICTORY_DEVLOSS_DIAG` (default ON),
/// updates the hot-path gate, and logs one INFO line with feature counts.
pub(crate) fn init_at_host(dred_on: bool) -> bool {
    *INIT_ONCE.get_or_init(|| {
        let primary = std::env::var_os(ENV_PRIMARY);
        let alias = std::env::var_os(ENV_ALIAS);
        let on = resolve_enabled_from(primary.as_deref(), alias.as_deref());
        ENABLED.store(on, Ordering::Relaxed);
        let rep = crate::shader_replace::summary();
        let active_replacements = if rep.switched_off {
            0
        } else {
            rep.non_rt.saturating_add(rep.rt_active)
        };
        tracing::info!(
            on,
            ring_slots = RING_LEN,
            list_types = ListType::COUNT,
            dred_on,
            replacements = active_replacements,
            "devloss: device-removal bind ring and concise summary ready ({ENV_PRIMARY})"
        );
        on
    })
}

/// Records the effective host wave width resolved at device creation.
pub(crate) fn set_effective_wave(lanes: u32) {
    EFFECTIVE_WAVE.store(lanes, Ordering::Relaxed);
}

/// Returns the effective host wave width (`0` if not yet set).
pub(crate) fn effective_wave() -> u32 {
    EFFECTIVE_WAVE.load(Ordering::Relaxed)
}

/// Command list type bucket for the lock-free bind ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ListType {
    #[default]
    Direct = 0,
    Compute = 1,
}

impl ListType {
    pub(crate) const COUNT: usize = 2;

    /// Maps a title `D3D12_COMMAND_LIST_TYPE` (`0` = DIRECT, `2` = COMPUTE).
    #[inline(always)]
    pub(crate) const fn from_d3d12_kind(kind: u32) -> Self {
        if kind == 2 {
            Self::Compute
        } else {
            Self::Direct
        }
    }

    #[inline(always)]
    pub(crate) const fn index(self) -> usize {
        self as usize
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Compute => "compute",
        }
    }

    pub(crate) const fn tag(self) -> char {
        match self {
            Self::Direct => 'D',
            Self::Compute => 'C',
        }
    }
}

/// Draw or dispatch kind associated with a pipeline bind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum DrawKind {
    #[default]
    Unknown = 0,
    Draw = 1,
    Indexed = 2,
    Mesh = 3,
    Dispatch = 4,
    IndirectDraw = 5,
    IndirectIndexed = 6,
    IndirectMesh = 7,
    IndirectDispatch = 8,
}

impl DrawKind {
    #[inline(always)]
    pub(crate) const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Draw,
            2 => Self::Indexed,
            3 => Self::Mesh,
            4 => Self::Dispatch,
            5 => Self::IndirectDraw,
            6 => Self::IndirectIndexed,
            7 => Self::IndirectMesh,
            8 => Self::IndirectDispatch,
            _ => Self::Unknown,
        }
    }

    /// Compact 1-2 character code for the <=400-character summary line.
    pub(crate) const fn short_code(self) -> &'static str {
        match self {
            Self::Unknown => "?",
            Self::Draw => "D",
            Self::Indexed => "I",
            Self::Mesh => "M",
            Self::Dispatch => "C",
            Self::IndirectDraw => "iD",
            Self::IndirectIndexed => "iI",
            Self::IndirectMesh => "iM",
            Self::IndirectDispatch => "iC",
        }
    }

    /// Human-readable label for the full ring dump line.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Unknown => "bind",
            Self::Draw => "draw",
            Self::Indexed => "indexed",
            Self::Mesh => "mesh",
            Self::Dispatch => "dispatch",
            Self::IndirectDraw => "ind-draw",
            Self::IndirectIndexed => "ind-idx",
            Self::IndirectMesh => "ind-mesh",
            Self::IndirectDispatch => "ind-disp",
        }
    }
}

/// Primary stage kind of a registered `HostPipeline`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum StageKind {
    #[default]
    Vs = 0,
    Ms = 1,
    Cs = 2,
}

impl StageKind {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Vs => "vs",
            Self::Ms => "ms",
            Self::Cs => "cs",
        }
    }
}

/// Cold-path metadata stored once when a `HostPipeline` is created.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PipelineEntry {
    /// Primary shader hash: CS (compute), MS (mesh), or VS (graphics).
    pub(crate) primary_hash: u64,
    /// Secondary shader hash: PS (graphics/mesh), or `0` if absent.
    pub(crate) secondary_hash: u64,
    pub(crate) primary_stage: StageKind,
    /// True if any active stage in this pipeline uses a shader replacement.
    pub(crate) replaced: bool,
}

/// Append-only pipeline metadata table indexed by `pipeline_id - 1`.
/// Accessed only at PSO creation (cold) and device removal (crash).
static PIPELINES: Mutex<Vec<PipelineEntry>> = Mutex::new(Vec::new());

/// Registers a newly created `HostPipeline` and returns its 1-based `u32` ID
/// (`0` is reserved for empty ring slots).
pub(crate) fn register_pipeline(entry: PipelineEntry) -> u32 {
    let mut table = PIPELINES.lock().unwrap_or_else(|e| e.into_inner());
    let next = table.len().saturating_add(1);
    if next > u32::MAX as usize {
        return 0;
    }
    table.push(entry);
    next as u32
}

/// Packs `(pipeline_id, kind, seq)` into a single 64-bit atomic word so no slot
/// read can ever observe torn metadata even under concurrent recorders.
#[inline(always)]
const fn pack_slot(pipeline_id: u32, kind: DrawKind, seq: u64) -> u64 {
    (pipeline_id as u64) | ((kind as u64) << 32) | ((seq & SEQ_MASK) << 40)
}

#[inline(always)]
const fn unpack_slot(word: u64) -> (u32, DrawKind, u32) {
    let pipeline_id = word as u32;
    let kind = DrawKind::from_u8((word >> 32) as u8);
    let seq_lo = ((word >> 40) & SEQ_MASK) as u32;
    (pipeline_id, kind, seq_lo)
}

/// Raw entry read from a [`BindRing`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawBind {
    pub(crate) pipeline_id: u32,
    pub(crate) kind: DrawKind,
    pub(crate) seq_lo: u32,
}

/// Resolved bind entry ready for formatting and logging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedBind {
    pub(crate) entry: PipelineEntry,
    pub(crate) kind: DrawKind,
}

/// Lock-free 16-entry ring buffer of bound pipelines for one command list type.
///
/// Cache-line aligned so Direct and Compute rings never share a cache line.
/// Steady-state `record` cost is 1 relaxed load + 2 relaxed atomic stores
/// (`mov` + `mov` on x86-64, zero `lock` prefixes, zero fences).
#[repr(align(64))]
pub(crate) struct BindRing {
    head: AtomicU64,
    slots: [AtomicU64; RING_LEN],
}

impl BindRing {
    pub(crate) const fn new() -> Self {
        Self {
            head: AtomicU64::new(0),
            slots: [const { AtomicU64::new(0) }; RING_LEN],
        }
    }

    /// Records a pipeline bind with its draw/dispatch kind.
    ///
    /// Hot-path atomic operations:
    /// 1. `head.load(Relaxed)`
    /// 2. `slots[seq & 15].store(packed, Relaxed)` (atomic store #1)
    /// 3. `head.store(seq.wrapping_add(1), Relaxed)` (atomic store #2)
    #[inline(always)]
    pub(crate) fn record(&self, pipeline_id: u32, kind: DrawKind) {
        if pipeline_id == 0 {
            return;
        }
        let seq = self.head.load(Ordering::Relaxed);
        self.slots[(seq as usize) & RING_MASK]
            .store(pack_slot(pipeline_id, kind, seq), Ordering::Relaxed);
        self.head.store(seq.wrapping_add(1), Ordering::Relaxed);
    }

    /// Reads the ring lock-free and returns valid entries ordered newest-first.
    pub(crate) fn snapshot_newest_first(&self) -> Vec<RawBind> {
        let head = self.head.load(Ordering::Relaxed);
        let head_lo = (head & SEQ_MASK) as u32;
        let mut items: Vec<(i32, RawBind)> = Vec::with_capacity(RING_LEN);
        for slot in &self.slots {
            let word = slot.load(Ordering::Relaxed);
            if word == 0 {
                continue;
            }
            let (pipeline_id, kind, seq_lo) = unpack_slot(word);
            if pipeline_id == 0 {
                continue;
            }
            // Signed 24-bit modular distance from `head_lo`:
            // committed entries sit at -1 (newest) .. -16 (oldest);
            // an in-flight store before `head` advances sits at 0.
            let diff = ((seq_lo.wrapping_sub(head_lo) << 8) as i32) >> 8;
            items.push((diff, RawBind { pipeline_id, kind, seq_lo }));
        }
        items.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        items.into_iter().map(|(_, b)| b).collect()
    }

    #[cfg(test)]
    pub(crate) fn set_head_for_test(&self, head: u64) {
        self.head.store(head, Ordering::Relaxed);
    }
}

/// Global lock-free bind rings indexed by [`ListType`].
static RINGS: [BindRing; ListType::COUNT] = [BindRing::new(), BindRing::new()];

/// Records one pipeline bind on the hot path (`draw::State::bind_pso`).
///
/// With `XIAOHU_DEVLOSS_DIAG=0`, performs only 1 relaxed `AtomicBool` load and
/// returns immediately. With it ON (default), performs 2 relaxed atomic stores
/// into `RINGS[list_type]`.
#[inline(always)]
pub(crate) fn record_bind(list_type: ListType, pipeline_id: u32, kind: DrawKind) {
    if !enabled() {
        return;
    }
    RINGS[list_type.index()].record(pipeline_id, kind);
}

/// Snapshots and resolves the last 16 binds for `list_type` (newest first).
pub(crate) fn snapshot_resolved(list_type: ListType) -> Vec<ResolvedBind> {
    let raw = RINGS[list_type.index()].snapshot_newest_first();
    let table = PIPELINES.lock().unwrap_or_else(|e| e.into_inner());
    raw.into_iter()
        .filter_map(|b| {
            let entry = b.pipeline_id.checked_sub(1).and_then(|i| table.get(i as usize).copied())?;
            Some(ResolvedBind { entry, kind: b.kind })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Lightweight TDR-length frame watch (lock-free, once per present)
// ---------------------------------------------------------------------------

const FRAME_RING_LEN: usize = 8;
const FRAME_RING_MASK: usize = FRAME_RING_LEN - 1;
const SLOW_SUBMIT_WINDOW_US: u64 = 15_000_000;

/// Lock-free tracker of recent frame intervals and slow GPU submissions.
pub(crate) struct FrameWatch {
    last_present_us: AtomicU64,
    frame_cursor: AtomicU64,
    recent_ms: [AtomicU32; FRAME_RING_LEN],
    slow_submit_ms: AtomicU32,
    slow_submit_us: AtomicU64,
}

impl FrameWatch {
    pub(crate) const fn new() -> Self {
        Self {
            last_present_us: AtomicU64::new(0),
            frame_cursor: AtomicU64::new(0),
            recent_ms: [const { AtomicU32::new(0) }; FRAME_RING_LEN],
            slow_submit_ms: AtomicU32::new(0),
            slow_submit_us: AtomicU64::new(0),
        }
    }

    /// Records a completed present timestamp (`now_us` monotonic microseconds).
    #[inline]
    pub(crate) fn note_present_at(&self, now_us: u64) {
        let prev = self.last_present_us.swap(now_us, Ordering::Relaxed);
        if prev == 0 || now_us < prev {
            return;
        }
        let dt_ms = ((now_us - prev) / 1000).min(u64::from(u32::MAX)) as u32;
        let idx = self.frame_cursor.load(Ordering::Relaxed);
        self.recent_ms[(idx as usize) & FRAME_RING_MASK].store(dt_ms, Ordering::Relaxed);
        self.frame_cursor.store(idx.wrapping_add(1), Ordering::Relaxed);
    }

    /// Records a slow synchronous GPU submission (>250 ms) observed by `Host::submit`.
    pub(crate) fn note_slow_submission_at(&self, ms: u64, now_us: u64) {
        let clamped = ms.min(u64::from(u32::MAX)) as u32;
        self.slow_submit_ms.store(clamped, Ordering::Relaxed);
        self.slow_submit_us.store(now_us, Ordering::Relaxed);
    }

    /// Evaluates whether a TDR-length frame or submission preceded `now_us`.
    pub(crate) fn status_at(&self, tdr_delay_s: Option<u32>, now_us: u64) -> TdrFrameStatus {
        let threshold_ms = tdr_threshold_ms(tdr_delay_s);
        let mut max_recent_ms = 0u64;
        for slot in &self.recent_ms {
            let v = u64::from(slot.load(Ordering::Relaxed));
            if v > max_recent_ms {
                max_recent_ms = v;
            }
        }
        let last_us = self.last_present_us.load(Ordering::Relaxed);
        let cur_ms = if last_us != 0 && now_us >= last_us {
            (now_us - last_us) / 1000
        } else {
            0
        };
        let slow_us = self.slow_submit_us.load(Ordering::Relaxed);
        let slow_ms = if slow_us != 0 && now_us.saturating_sub(slow_us) <= SLOW_SUBMIT_WINDOW_US {
            u64::from(self.slow_submit_ms.load(Ordering::Relaxed))
        } else {
            0
        };
        let peak_ms = max_recent_ms.max(cur_ms).max(slow_ms);
        TdrFrameStatus {
            preceded: peak_ms >= threshold_ms,
            peak_ms,
            threshold_ms,
            in_current_frame: cur_ms >= threshold_ms && cur_ms >= max_recent_ms && cur_ms >= slow_ms,
        }
    }
}

static FRAME_WATCH: FrameWatch = FrameWatch::new();

/// Computes the TDR frame-time threshold in milliseconds from registry `TdrDelay`
/// (Windows default: 2 seconds = 2000 ms).
#[inline]
pub(crate) const fn tdr_threshold_ms(tdr_delay_s: Option<u32>) -> u64 {
    let secs = match tdr_delay_s {
        Some(0) => 2,
        Some(s) => s,
        None => 2,
    };
    (secs as u64) * 1000
}

/// Called once per presented frame (`queue::present`).
#[inline]
pub(crate) fn note_present() {
    if !enabled() {
        return;
    }
    FRAME_WATCH.note_present_at(crate::host::now_us());
}

/// Called on slow GPU submissions (>250 ms) in `host::Host::submit`.
pub(crate) fn note_slow_submission_ms(ms: u64) {
    if !enabled() {
        return;
    }
    FRAME_WATCH.note_slow_submission_at(ms, crate::host::now_us());
}

/// Evaluates whether a TDR-length frame preceded this device removal.
pub(crate) fn current_tdr_frame_status(tdr_delay_s: Option<u32>) -> TdrFrameStatus {
    FRAME_WATCH.status_at(tdr_delay_s, crate::host::now_us())
}

// ---------------------------------------------------------------------------
// Per-queue fence progress: the last value seen finished before the removal
// ---------------------------------------------------------------------------

/// Host queues whose fence progress is kept (`crate::queues::GRAPHICS`,
/// `crate::queues::COMPUTE`).
pub(crate) const QUEUES: usize = 2;
static QUEUE_DONE: [AtomicU64; QUEUES] = [const { AtomicU64::new(0) }; QUEUES];
static QUEUE_DONE_AT_US: [AtomicU64; QUEUES] = [const { AtomicU64::new(0) }; QUEUES];

/// A host queue's fence was read as `value` (`GetCompletedValue`). Keeps the
/// highest value seen and when it was first seen. After a removal the fence
/// reads `u64::MAX`, which is ignored, so what stays is where the card had got
/// to before it stopped: a host queue runs its submissions in order, so the
/// first submission of that queue with a higher value is the one the card
/// stood in (or had not begun). Called by the thread that lands submissions,
/// on values it read anyway: one relaxed load, and two stores when the value
/// moved.
#[inline]
pub(crate) fn note_queue_done(queue: usize, value: u64) {
    if !enabled() || value == u64::MAX || queue >= QUEUES {
        return;
    }
    if value > QUEUE_DONE[queue].load(Ordering::Relaxed) {
        QUEUE_DONE[queue].store(value, Ordering::Relaxed);
        QUEUE_DONE_AT_US[queue].store(crate::host::now_us().max(1), Ordering::Relaxed);
    }
}

/// Where one host queue's fence had got to before the removal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct QueueProgress {
    /// The highest fence value seen finished.
    pub(crate) done: u64,
    /// Milliseconds between the first sight of `done` and now (the removal's
    /// report): about the TDR delay or more for a card that hung, short for a
    /// fault the card met at once.
    pub(crate) age_ms: u64,
}

/// [`QueueProgress`] per host queue, `None` for a queue whose fence was never
/// seen to move.
pub(crate) fn queue_progress() -> [Option<QueueProgress>; QUEUES] {
    queue_progress_at(crate::host::now_us())
}

fn queue_progress_at(now_us: u64) -> [Option<QueueProgress>; QUEUES] {
    std::array::from_fn(|q| {
        let at = QUEUE_DONE_AT_US[q].load(Ordering::Relaxed);
        (at != 0).then(|| QueueProgress {
            done: QUEUE_DONE[q].load(Ordering::Relaxed),
            age_ms: now_us.saturating_sub(at) / 1000,
        })
    })
}

/// The first submission of a host queue the card had not finished at the
/// removal (its fence value above the queue's [`QueueProgress::done`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StuckFlight {
    pub(crate) submission: u64,
    pub(crate) fence: u64,
    pub(crate) lists: usize,
    /// The pipelines of its first lists that bound any, in the order they run
    /// (as `say_flights` names them), at most [`STUCK_PIPELINES`].
    pub(crate) pipelines: Vec<String>,
}

/// Pipelines named for a [`StuckFlight`].
pub(crate) const STUCK_PIPELINES: usize = 12;

/// One ERROR line per host queue at the removal: where its fence had got to,
/// how long before the report, and the first submission it had not finished.
/// `in_flight`: submissions of that queue in flight, `None` where they could
/// not be read (the line was held by another thread).
pub(crate) fn format_queue_line(
    queue_name: &str,
    progress: Option<QueueProgress>,
    in_flight: Option<usize>,
    first: Option<&StuckFlight>,
    tdr_threshold_ms: u64,
) -> String {
    let mut s = format!("devloss queue {queue_name}: ");
    match progress {
        Some(p) => {
            // With no flight of the queue in the line, an old fence says
            // the queue was idle, not that a sent-ahead submission hung.
            let kind = if in_flight == Some(0) {
                "no flight of it in the line: not a hang of a sent-ahead submission"
            } else if p.age_ms >= tdr_threshold_ms {
                "no progress for a TDR delay or more: the card hung"
            } else {
                "progress shortly before: a fault or an invalid command more likely than a long hang"
            };
            let _ = write!(
                s,
                "last finished fence {}, first seen {} ms before this report ({kind})",
                p.done, p.age_ms
            );
        }
        None => s.push_str("no finished fence seen"),
    }
    match in_flight {
        Some(n) => {
            let _ = write!(s, "; {n} submissions of it in flight");
        }
        None => s.push_str("; submissions in flight not read (the line was held)"),
    }
    match first {
        Some(f) => {
            let _ = write!(
                s,
                "; first unfinished: submission {} fence {} ({} lists), pipelines in run order: {}",
                f.submission,
                f.fence,
                f.lists,
                if f.pipelines.is_empty() { "none named".to_owned() } else { f.pipelines.join(", ") }
            );
        }
        None if in_flight.is_some_and(|n| n > 0) => s.push_str("; none above the last finished fence"),
        None => {}
    }
    truncate_chars(&s, 2000)
}

/// Compact per-queue fence-age token for the <=400-char summary, only when a
/// queue's progress is known: `fence=g2104,c37` (milliseconds since each
/// queue's fence last moved; `-` unknown).
fn format_fence_token(progress: &[Option<QueueProgress>; QUEUES]) -> Option<String> {
    if progress.iter().all(Option::is_none) {
        return None;
    }
    let part = |p: &Option<QueueProgress>| p.map_or_else(|| "-".to_owned(), |p| p.age_ms.to_string());
    Some(format!("fence=g{},c{}", part(&progress[0]), part(&progress[1])))
}

/// Summary of whether a TDR-length frame preceded the device removal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TdrFrameStatus {
    pub(crate) preceded: bool,
    pub(crate) peak_ms: u64,
    pub(crate) threshold_ms: u64,
    pub(crate) in_current_frame: bool,
}

// ---------------------------------------------------------------------------
// DRED first-unfinished command extraction
// ---------------------------------------------------------------------------

/// Summary of the first unfinished DRED breadcrumb command (when DRED is on).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DredUnfinished {
    /// Found an unfinished command in a DRED breadcrumb list.
    Command {
        op: String,
        done: u32,
        total: u32,
        hashes: Vec<String>,
        label: Option<String>,
        fault_va: Option<u64>,
    },
    /// DRED was on, but returned no unfinished command list.
    Empty { fault_va: Option<u64> },
    /// DRED was on, but this D3D12 runtime exposed no DRED1 output interface.
    Unavailable,
}

/// Extracts distinct 16-hex-digit shader hashes from a DRED marker or pipeline
/// name string (e.g. `dispatch [compute f607780aa8e502d0]`,
/// `indexed [vertex e2e894028f67286d, pixel 29c858db8053e16c]`).
/// Ignores `0x...` addresses.
pub(crate) fn extract_shader_hashes(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Skip `0x...` / `0X...` hexadecimal literals (addresses/counts).
        if bytes[i] == b'0' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'x' | b'X') {
            i += 2;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            continue;
        }
        if bytes[i].is_ascii_hexdigit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            let len = i - start;
            let prev_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            let next_ok = i == bytes.len() || !bytes[i].is_ascii_alphanumeric();
            if len == 16 && prev_ok && next_ok {
                let tok = text[start..i].to_ascii_lowercase();
                if !out.contains(&tok) {
                    out.push(tok);
                    if out.len() >= 4 {
                        break;
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Short D3D12 breadcrumb op name without the `"op N "` prefix.
pub(crate) fn short_op_name(op_code: i32) -> String {
    match op_code {
        0 => "SetMarker".to_owned(),
        1 => "BeginEvent".to_owned(),
        2 => "EndEvent".to_owned(),
        3 => "Draw".to_owned(),
        4 => "DrawIndexed".to_owned(),
        5 => "ExecuteIndirect".to_owned(),
        6 => "Dispatch".to_owned(),
        7 => "CopyBuf".to_owned(),
        8 => "CopyTex".to_owned(),
        9 => "CopyRes".to_owned(),
        10 => "CopyTiles".to_owned(),
        11 => "Resolve".to_owned(),
        12 => "ClearRTV".to_owned(),
        13 => "ClearUAV".to_owned(),
        14 => "ClearDSV".to_owned(),
        15 => "ResBarrier".to_owned(),
        17 => "Present".to_owned(),
        18 => "ResolveQuery".to_owned(),
        19 => "BeginSub".to_owned(),
        20 => "EndSub".to_owned(),
        25 => "ResolveSub".to_owned(),
        26 => "WriteBufImm".to_owned(),
        31 => "BuildRTAS".to_owned(),
        32 => "EmitRTASInfo".to_owned(),
        33 => "CopyRTAS".to_owned(),
        34 => "DispatchRays".to_owned(),
        42 => "DispatchMesh".to_owned(),
        45 => "Barrier".to_owned(),
        46 => "BeginList".to_owned(),
        other => format!("op{other}"),
    }
}

// ---------------------------------------------------------------------------
// Summary & report formatting (pure, 100% unit-testable)
// ---------------------------------------------------------------------------

/// All inputs required to format the concise device-removal summary line and
/// copyable player report line.
#[derive(Clone, Debug)]
pub(crate) struct SummaryInput {
    pub(crate) reason_hr: Option<u32>,
    pub(crate) dred_on: bool,
    pub(crate) dred_unfinished: Option<DredUnfinished>,
    pub(crate) direct_ring: Vec<ResolvedBind>,
    pub(crate) compute_ring: Vec<ResolvedBind>,
    pub(crate) vendor_id: Option<u32>,
    pub(crate) adapter_name: String,
    pub(crate) driver_version: String,
    pub(crate) vram_used_mb: Option<u64>,
    pub(crate) vram_budget_mb: Option<u64>,
    pub(crate) tdr_frame: TdrFrameStatus,
    pub(crate) replacements_loaded: usize,
    pub(crate) preresolve: bool,
    pub(crate) tex_obj_ahead: TexObjAheadMode,
    pub(crate) hw_rt: bool,
    pub(crate) wave_size: u32,
    /// `XIAOHU_RECORDER_FAST` on (said in `sw=` only when on: `recfast:1`).
    pub(crate) recorder_fast: bool,
    /// `XIAOHU_RT_TLAS_FENCE_RETIRE` on (said in `sw=` only when off: `tlasret:0`).
    pub(crate) tlas_retire: bool,
    /// Per host queue: where its fence had got to ([`queue_progress`]).
    pub(crate) queue_progress: [Option<QueueProgress>; QUEUES],
}

/// Formats a DXGI/D3D12 device-removal HRESULT with a short symbolic tag.
pub(crate) fn format_reason(hr: Option<u32>) -> String {
    match hr {
        Some(0x887A_0005) => "0x887A0005(REMOVED)".to_owned(),
        Some(0x887A_0006) => "0x887A0006(HUNG)".to_owned(),
        Some(0x887A_0007) => "0x887A0007(RESET)".to_owned(),
        Some(0x887A_0020) => "0x887A0020(DRIVER_INTERNAL)".to_owned(),
        Some(0x887A_0001) => "0x887A0001(INVALID_CALL)".to_owned(),
        Some(0x8007_000E) => "0x8007000E(OOM)".to_owned(),
        Some(code) => format!("{code:#010X}"),
        None => "unknown".to_owned(),
    }
}

fn vendor_short(vendor_id: Option<u32>) -> &'static str {
    match vendor_id {
        Some(0x10DE) => "NV",
        Some(0x1002) => "AMD",
        Some(0x8086) => "Intel",
        Some(0x1414) => "MSFT",
        _ => "",
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    if max <= 1 {
        return s.chars().take(max).collect();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('~');
    out
}

fn format_gpu(vendor_id: Option<u32>, adapter_name: &str) -> String {
    let trimmed = adapter_name.trim();
    let name = if trimmed.is_empty() { "unknown" } else { trimmed };
    let vname = vendor_short(vendor_id);
    let already_has_vendor = !vname.is_empty()
        && (name.to_ascii_lowercase().contains(&vname.to_ascii_lowercase())
            || (vname == "NV" && name.to_ascii_lowercase().contains("nvidia")));
    let base = if !vname.is_empty() && !already_has_vendor {
        format!("{vname} {name}")
    } else {
        name.to_owned()
    };
    let vid_suffix = vendor_id.map_or_else(String::new, |v| format!("[{v:04x}]"));
    let max_name = 30usize.saturating_sub(vid_suffix.len());
    format!("{}{}", truncate_chars(&base, max_name), vid_suffix)
}

fn format_tdr(status: TdrFrameStatus) -> String {
    if status.preceded {
        if status.in_current_frame {
            format!("YES(cur{}ms)", status.peak_ms)
        } else {
            format!("YES({}ms)", status.peak_ms)
        }
    } else if status.peak_ms > 0 {
        format!("no(max{}ms)", status.peak_ms)
    } else {
        "no".to_owned()
    }
}

fn format_vram(used_mb: Option<u64>, budget_mb: Option<u64>) -> String {
    match (used_mb, budget_mb) {
        (Some(u), Some(b)) => format!("{u}/{b}M"),
        (Some(u), None) => format!("{u}/?M"),
        (None, Some(b)) => format!("?/{b}M"),
        (None, None) => "n/a".to_owned(),
    }
}

fn format_switches(input: &SummaryInput) -> String {
    let wave = if input.wave_size > 0 {
        input.wave_size.to_string()
    } else {
        "?".to_owned()
    };
    let mut s = format!(
        "rep:{},preres:{},texahead:{},rt:{},wave:{}",
        input.replacements_loaded,
        u8::from(input.preresolve),
        input.tex_obj_ahead.as_str(),
        if input.hw_rt { "on" } else { "off" },
        wave,
    );
    // Only where they differ from the shipped defaults, to keep the ring's room.
    if input.recorder_fast {
        s.push_str(",recfast:1");
    }
    if !input.tlas_retire {
        s.push_str(",tlasret:0");
    }
    s
}

/// Formats one bind entry in compact 8-hex-char form for the <=400-char summary:
/// e.g. `f607780a*:iC` or `e2e89402:I` (or `e2e89402+29c858db:I` when `with_secondary`).
fn format_bind_compact(b: &ResolvedBind, with_secondary: bool) -> String {
    let p8 = (b.entry.primary_hash >> 32) as u32;
    let star = if b.entry.replaced { "*" } else { "" };
    if with_secondary && b.entry.secondary_hash != 0 {
        let s8 = (b.entry.secondary_hash >> 32) as u32;
        format!("{p8:08x}+{s8:08x}{star}:{}", b.kind.short_code())
    } else {
        format!("{p8:08x}{star}:{}", b.kind.short_code())
    }
}

/// Formats one bind entry in full 16-hex-char form for the detailed ring dump.
pub(crate) fn format_bind_full(b: &ResolvedBind) -> String {
    let star = if b.entry.replaced { "*" } else { "" };
    if b.entry.secondary_hash != 0 {
        format!(
            "{} {}={:016x}+ps={:016x}{star}",
            b.kind.label(),
            b.entry.primary_stage.label(),
            b.entry.primary_hash,
            b.entry.secondary_hash,
        )
    } else {
        format!(
            "{} {}={:016x}{star}",
            b.kind.label(),
            b.entry.primary_stage.label(),
            b.entry.primary_hash,
        )
    }
}

/// Builds a budget-bounded compact ring string from `direct` and `compute` rings
/// (up to 16 entries total, newest first), guaranteed to fit within `max_chars`.
fn format_ring_for_budget(
    direct: &[ResolvedBind],
    compute: &[ResolvedBind],
    max_chars: usize,
) -> String {
    if direct.is_empty() && compute.is_empty() {
        return "ring=empty".to_owned();
    }
    // Build interleaved/grouped list up to 16 entries: if both list types have
    // binds, tag each group (`D[...]` and `C[...]`) splitting budget evenly so
    // neither queue's recent shaders are starved.
    let mut parts: Vec<(ListType, &[ResolvedBind])> = Vec::with_capacity(2);
    if !direct.is_empty() {
        parts.push((ListType::Direct, &direct[..direct.len().min(RING_LEN)]));
    }
    if !compute.is_empty() {
        parts.push((ListType::Compute, &compute[..compute.len().min(RING_LEN)]));
    }
    let total_entries: usize = parts.iter().map(|(_, s)| s.len()).sum();
    // Show secondary PS hash inline when few entries exist and room allows.
    let show_secondary = total_entries <= 4 && max_chars >= 120;

    let mut out = String::from("ring=");
    let n_groups = parts.len();
    for (g_idx, (lt, binds)) in parts.iter().enumerate() {
        if g_idx > 0 {
            if out.chars().count() + 1 >= max_chars {
                break;
            }
            out.push('+');
        }
        let remaining_groups = n_groups - g_idx;
        let rem_budget = max_chars.saturating_sub(out.chars().count());
        let group_budget = if remaining_groups > 1 {
            (rem_budget / remaining_groups).max(20)
        } else {
            rem_budget
        };
        let group_start = out.chars().count();
        if group_budget < 5 {
            break;
        }
        out.push(lt.tag());
        out.push('[');
        let mut shown = 0usize;
        for (i, b) in binds.iter().enumerate() {
            let token = format_bind_compact(b, show_secondary);
            let sep = usize::from(i > 0);
            let left_after = binds.len() - (i + 1);
            // Reserve space for closing `]` and optional `,+N` if more remain.
            let reserve = if left_after > 0 { 5 } else { 1 };
            let used_in_group = out.chars().count() - group_start;
            if used_in_group + sep + token.len() + reserve > group_budget {
                break;
            }
            if i > 0 {
                out.push(',');
            }
            out.push_str(&token);
            shown += 1;
        }
        if shown < binds.len() {
            let omitted = binds.len() - shown;
            let suffix = if shown > 0 {
                format!(",+{omitted}")
            } else {
                format!("+{omitted}")
            };
            if out.chars().count() - group_start + suffix.len() + 1 <= group_budget {
                out.push_str(&suffix);
            }
        }
        out.push(']');
    }
    truncate_chars(&out, max_chars)
}

fn format_work_section(input: &SummaryInput, max_chars: usize) -> String {
    if input.dred_on {
        match &input.dred_unfinished {
            Some(DredUnfinished::Command {
                op,
                done,
                total,
                hashes,
                label,
                fault_va,
            }) => {
                let mut s = format!("dred={op}({done}/{total})");
                if !hashes.is_empty() {
                    s.push('[');
                    s.push_str(&hashes.join("+"));
                    s.push(']');
                } else if let Some(lbl) = label {
                    let clean = lbl.trim();
                    if !clean.is_empty() {
                        s.push('[');
                        s.push_str(&truncate_chars(clean, 24));
                        s.push(']');
                    }
                }
                if let Some(va) = fault_va {
                    let _ = write!(s, " va={va:#x}");
                }
                return truncate_chars(&s, max_chars);
            }
            Some(DredUnfinished::Empty { fault_va }) => {
                let mut prefix = String::from("dred=empty");
                if let Some(va) = fault_va {
                    let _ = write!(prefix, " va={va:#x}");
                }
                let rem = max_chars.saturating_sub(prefix.chars().count() + 1);
                if rem >= 16 && (!input.direct_ring.is_empty() || !input.compute_ring.is_empty()) {
                    let ring = format_ring_for_budget(&input.direct_ring, &input.compute_ring, rem);
                    return truncate_chars(&format!("{prefix} {ring}"), max_chars);
                }
                return truncate_chars(&prefix, max_chars);
            }
            Some(DredUnfinished::Unavailable) | None => {
                let prefix = "dred=unavail";
                let rem = max_chars.saturating_sub(prefix.len() + 1);
                if rem >= 16 && (!input.direct_ring.is_empty() || !input.compute_ring.is_empty()) {
                    let ring = format_ring_for_budget(&input.direct_ring, &input.compute_ring, rem);
                    return truncate_chars(&format!("{prefix} {ring}"), max_chars);
                }
                return truncate_chars(prefix, max_chars);
            }
        }
    }
    format_ring_for_budget(&input.direct_ring, &input.compute_ring, max_chars)
}

fn format_summary_body(input: &SummaryInput, max_body_chars: usize) -> String {
    let reason = format!("reason={}", format_reason(input.reason_hr));
    let gpu = format!("gpu={}", format_gpu(input.vendor_id, &input.adapter_name));
    let drv = format!("drv={}", truncate_chars(input.driver_version.trim(), 22));
    let vram = format!("vram={}", format_vram(input.vram_used_mb, input.vram_budget_mb));
    let tdr = format!("tdr={}", format_tdr(input.tdr_frame));
    // The fence ages ride on the tdr token so the line keeps its fields.
    let tdr = match format_fence_token(&input.queue_progress) {
        Some(fence) => format!("{tdr} {fence}"),
        None => tdr,
    };
    let sw = format!("sw={}", format_switches(input));

    let fixed_len = reason.chars().count()
        + 1
        + gpu.chars().count()
        + 1
        + drv.chars().count()
        + 1
        + vram.chars().count()
        + 1
        + tdr.chars().count()
        + 1
        + sw.chars().count();
    let work_budget = max_body_chars.saturating_sub(fixed_len + 1);
    let work = format_work_section(input, work_budget.max(16));

    let line = format!("{reason} {work} {gpu} {drv} {vram} {tdr} {sw}");
    truncate_chars(&line, max_body_chars)
}

/// Formats the short ERROR summary line logged FIRST on device removal.
/// Always guaranteed to be at most [`MAX_SUMMARY_CHARS`] (400) characters.
pub(crate) fn format_summary_line(input: &SummaryInput) -> String {
    const PREFIX: &str = "devloss: ";
    let body = format_summary_body(input, MAX_SUMMARY_CHARS - PREFIX.len());
    format!("{PREFIX}{body}")
}

/// Formats the single player-copyable report line (`device removal summary for a report: ...`).
/// Guaranteed to be at most [`MAX_SUMMARY_CHARS`] (400) characters.
pub(crate) fn format_report_line(input: &SummaryInput) -> String {
    const PREFIX: &str = "device removal summary for a report: ";
    let body = format_summary_body(input, MAX_SUMMARY_CHARS - PREFIX.len());
    format!("{PREFIX}{body}")
}

/// Formats full 16-hex-char lock-free ring dump lines (one per non-empty command
/// list type, newest first) for detailed post-mortem analysis.
pub(crate) fn format_ring_dump_lines(
    direct: &[ResolvedBind],
    compute: &[ResolvedBind],
) -> Vec<String> {
    let mut lines = Vec::new();
    for (lt, binds) in [(ListType::Direct, direct), (ListType::Compute, compute)] {
        if binds.is_empty() {
            continue;
        }
        let mut s = format!(
            "devloss ring ({}, last {} binds, newest first):",
            lt.name(),
            binds.len()
        );
        for (i, b) in binds.iter().enumerate() {
            let _ = write!(s, " [{i}] {}", format_bind_full(b));
        }
        lines.push(s);
    }
    lines
}

/// Emits the concise ERROR summary line FIRST, the copyable report line (ERROR
/// + stderr), and the full last-16 bind ring dump per command list type.
pub(crate) fn emit_report(input: &SummaryInput) {
    let summary = format_summary_line(input);
    let report = format_report_line(input);
    let ring_lines = format_ring_dump_lines(&input.direct_ring, &input.compute_ring);

    tracing::error!("{summary}");
    tracing::error!("{report}");
    eprintln!("{report}");
    for line in ring_lines {
        tracing::error!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(p: u64, s: u64, stage: StageKind, replaced: bool) -> PipelineEntry {
        PipelineEntry {
            primary_hash: p,
            secondary_hash: s,
            primary_stage: stage,
            replaced,
        }
    }

    #[test]
    fn ring_records_up_to_16_and_wraps_newest_first() {
        let ring = BindRing::new();
        assert!(ring.snapshot_newest_first().is_empty());

        // Fewer than 16 binds.
        ring.record(10, DrawKind::Draw);
        ring.record(20, DrawKind::Indexed);
        ring.record(30, DrawKind::Dispatch);
        let snap = ring.snapshot_newest_first();
        assert_eq!(snap.len(), 3);
        assert_eq!((snap[0].pipeline_id, snap[0].kind), (30, DrawKind::Dispatch));
        assert_eq!((snap[1].pipeline_id, snap[1].kind), (20, DrawKind::Indexed));
        assert_eq!((snap[2].pipeline_id, snap[2].kind), (10, DrawKind::Draw));

        // Wrap around past 16 (total 50 binds): must retain exact last 16.
        for id in 4..=50u32 {
            let kind = match id % 4 {
                0 => DrawKind::IndirectDispatch,
                1 => DrawKind::Mesh,
                2 => DrawKind::IndirectMesh,
                _ => DrawKind::Draw,
            };
            ring.record(id * 10, kind);
        }
        let snap = ring.snapshot_newest_first();
        assert_eq!(snap.len(), RING_LEN);
        for (i, item) in snap.iter().enumerate() {
            let expected_id = (50 - i as u32) * 10;
            assert_eq!(item.pipeline_id, expected_id, "slot {i}");
        }
    }

    #[test]
    fn ring_survives_24bit_sequence_wraparound() {
        let ring = BindRing::new();
        // Start just before 2^24 wrap boundary.
        ring.set_head_for_test((1u64 << 24) - 5);
        for id in 1..=20u32 {
            ring.record(id, DrawKind::Dispatch);
        }
        let snap = ring.snapshot_newest_first();
        assert_eq!(snap.len(), RING_LEN);
        let ids: Vec<u32> = snap.iter().map(|b| b.pipeline_id).collect();
        let expected: Vec<u32> = (5..=20).rev().collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn ring_ignores_zero_pipeline_id_and_separates_list_types() {
        let direct = BindRing::new();
        let compute = BindRing::new();
        direct.record(0, DrawKind::Draw);
        assert!(direct.snapshot_newest_first().is_empty());

        direct.record(101, DrawKind::Mesh);
        compute.record(202, DrawKind::IndirectDispatch);
        assert_eq!(direct.snapshot_newest_first().len(), 1);
        assert_eq!(direct.snapshot_newest_first()[0].pipeline_id, 101);
        assert_eq!(compute.snapshot_newest_first().len(), 1);
        assert_eq!(compute.snapshot_newest_first()[0].pipeline_id, 202);
        assert_eq!(ListType::from_d3d12_kind(0), ListType::Direct);
        assert_eq!(ListType::from_d3d12_kind(2), ListType::Compute);
    }

    #[test]
    fn ring_concurrent_writers_never_tear_entries() {
        use std::sync::Arc;
        let ring = Arc::new(BindRing::new());
        let mut threads = Vec::new();
        for t in 0..4u32 {
            let r = Arc::clone(&ring);
            threads.push(std::thread::spawn(move || {
                let kind = match t {
                    0 => DrawKind::Draw,
                    1 => DrawKind::Indexed,
                    2 => DrawKind::Mesh,
                    _ => DrawKind::Dispatch,
                };
                for n in 1..=2000u32 {
                    // Encode thread id in high bits so we can verify (id, kind) match!
                    let id = ((t + 1) << 16) | n;
                    r.record(id, kind);
                }
            }));
        }
        for th in threads {
            th.join().expect("thread finished");
        }
        let snap = ring.snapshot_newest_first();
        assert!(!snap.is_empty() && snap.len() <= RING_LEN);
        for item in snap {
            let t = (item.pipeline_id >> 16) - 1;
            let expected_kind = match t {
                0 => DrawKind::Draw,
                1 => DrawKind::Indexed,
                2 => DrawKind::Mesh,
                3 => DrawKind::Dispatch,
                other => panic!("corrupt thread id {other}"),
            };
            assert_eq!(item.kind, expected_kind, "torn (pipeline_id, kind) pair");
        }
    }

    #[test]
    fn frame_watch_detects_tdr_length_frames_and_custom_delay() {
        let watch = FrameWatch::new();
        // Normal 16 ms frames.
        watch.note_present_at(1_000_000);
        watch.note_present_at(1_016_000);
        watch.note_present_at(1_032_000);
        let st = watch.status_at(None, 1_048_000);
        assert!(!st.preceded);
        assert_eq!(st.peak_ms, 16);
        assert_eq!(st.threshold_ms, 2000);

        // Preceding 2350 ms frame triggers TDR flag at default 2 s, but not at TdrDelay=10 s.
        watch.note_present_at(3_382_000);
        let st2 = watch.status_at(None, 3_400_000);
        assert!(st2.preceded);
        assert_eq!(st2.peak_ms, 2350);
        assert!(!st2.in_current_frame);

        let st10 = watch.status_at(Some(10), 3_400_000);
        assert!(!st10.preceded);
        assert_eq!(st10.threshold_ms, 10_000);

        // Current unpresented frame stalling past 2 s.
        let watch2 = FrameWatch::new();
        watch2.note_present_at(5_000_000);
        let hung = watch2.status_at(None, 7_500_000);
        assert!(hung.preceded);
        assert!(hung.in_current_frame);
        assert_eq!(hung.peak_ms, 2500);

        // Slow GPU submission recorded directly.
        let watch3 = FrameWatch::new();
        watch3.note_slow_submission_at(2120, 10_000_000);
        let slow = watch3.status_at(None, 10_500_000);
        assert!(slow.preceded);
        assert_eq!(slow.peak_ms, 2120);
    }

    #[test]
    fn extract_shader_hashes_parses_markers_and_skips_hex_addresses() {
        assert_eq!(
            extract_shader_hashes("dispatch [compute f607780aa8e502d0]"),
            vec!["f607780aa8e502d0"]
        );
        assert_eq!(
            extract_shader_hashes(
                "indirect kind 2 max 1 at 0x00007ff612345678 [vertex e2e894028f67286d, pixel 29c858db8053e16c]"
            ),
            vec!["e2e894028f67286d", "29c858db8053e16c"]
        );
        assert!(extract_shader_hashes("ray tracing: build").is_empty());
    }

    fn base_input() -> SummaryInput {
        SummaryInput {
            reason_hr: Some(0x887A_0006),
            dred_on: false,
            dred_unfinished: None,
            direct_ring: (0..16u64)
                .map(|i| ResolvedBind {
                    entry: sample_entry(
                        0xf607_780a_a8e5_02d0u64.wrapping_add(i << 36),
                        if i % 3 == 0 { 0x29c8_58db_8053_e16c } else { 0 },
                        if i % 2 == 0 { StageKind::Cs } else { StageKind::Vs },
                        i == 0,
                    ),
                    kind: if i % 2 == 0 {
                        DrawKind::IndirectDispatch
                    } else {
                        DrawKind::Indexed
                    },
                })
                .collect(),
            compute_ring: Vec::new(),
            vendor_id: Some(0x1002),
            adapter_name: "AMD Radeon RX 9060 XT".to_owned(),
            driver_version: "32.0.21025.1024".to_owned(),
            vram_used_mb: Some(6120),
            vram_budget_mb: Some(15200),
            tdr_frame: TdrFrameStatus {
                preceded: false,
                peak_ms: 42,
                threshold_ms: 2000,
                in_current_frame: false,
            },
            replacements_loaded: 87,
            preresolve: false,
            tex_obj_ahead: TexObjAheadMode::Off,
            hw_rt: true,
            wave_size: 64,
            recorder_fast: false,
            tlas_retire: true,
            queue_progress: [None, None],
        }
    }

    #[test]
    fn queue_progress_keeps_highest_value_and_ignores_removed_sentinel() {
        // Values below the stored one and the removal sentinel change nothing.
        note_queue_done(0, 5);
        note_queue_done(0, 3);
        note_queue_done(0, u64::MAX);
        note_queue_done(7, 9);
        let p = queue_progress_at(crate::host::now_us() + 2_500_000);
        let g = p[0].expect("graphics progress noted");
        assert!(g.done >= 5, "{g:?}");
        assert!(g.age_ms >= 2_500, "{g:?}");
        assert!(QUEUE_DONE[0].load(Ordering::Relaxed) != u64::MAX);
    }

    #[test]
    fn queue_line_names_hang_and_first_unfinished_submission() {
        let stuck = StuckFlight {
            submission: 109_263,
            fence: 122_297,
            lists: 32,
            pipelines: vec!["[compute 5bb23d336331db1d]".to_owned(), "[mesh 05393503e72397a3]".to_owned()],
        };
        let hung = format_queue_line(
            "graphics",
            Some(QueueProgress { done: 122_296, age_ms: 9_250 }),
            Some(17),
            Some(&stuck),
            2000,
        );
        for needle in [
            "devloss queue graphics: last finished fence 122296",
            "9250 ms",
            "the card hung",
            "17 submissions of it in flight",
            "first unfinished: submission 109263 fence 122297 (32 lists)",
            "[compute 5bb23d336331db1d], [mesh 05393503e72397a3]",
        ] {
            assert!(hung.contains(needle), "missing {needle:?} in {hung}");
        }
        let quick = format_queue_line("compute", Some(QueueProgress { done: 40, age_ms: 12 }), Some(1), None, 2000);
        assert!(quick.contains("a fault or an invalid command"), "{quick}");
        assert!(quick.contains("1 submissions of it in flight"), "{quick}");
        assert!(quick.contains("none above the last finished fence"), "{quick}");
        // Nothing in flight: never "hung", however old the fence.
        let idle = format_queue_line("compute", Some(QueueProgress { done: 40, age_ms: 60_000 }), Some(0), None, 2000);
        assert!(idle.contains("no flight of it in the line") && !idle.contains("card hung"), "{idle}");
        assert!(idle.contains("0 submissions of it in flight"), "{idle}");
        assert!(!idle.contains("first unfinished"), "{idle}");
        // Flights not read: said so, not counted as none.
        let unread = format_queue_line("graphics", Some(QueueProgress { done: 7, age_ms: 9_000 }), None, None, 2000);
        assert!(unread.contains("not read (the line was held)") && !unread.contains("0 submissions"), "{unread}");
        let quick = format_queue_line("compute", Some(QueueProgress { done: 40, age_ms: 12 }), Some(0), None, 2000);
        assert!(quick.contains("0 submissions of it in flight"), "{quick}");
        assert!(!quick.contains("first unfinished"), "{quick}");
        let none = format_queue_line("compute", None, Some(2), None, 2000);
        assert!(none.contains("no finished fence seen"), "{none}");
        assert!(none.contains("none above the last finished fence"), "{none}");
    }

    #[test]
    fn summary_adds_fence_ages_and_non_default_switches_within_400_chars() {
        let mut input = base_input();
        input.queue_progress = [Some(QueueProgress { done: 122_296, age_ms: 9_250 }), None];
        input.recorder_fast = true;
        input.tlas_retire = false;
        let line = format_summary_line(&input);
        assert!(line.chars().count() <= MAX_SUMMARY_CHARS, "{} chars: {line}", line.chars().count());
        assert!(line.contains("fence=g9250,c-"), "{line}");
        assert!(line.contains(",recfast:1,tlasret:0"), "{line}");
        // Defaults say neither switch.
        let line = format_summary_line(&base_input());
        assert!(!line.contains("recfast") && !line.contains("tlasret") && !line.contains("fence="), "{line}");
    }

    #[test]
    fn summary_with_dred_on_includes_unfinished_command_and_all_fields_under_400_chars() {
        let mut input = base_input();
        input.dred_on = true;
        input.dred_unfinished = Some(DredUnfinished::Command {
            op: "ExecuteIndirect".to_owned(),
            done: 17,
            total: 40,
            hashes: vec!["f607780aa8e502d0".to_owned()],
            label: None,
            fault_va: Some(0x1234_5678),
        });
        input.tdr_frame = TdrFrameStatus {
            preceded: true,
            peak_ms: 2150,
            threshold_ms: 2000,
            in_current_frame: false,
        };
        input.preresolve = true;
        input.tex_obj_ahead = TexObjAheadMode::PoolAndViewed;

        let line = format_summary_line(&input);
        assert!(
            line.chars().count() <= MAX_SUMMARY_CHARS,
            "summary exceeded 400 chars ({}): {line}",
            line.chars().count()
        );
        for needle in [
            "reason=0x887A0006(HUNG)",
            "dred=ExecuteIndirect(17/40)[f607780aa8e502d0] va=0x12345678",
            "AMD Radeon RX 9060 XT[1002]",
            "drv=32.0.21025.1024",
            "vram=6120/15200M",
            "tdr=YES(2150ms)",
            "sw=rep:87,preres:1,texahead:pool,rt:on,wave:64",
        ] {
            assert!(line.contains(needle), "missing {needle:?} in {line}");
        }

        let report = format_report_line(&input);
        assert!(report.starts_with("device removal summary for a report: "));
        assert!(
            report.chars().count() <= MAX_SUMMARY_CHARS,
            "report exceeded 400 chars ({}): {report}",
            report.chars().count()
        );
    }

    #[test]
    fn summary_with_dred_off_includes_ring_and_stays_under_400_chars() {
        let input = base_input();
        let line = format_summary_line(&input);
        assert!(
            line.chars().count() <= MAX_SUMMARY_CHARS,
            "summary exceeded 400 chars ({}): {line}",
            line.chars().count()
        );
        assert!(line.contains("reason=0x887A0006(HUNG)"), "{line}");
        assert!(line.contains("ring=D[f607780a*:iC,"), "{line}");
        assert!(!line.contains(",+"), "all 16 entries should fit in 400-char summary: {line}");
        assert!(line.contains("tdr=no(max42ms)"), "{line}");
        assert!(line.contains("sw=rep:87,preres:0,texahead:off,rt:on,wave:64"), "{line}");

        let report = format_report_line(&input);
        assert!(report.starts_with("device removal summary for a report: "));
        assert!(
            report.chars().count() <= MAX_SUMMARY_CHARS,
            "report exceeded 400 chars ({}): {report}",
            report.chars().count()
        );
    }

    #[test]
    fn summary_enforces_400_char_cap_with_both_rings_and_long_gpu_name() {
        let mut input = base_input();
        input.adapter_name = "Super Long Hypothetical Graphics Accelerator Ultra Extreme Edition 99999".to_owned();
        input.driver_version = "99.88.77777.66666-extra-long-build-tag".to_owned();
        input.compute_ring = input.direct_ring.clone();

        let line = format_summary_line(&input);
        assert!(
            line.chars().count() <= MAX_SUMMARY_CHARS,
            "summary exceeded 400 chars ({}): {line}",
            line.chars().count()
        );
        assert!(line.contains("ring=D["), "{line}");
        assert!(line.contains("+C["), "{line}");

        let report = format_report_line(&input);
        assert!(
            report.chars().count() <= MAX_SUMMARY_CHARS,
            "report exceeded 400 chars ({}): {report}",
            report.chars().count()
        );
    }

    #[test]
    fn summary_with_dred_on_but_empty_falls_back_to_ring() {
        let mut input = base_input();
        input.dred_on = true;
        input.dred_unfinished = Some(DredUnfinished::Empty { fault_va: None });
        let line = format_summary_line(&input);
        assert!(line.contains("dred=empty ring=D["), "{line}");
        assert!(line.chars().count() <= MAX_SUMMARY_CHARS, "{line}");
    }

    #[test]
    fn full_ring_dump_prints_full_16_hex_hashes_per_list_type() {
        let direct = vec![ResolvedBind {
            entry: sample_entry(0xe2e8_9402_8f67_286d, 0x29c8_58db_8053_e16c, StageKind::Vs, false),
            kind: DrawKind::Indexed,
        }];
        let compute = vec![ResolvedBind {
            entry: sample_entry(0xf607_780a_a8e5_02d0, 0, StageKind::Cs, true),
            kind: DrawKind::IndirectDispatch,
        }];
        let lines = format_ring_dump_lines(&direct, &compute);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("direct, last 1 binds, newest first"), "{}", lines[0]);
        assert!(lines[0].contains("indexed vs=e2e894028f67286d+ps=29c858db8053e16c"), "{}", lines[0]);
        assert!(lines[1].contains("compute, last 1 binds, newest first"), "{}", lines[1]);
        assert!(lines[1].contains("ind-disp cs=f607780aa8e502d0*"), "{}", lines[1]);
    }

    #[test]
    fn switch_defaults_on_and_honors_opt_out_and_alias() {
        use std::ffi::OsStr;
        fn os(s: &str) -> Option<&OsStr> {
            Some(OsStr::new(s))
        }
        assert!(resolve_enabled_from(None, None));
        assert!(resolve_enabled_from(os(""), None));
        assert!(resolve_enabled_from(os("1"), None));
        assert!(!resolve_enabled_from(os("0"), None));
        assert!(!resolve_enabled_from(os("off"), None));
        assert!(!resolve_enabled_from(None, os("0")));
        assert!(resolve_enabled_from(os("1"), os("0")));
        assert!(!resolve_enabled_from(os("0"), os("1")));
    }
}
