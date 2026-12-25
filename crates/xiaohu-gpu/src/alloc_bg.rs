//! Off-frame background allocation workers (`XIAOHU_ALLOC_OFF_FRAME`, default
//! `auto`: ON for >= 10 GB dedicated VRAM, OFF below; `XIAOHU_SHARED_BUF_POOL`,
//! default ON).
//!
//! Moves four frame-blocking D3D12 allocation paths off the title's submit,
//! recording, and heap-pass threads:
//! 1. Proactive `heaps.rs` 128 MiB `Card`/`Upload` heap refills ahead of exhaustion.
//! 2. Proactive D3D12MA 64 MiB texture-pool block pre-growth (`texheap.rs`).
//! 3. Loaded-texture `ID3D12Resource` creation queued from `mips::hand_out_loaded`
//!    so `Host::mips_send` on the submit thread finds textures already created.
//! 4. `Shadow::uploaded_copy` buffer-object `ID3D12Resource` preparation queued
//!    at registration so `heap_buffers` / `shadow::lookup` finds them ready
//!    while preserving exact first-use upload semantics.
//!
//! Workers are lazily started only when `XIAOHU_ALLOC_OFF_FRAME=1` and never
//! block the caller on enqueue: if queues fill or VRAM/RAM headroom tightens,
//! callers seamlessly fall back to the existing on-demand creation path.

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Device, ID3D12Heap,
};

/// Minimum DXGI local VRAM headroom required before any speculative
/// pre-allocation (heap spare, texture pool pregrow, or bufobj prep).
pub(crate) const VRAM_PREALLOC_RESERVE: u64 = 512 << 20;

/// Minimum available physical RAM required before speculative upload-heap
/// pre-allocation.
pub(crate) const RAM_PREALLOC_RESERVE: u64 = 4 << 30;

/// Maximum size for a pre-made default-heap spare shared by `Host::buffer_heap`
/// and `Host::uav_buffer_in_heap` (`16 MiB` VRAM ceiling, `0` unless called).
pub(crate) const DEFAULT_HEAP_SPARE_MAX: u64 = 16 << 20;

const WORKER_COUNT: usize = 2;
const MAX_TEXTURE_QUEUE: usize = 16_384;
const MAX_BUFOBJ_QUEUE: usize = 8_192;
const MAX_TEX_OBJ_QUEUE: usize = 4_096;
const MAX_DLSS_PRECREATE_QUEUE: usize = 4;

static TEX_PREPPED: AtomicU64 = AtomicU64::new(0);
static BUFOBJ_PREPPED: AtomicU64 = AtomicU64::new(0);
static HEAP_REFILLED: AtomicU64 = AtomicU64::new(0);
static TEX_POOL_PREGROWN: AtomicU64 = AtomicU64::new(0);

/// Why a title texture was queued for off-frame host-object creation
/// (`XIAOHU_TEX_OBJ_AHEAD`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TexObjOrigin {
    /// Placed member of an already laid-out alias-pool heap (`0` MiB extra VRAM).
    Pool,
    /// Texture with a waiting descriptor view (`descriptor::wait_for`, `PoolAndViewed` mode).
    Viewed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TexObjJob {
    pub(crate) addr: usize,
    pub(crate) origin: TexObjOrigin,
}

static TEX_OBJ_PRECREATED_POOL: AtomicU64 = AtomicU64::new(0);
static TEX_OBJ_PRECREATED_VIEWED: AtomicU64 = AtomicU64::new(0);
static TEX_OBJ_SKIPPED_ALREADY: AtomicU64 = AtomicU64::new(0);
static TEX_OBJ_SKIPPED_GONE: AtomicU64 = AtomicU64::new(0);
static TEX_OBJ_SKIPPED_INELIGIBLE: AtomicU64 = AtomicU64::new(0);
static TEX_OBJ_BG_US: AtomicU64 = AtomicU64::new(0);
static TEX_OBJ_WAITED_IN_FLIGHT: AtomicU64 = AtomicU64::new(0);
static TEX_OBJ_WAIT_US: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TexObjAheadStats {
    pub(crate) precreated_pool: u64,
    pub(crate) precreated_viewed: u64,
    pub(crate) skipped_already: u64,
    pub(crate) skipped_gone: u64,
    pub(crate) skipped_ineligible: u64,
    pub(crate) bg_us: u64,
    pub(crate) waited_in_flight: u64,
    pub(crate) wait_us: u64,
}

impl TexObjAheadStats {
    #[inline]
    pub(crate) const fn made_ahead(self) -> u64 {
        self.precreated_pool.saturating_add(self.precreated_viewed)
    }

    #[inline]
    pub(crate) const fn first_use_waited(self) -> u64 {
        self.waited_in_flight.saturating_add(self.skipped_already)
    }
}

#[inline]
pub(crate) fn note_tex_obj_waited_in_flight(wait_us: u64) {
    TEX_OBJ_WAITED_IN_FLIGHT.fetch_add(1, Relaxed);
    TEX_OBJ_WAIT_US.fetch_add(wait_us, Relaxed);
}

pub(crate) fn tex_obj_ahead_stats() -> TexObjAheadStats {
    TexObjAheadStats {
        precreated_pool: TEX_OBJ_PRECREATED_POOL.load(Relaxed),
        precreated_viewed: TEX_OBJ_PRECREATED_VIEWED.load(Relaxed),
        skipped_already: TEX_OBJ_SKIPPED_ALREADY.load(Relaxed),
        skipped_gone: TEX_OBJ_SKIPPED_GONE.load(Relaxed),
        skipped_ineligible: TEX_OBJ_SKIPPED_INELIGIBLE.load(Relaxed),
        bg_us: TEX_OBJ_BG_US.load(Relaxed),
        waited_in_flight: TEX_OBJ_WAITED_IN_FLIGHT.load(Relaxed),
        wait_us: TEX_OBJ_WAIT_US.load(Relaxed),
    }
}

fn format_tex_obj_ahead_status_line(
    mode: crate::perf_flags::TexObjAheadMode,
    stats: TexObjAheadStats,
) -> String {
    format!(
        "  tex_obj_ahead (XIAOHU_TEX_OBJ_AHEAD={}): made_ahead={} (pool={} viewed={}) in {:.1} ms; \
         first_use_waited={} (in_flight={} wait_ms={:.1} fg_first={}); skipped_gone={} skipped_ineligible={}",
        mode.as_str(),
        stats.made_ahead(),
        stats.precreated_pool,
        stats.precreated_viewed,
        stats.bg_us as f64 / 1000.0,
        stats.first_use_waited(),
        stats.waited_in_flight,
        stats.wait_us as f64 / 1000.0,
        stats.skipped_already,
        stats.skipped_gone,
        stats.skipped_ineligible,
    )
}

static VIEWED_ENQUEUE_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static FIRST_VIEWED_WAVE_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TexObjWaveReport {
    enqueued_pool: u64,
    enqueued_viewed: u64,
    created_pool: u64,
    created_viewed: u64,
    skipped_already: u64,
    skipped_gone: u64,
    skipped_ineligible: u64,
    wall_us: u64,
    worker_us: u64,
}

impl TexObjWaveReport {
    #[inline]
    const fn enqueued(self) -> u64 {
        self.enqueued_pool.saturating_add(self.enqueued_viewed)
    }

    #[inline]
    const fn created(self) -> u64 {
        self.created_pool.saturating_add(self.created_viewed)
    }
}

struct TexObjWave {
    started_at: Option<std::time::Instant>,
    in_flight: usize,
    enqueued_pool: u64,
    enqueued_viewed: u64,
    created_pool: u64,
    created_viewed: u64,
    skipped_already: u64,
    skipped_gone: u64,
    skipped_ineligible: u64,
    worker_us: u64,
}

impl TexObjWave {
    const fn new() -> Self {
        Self {
            started_at: None,
            in_flight: 0,
            enqueued_pool: 0,
            enqueued_viewed: 0,
            created_pool: 0,
            created_viewed: 0,
            skipped_already: 0,
            skipped_gone: 0,
            skipped_ineligible: 0,
            worker_us: 0,
        }
    }
}

fn format_tex_obj_wave_finished(
    mode: crate::perf_flags::TexObjAheadMode,
    report: TexObjWaveReport,
) -> String {
    format!(
        "tex_obj_ahead: lane finished {} queued title textures (pool={} viewed={}) in {:.1} ms wall \
         ({:.1} ms worker): created={} (pool={} viewed={}) fg_first={} gone={} ineligible={} mode={}",
        report.enqueued(),
        report.enqueued_pool,
        report.enqueued_viewed,
        report.wall_us as f64 / 1000.0,
        report.worker_us as f64 / 1000.0,
        report.created(),
        report.created_pool,
        report.created_viewed,
        report.skipped_already,
        report.skipped_gone,
        report.skipped_ineligible,
        mode.as_str(),
    )
}

fn log_tex_obj_wave_finished(report: TexObjWaveReport) {
    let mode = crate::perf_flags::tex_obj_ahead();
    if !mode.is_enabled() || report.enqueued() == 0 {
        return;
    }
    let should_log = report.enqueued_pool > 0
        || report.enqueued_viewed >= 4
        || report.wall_us >= 5_000
        || !FIRST_VIEWED_WAVE_LOGGED.swap(true, Relaxed);
    if should_log {
        tracing::info!("{}", format_tex_obj_wave_finished(mode, report));
    }
}

/// Emits one INFO summary line whenever `XIAOHU_TEX_OBJ_AHEAD` is enabled and
/// ahead-creation or first-use wait counts changed since the last report (or at
/// shutdown if not yet reported for the final counts). Silent when the switch
/// is off.
pub(crate) fn tex_obj_ahead_status_line(at_exit: bool) {
    let mode = crate::perf_flags::tex_obj_ahead();
    if !mode.is_enabled() {
        return;
    }
    let stats = tex_obj_ahead_stats();
    let key = (
        stats.made_ahead(),
        stats.waited_in_flight,
        stats.skipped_already,
        stats.skipped_gone,
        stats.skipped_ineligible,
    );
    static LAST_REPORTED: Mutex<Option<(u64, u64, u64, u64, u64)>> = Mutex::new(None);
    let mut last = LAST_REPORTED.lock().unwrap_or_else(|e| e.into_inner());
    let has_activity = key.0 > 0 || key.1 > 0 || key.2 > 0 || key.3 > 0 || key.4 > 0;
    if (!has_activity && !at_exit) || *last == Some(key) {
        return;
    }
    *last = Some(key);
    drop(last);
    tracing::info!("{}", format_tex_obj_ahead_status_line(mode, stats));
}

/// Every heap-creation site tracked for background-refill / foreground-fallback
/// telemetry under `XIAOHU_ALLOC_OFF_FRAME`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum HeapGrowKind {
    Card = 0,
    Upload = 1,
    ReadBack = 2,
    Shared = 3,
    GpuUpload = 4,
    OwnedSlab = 5,
    UavInHeap = 6,
    BufferHeap = 7,
}

const HEAP_GROW_KIND_COUNT: usize = 8;

impl HeapGrowKind {
    pub(crate) fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::Card),
            1 => Some(Self::Upload),
            2 => Some(Self::ReadBack),
            3 => Some(Self::Shared),
            4 => Some(Self::GpuUpload),
            5 => Some(Self::OwnedSlab),
            6 => Some(Self::UavInHeap),
            7 => Some(Self::BufferHeap),
            _ => None,
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Card => "card",
            Self::Upload => "upload",
            Self::ReadBack => "readback",
            Self::Shared => "shared",
            Self::GpuUpload => "gpu_upload",
            Self::OwnedSlab => "ownedslab",
            Self::UavInHeap => "uav_in_heap",
            Self::BufferHeap => "buffer_heap",
        }
    }
}

static BG_REFILLS_TOTAL: AtomicU64 = AtomicU64::new(0);
static MAKER_SPARE_HITS: AtomicU64 = AtomicU64::new(0);
static FG_HEAP_GROWS_TOTAL: AtomicU64 = AtomicU64::new(0);
static FG_HEAP_GROWS_BY_KIND: [AtomicU64; HEAP_GROW_KIND_COUNT] =
    [const { AtomicU64::new(0) }; HEAP_GROW_KIND_COUNT];
static FG_LAST_KIND: AtomicUsize = AtomicUsize::new(usize::MAX);
static FG_LAST_BYTES: AtomicU64 = AtomicU64::new(0);
static FG_MAX_BYTES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeapGrowStats {
    pub(crate) bg_refills: u64,
    pub(crate) maker_spare_hits: u64,
    pub(crate) fg_grows: u64,
    pub(crate) fg_by_kind: [u64; HEAP_GROW_KIND_COUNT],
    pub(crate) fg_last_kind: &'static str,
    pub(crate) fg_last_bytes: u64,
    pub(crate) fg_max_bytes: u64,
}

#[inline]
pub(crate) fn note_bg_refill() {
    BG_REFILLS_TOTAL.fetch_add(1, Relaxed);
}

#[inline]
pub(crate) fn note_maker_spare_hit() {
    MAKER_SPARE_HITS.fetch_add(1, Relaxed);
}

#[inline]
pub(crate) fn note_fg_heap_grow(kind: HeapGrowKind, bytes: u64) {
    FG_HEAP_GROWS_TOTAL.fetch_add(1, Relaxed);
    FG_HEAP_GROWS_BY_KIND[kind as usize].fetch_add(1, Relaxed);
    FG_LAST_KIND.store(kind as usize, Relaxed);
    FG_LAST_BYTES.store(bytes, Relaxed);
    FG_MAX_BYTES.fetch_max(bytes, Relaxed);
}

pub(crate) fn fg_heap_grows_total() -> u64 {
    FG_HEAP_GROWS_TOTAL.load(Relaxed)
}

pub(crate) fn heap_grow_stats() -> HeapGrowStats {
    let fg_last_kind = HeapGrowKind::from_index(FG_LAST_KIND.load(Relaxed))
        .map_or("none", HeapGrowKind::name);
    let mut fg_by_kind = [0u64; HEAP_GROW_KIND_COUNT];
    for (dst, src) in fg_by_kind.iter_mut().zip(FG_HEAP_GROWS_BY_KIND.iter()) {
        *dst = src.load(Relaxed);
    }
    HeapGrowStats {
        bg_refills: BG_REFILLS_TOTAL.load(Relaxed),
        maker_spare_hits: MAKER_SPARE_HITS.load(Relaxed),
        fg_grows: FG_HEAP_GROWS_TOTAL.load(Relaxed),
        fg_by_kind,
        fg_last_kind,
        fg_last_bytes: FG_LAST_BYTES.load(Relaxed),
        fg_max_bytes: FG_MAX_BYTES.load(Relaxed),
    }
}

fn format_heap_grow_status_line(
    d_bg: u64,
    d_hits: u64,
    d_fg: u64,
    stats: HeapGrowStats,
) -> String {
    format!(
        "  alloc_bg heaps (XIAOHU_ALLOC_OFF_FRAME): +{d_bg} bg refills (+{d_hits} spare hits, +{d_fg} fg grows) since last line; \
         total {} bg refills, {} spare hits, {} fg grows (last={} {} KiB, max={} KiB; \
         card={} upload={} readback={} shared={} gpu_upload={} ownedslab={} uav_in_heap={} buffer_heap={})",
        stats.bg_refills,
        stats.maker_spare_hits,
        stats.fg_grows,
        stats.fg_last_kind,
        stats.fg_last_bytes.div_ceil(1024),
        stats.fg_max_bytes.div_ceil(1024),
        stats.fg_by_kind[HeapGrowKind::Card as usize],
        stats.fg_by_kind[HeapGrowKind::Upload as usize],
        stats.fg_by_kind[HeapGrowKind::ReadBack as usize],
        stats.fg_by_kind[HeapGrowKind::Shared as usize],
        stats.fg_by_kind[HeapGrowKind::GpuUpload as usize],
        stats.fg_by_kind[HeapGrowKind::OwnedSlab as usize],
        stats.fg_by_kind[HeapGrowKind::UavInHeap as usize],
        stats.fg_by_kind[HeapGrowKind::BufferHeap as usize],
    )
}

/// Emits one status line in the 5-second status block whenever `XIAOHU_ALLOC_OFF_FRAME=1`
/// recorded background refills, buffer-maker spare hits, or foreground heap creations
/// since the last report. Silent when neither it nor `XIAOHU_UPLOAD_HEAP_AHEAD` is on.
pub(crate) fn heap_grow_status_line() {
    if !crate::perf_flags::alloc_off_frame() && !crate::perf_flags::upload_heap_ahead() {
        return;
    }
    let stats = heap_grow_stats();
    static LAST_BG: AtomicU64 = AtomicU64::new(0);
    static LAST_HITS: AtomicU64 = AtomicU64::new(0);
    static LAST_FG: AtomicU64 = AtomicU64::new(0);
    let d_bg = stats.bg_refills.saturating_sub(LAST_BG.swap(stats.bg_refills, Relaxed));
    let d_hits = stats
        .maker_spare_hits
        .saturating_sub(LAST_HITS.swap(stats.maker_spare_hits, Relaxed));
    let d_fg = stats.fg_grows.saturating_sub(LAST_FG.swap(stats.fg_grows, Relaxed));
    if d_bg > 0 || d_hits > 0 || d_fg > 0 {
        tracing::info!("{}", format_heap_grow_status_line(d_bg, d_hits, d_fg, stats));
    }
}

/// Single-slot pre-made `D3D12_HEAP_TYPE_DEFAULT` (`ALLOW_ONLY_BUFFERS`) spare
/// cache shared by `Host::buffer_heap` and `Host::uav_buffer_in_heap` when
/// `XIAOHU_ALLOC_OFF_FRAME=1`. Holds `0` bytes until first used and at most
/// [`DEFAULT_HEAP_SPARE_MAX`] (`16 MiB` VRAM, `0 MiB` RAM; `256 KiB` for `copyheaps`).
struct DefaultHeapSpare<H> {
    spare: Option<(H, u64)>,
    refill_in_flight: bool,
}

impl<H> DefaultHeapSpare<H> {
    const fn new() -> Self {
        Self {
            spare: None,
            refill_in_flight: false,
        }
    }

    /// Takes the cached spare iff its byte size fits `need` without excessive waste
    /// (`need <= spare_bytes <= 2 * need`).
    fn take_fit(&mut self, need: u64) -> Option<(H, u64)> {
        let (_, size) = self.spare.as_ref()?;
        if *size >= need && *size <= need.saturating_mul(2) {
            self.spare.take()
        } else {
            None
        }
    }

    /// Installs a newly created spare heap, returning any superseded spare so
    /// the caller drops it outside the lock.
    fn install(&mut self, heap: H, bytes: u64) -> Option<(H, u64)> {
        self.refill_in_flight = false;
        self.spare.replace((heap, bytes))
    }

    fn release(&mut self) -> Option<(H, u64)> {
        self.spare.take()
    }
}

// SAFETY: `ID3D12Heap` is free-threaded.
struct LiveDefaultSpare(Mutex<DefaultHeapSpare<ID3D12Heap>>);
unsafe impl Send for LiveDefaultSpare {}
unsafe impl Sync for LiveDefaultSpare {}

static DEFAULT_HEAP_SPARE: LiveDefaultSpare = LiveDefaultSpare(Mutex::new(DefaultHeapSpare::new()));

/// Takes a pre-made `DEFAULT` `ALLOW_ONLY_BUFFERS` spare heap fitting `need`
/// bytes when `XIAOHU_ALLOC_OFF_FRAME=1`. Always returns `None` when the switch
/// is off.
pub(crate) fn take_default_heap_spare(need: u64) -> Option<ID3D12Heap> {
    if !crate::perf_flags::alloc_off_frame() || need == 0 || need > DEFAULT_HEAP_SPARE_MAX {
        return None;
    }
    let mut slot = DEFAULT_HEAP_SPARE.0.lock().unwrap_or_else(|e| e.into_inner());
    slot.take_fit(need).map(|(h, _)| h)
}

/// Immediately drops any idle pre-made default-heap spare (under VRAM pressure).
/// Returns bytes released.
pub(crate) fn release_default_heap_spare() -> u64 {
    let released = {
        let mut slot = DEFAULT_HEAP_SPARE.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.release()
    };
    match released {
        Some((heap, bytes)) => {
            if crate::perf_flags::defer_empty_drops() {
                crate::host::release_later(crate::host::DeferredDropKind::Heap, vec![heap], bytes);
            } else {
                drop(heap);
            }
            bytes
        }
        None => 0,
    }
}

fn refill_default_heap_from_bg(device: &ID3D12Device, bytes: u64) -> bool {
    if !crate::perf_flags::alloc_off_frame() || bytes == 0 || bytes > DEFAULT_HEAP_SPARE_MAX {
        DEFAULT_HEAP_SPARE
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refill_in_flight = false;
        return false;
    }
    let headroom_ok = !crate::cardmem::low_reserve()
        && crate::cardmem::may_grow(bytes)
        && vram_headroom_allows(bytes);
    if !headroom_ok {
        DEFAULT_HEAP_SPARE
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refill_in_flight = false;
        return false;
    }
    let already_fits = {
        let slot = DEFAULT_HEAP_SPARE.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.spare
            .as_ref()
            .is_some_and(|(_, sz)| *sz >= bytes && *sz <= bytes.saturating_mul(2))
    };
    if already_fits {
        DEFAULT_HEAP_SPARE
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refill_in_flight = false;
        return false;
    }
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::HeapGrow);
    let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateHeap);
    // SAFETY: plain creation of a zeroed buffer-only default heap.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    drop(_hitch);
    let Some(heap) = made.ok().and(heap) else {
        DEFAULT_HEAP_SPARE
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refill_in_flight = false;
        return false;
    };
    let replaced = {
        let mut slot = DEFAULT_HEAP_SPARE.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.install(heap, bytes)
    };
    drop(replaced);
    note_bg_refill();
    true
}

/// Pure VRAM headroom gate: returns `true` iff adding `extra` bytes still
/// leaves at least `reserve` bytes below `budget`.
#[inline]
pub(crate) fn has_vram_headroom(budget: u64, used: u64, extra: u64, reserve: u64) -> bool {
    budget > 0
        && used
            .saturating_add(extra)
            .saturating_add(reserve)
            <= budget
}

/// Pure host RAM headroom gate: returns `true` iff available physical RAM
/// minus `extra` still leaves at least `reserve` bytes free.
#[inline]
pub(crate) fn has_ram_headroom(avail: u64, extra: u64, reserve: u64) -> bool {
    avail >= extra.saturating_add(reserve)
}

/// Checks whether DXGI VRAM headroom allows pre-allocating `extra` bytes.
/// Uses the last cached DXGI sample when present to avoid extra DXGI queries;
/// falls back to `cardmem::figures()` only before the first sample exists.
pub(crate) fn vram_headroom_allows(extra: u64) -> bool {
    let figures = crate::cardmem::last_figures().or_else(crate::cardmem::figures);
    match figures {
        Some(f) => has_vram_headroom(f.budget, f.used, extra, VRAM_PREALLOC_RESERVE),
        None => true,
    }
}

/// Minimum accepted value (in MiB) for `XIAOHU_TEST_FREE_RAM_MB` so accidental
/// boolean values like `1` are ignored with a warning rather than simulating
/// 1 MiB of free physical RAM.
pub(crate) const TEST_FREE_RAM_MIN_MB: u64 = 64;
/// Maximum accepted value (in MiB) for `XIAOHU_TEST_FREE_RAM_MB`.
pub(crate) const TEST_FREE_RAM_MAX_MB: u64 = 1_048_576;

/// Pure parser for `XIAOHU_TEST_FREE_RAM_MB`.
///
/// Unset, empty, `0`, `off`, `false`, `no`, or `default` leaves the test
/// override off (`(None, None)`). Integers in
/// `TEST_FREE_RAM_MIN_MB..=TEST_FREE_RAM_MAX_MB` enable the override (returned
/// in bytes); anything else leaves it off and returns the rejected raw string
/// for a single startup warning.
fn parse_test_free_ram_mb(value: Option<&str>) -> (Option<u64>, Option<String>) {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, None);
    };
    if raw == "0"
        || raw.eq_ignore_ascii_case("off")
        || raw.eq_ignore_ascii_case("false")
        || raw.eq_ignore_ascii_case("no")
        || raw.eq_ignore_ascii_case("default")
    {
        return (None, None);
    }
    match raw.parse::<u64>() {
        Ok(mb) if (TEST_FREE_RAM_MIN_MB..=TEST_FREE_RAM_MAX_MB).contains(&mb) => {
            (Some(mb << 20), None)
        }
        _ => (None, Some(raw.to_owned())),
    }
}

struct TestFreeRamState {
    bytes: Option<u64>,
    invalid: Option<String>,
}

static TEST_FREE_RAM: OnceLock<TestFreeRamState> = OnceLock::new();

fn test_free_ram_state() -> &'static TestFreeRamState {
    TEST_FREE_RAM.get_or_init(|| {
        let raw = std::env::var("XIAOHU_TEST_FREE_RAM_MB").ok();
        let (bytes, invalid) = parse_test_free_ram_mb(raw.as_deref());
        TestFreeRamState { bytes, invalid }
    })
}

/// Resolves `XIAOHU_TEST_FREE_RAM_MB` once at startup and logs a single
/// warning when active or invalid.
pub fn init_test_free_ram() {
    let state = test_free_ram_state();
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        if let Some(bytes) = state.bytes {
            tracing::warn!(
                mb = bytes >> 20,
                "alloc_bg: test: free memory is taken to be this (XIAOHU_TEST_FREE_RAM_MB)"
            );
        } else if let Some(ref bad) = state.invalid {
            tracing::warn!(
                value = %bad,
                min_mb = TEST_FREE_RAM_MIN_MB,
                max_mb = TEST_FREE_RAM_MAX_MB,
                "alloc_bg: invalid XIAOHU_TEST_FREE_RAM_MB (expected {TEST_FREE_RAM_MIN_MB}..={TEST_FREE_RAM_MAX_MB} MiB or 0/off): ignored"
            );
        }
    });
}

/// Free physical RAM as the heap pools and the spares made ahead see it. For
/// tests on a PC with memory to spare, `XIAOHU_TEST_FREE_RAM_MB` has them see
/// that much instead; nothing else is told so.
pub(crate) fn free_ram() -> Option<u64> {
    test_free_ram_state().bytes.or_else(crate::host::available_physical_ram)
}

/// Checks whether host physical RAM headroom allows pre-allocating `extra` bytes.
pub(crate) fn ram_headroom_allows(extra: u64) -> bool {
    match free_ram() {
        Some(avail) => has_ram_headroom(avail, extra, RAM_PREALLOC_RESERVE),
        None => true,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Job<D, T, B, P = u32> {
    HeapRefill(D, usize),
    OwnedSlabRefill,
    DefaultHeapRefill(D, u64),
    CardMapBufRefill(D),
    CmdAllocRefill(D, usize),
    SharedScrub(D),
    TexPregrow(usize),
    DlssPrecreate(P),
    EntryAhead,
    ScratchPrewarm,
    CmdPrewarm,
    HelperPrewarm,
    Texture(T),
    BufObj(B),
    TexObj(TexObjJob),
}

impl<D, T, B, P> Job<D, T, B, P> {
    /// Asks the driver for memory, on locks that frame threads ask it with:
    /// done at normal priority with `XIAOHU_LOCK_CEILING=2`
    /// ([`crate::ceiling`]). A texture has its own ([`Job::Texture`], from
    /// `1` on); what compiles shaders or clears memory is long and stays
    /// below normal.
    fn makes_memory(&self) -> bool {
        match self {
            Job::HeapRefill(..)
            | Job::OwnedSlabRefill
            | Job::DefaultHeapRefill(..)
            | Job::CardMapBufRefill(_)
            | Job::CmdAllocRefill(..)
            | Job::TexPregrow(_)
            | Job::BufObj(_)
            | Job::TexObj(_) => true,
            Job::SharedScrub(_)
            | Job::DlssPrecreate(_)
            | Job::EntryAhead
            | Job::ScratchPrewarm
            | Job::CmdPrewarm
            | Job::HelperPrewarm
            | Job::Texture(_) => false,
        }
    }
}

struct Queue<D, T, B, P = u32> {
    heap_refills: VecDeque<(D, usize)>,
    heap_queued: [bool; 5],
    ownedslab_queued: bool,
    default_heap_refill: Option<(D, u64)>,
    cardmap_buf_refill: Option<D>,
    cmd_alloc_refills: VecDeque<(D, usize)>,
    cmd_alloc_queued: [bool; 3],
    shared_scrub: Option<D>,
    tex_pregrows: VecDeque<usize>,
    tex_pool_queued: [bool; 3],
    dlss_precreates: VecDeque<P>,
    entry_ahead_queued: bool,
    scratch_prewarm_queued: bool,
    cmd_prewarm_queued: bool,
    helper_prewarm_queued: bool,
    textures: VecDeque<T>,
    bufobjs: VecDeque<B>,
    tex_objs: VecDeque<TexObjJob>,
    tex_obj_queued: BTreeSet<usize>,
    tex_obj_wave: TexObjWave,
    lane2_cursor: u8,
}

impl<D, T, B, P> Queue<D, T, B, P> {
    const fn new() -> Self {
        Self {
            heap_refills: VecDeque::new(),
            heap_queued: [false; 5],
            ownedslab_queued: false,
            default_heap_refill: None,
            cardmap_buf_refill: None,
            cmd_alloc_refills: VecDeque::new(),
            cmd_alloc_queued: [false; 3],
            shared_scrub: None,
            tex_pregrows: VecDeque::new(),
            tex_pool_queued: [false; 3],
            dlss_precreates: VecDeque::new(),
            entry_ahead_queued: false,
            scratch_prewarm_queued: false,
            cmd_prewarm_queued: false,
            helper_prewarm_queued: false,
            textures: VecDeque::new(),
            bufobjs: VecDeque::new(),
            tex_objs: VecDeque::new(),
            tex_obj_queued: BTreeSet::new(),
            tex_obj_wave: TexObjWave::new(),
            lane2_cursor: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.heap_refills.is_empty()
            && !self.ownedslab_queued
            && self.default_heap_refill.is_none()
            && self.cardmap_buf_refill.is_none()
            && self.cmd_alloc_refills.is_empty()
            && self.shared_scrub.is_none()
            && self.tex_pregrows.is_empty()
            && self.dlss_precreates.is_empty()
            && !self.entry_ahead_queued
            && !self.scratch_prewarm_queued
            && !self.cmd_prewarm_queued
            && !self.helper_prewarm_queued
            && self.textures.is_empty()
            && self.bufobjs.is_empty()
            && self.tex_objs.is_empty()
    }

    fn push_heap_refill(&mut self, device: D, kind: usize) -> bool {
        if kind >= self.heap_queued.len() || self.heap_queued[kind] {
            return false;
        }
        self.heap_queued[kind] = true;
        self.heap_refills.push_back((device, kind));
        true
    }

    fn push_ownedslab_refill(&mut self) -> bool {
        if self.ownedslab_queued {
            return false;
        }
        self.ownedslab_queued = true;
        true
    }

    fn push_default_heap_refill(&mut self, device: D, bytes: u64) -> bool {
        if bytes == 0 || self.default_heap_refill.is_some() {
            return false;
        }
        self.default_heap_refill = Some((device, bytes));
        true
    }

    fn push_cardmap_buf_refill(&mut self, device: D) -> bool {
        if self.cardmap_buf_refill.is_some() {
            return false;
        }
        self.cardmap_buf_refill = Some(device);
        true
    }

    fn push_cmd_alloc_refill(&mut self, device: D, kind: usize) -> bool {
        if kind >= self.cmd_alloc_queued.len() || self.cmd_alloc_queued[kind] {
            return false;
        }
        self.cmd_alloc_queued[kind] = true;
        self.cmd_alloc_refills.push_back((device, kind));
        true
    }

    fn push_shared_scrub(&mut self, device: D) -> bool {
        if self.shared_scrub.is_some() {
            return false;
        }
        self.shared_scrub = Some(device);
        true
    }

    fn push_tex_pregrow(&mut self, pool_index: usize) -> bool {
        if pool_index >= self.tex_pool_queued.len() || self.tex_pool_queued[pool_index] {
            return false;
        }
        self.tex_pool_queued[pool_index] = true;
        self.tex_pregrows.push_back(pool_index);
        true
    }

    fn push_dlss_precreate(&mut self, job: P, max_len: usize) -> bool {
        if max_len == 0 || self.dlss_precreates.len() >= max_len {
            return false;
        }
        self.dlss_precreates.push_back(job);
        true
    }

    fn push_entry_ahead(&mut self) -> bool {
        !std::mem::replace(&mut self.entry_ahead_queued, true)
    }

    fn push_scratch_prewarm(&mut self) -> bool {
        if self.scratch_prewarm_queued {
            return false;
        }
        self.scratch_prewarm_queued = true;
        true
    }

    fn push_cmd_prewarm(&mut self) -> bool {
        if self.cmd_prewarm_queued {
            return false;
        }
        self.cmd_prewarm_queued = true;
        true
    }

    fn push_helper_prewarm(&mut self) -> bool {
        if self.helper_prewarm_queued {
            return false;
        }
        self.helper_prewarm_queued = true;
        true
    }

    fn push_texture(&mut self, tex: T, max_len: usize) -> bool {
        if self.textures.len() >= max_len {
            return false;
        }
        self.textures.push_back(tex);
        true
    }

    fn push_bufobj(&mut self, obj: B, max_len: usize) -> bool {
        if self.bufobjs.len() >= max_len {
            return false;
        }
        self.bufobjs.push_back(obj);
        true
    }

    fn push_tex_obj(&mut self, job: TexObjJob, max_len: usize) -> bool {
        if job.addr == 0
            || self.tex_objs.len() >= max_len
            || !self.tex_obj_queued.insert(job.addr)
        {
            return false;
        }
        if self.tex_obj_wave.started_at.is_none() {
            self.tex_obj_wave.started_at = Some(std::time::Instant::now());
        }
        match job.origin {
            TexObjOrigin::Pool => {
                self.tex_obj_wave.enqueued_pool = self.tex_obj_wave.enqueued_pool.saturating_add(1);
            }
            TexObjOrigin::Viewed => {
                self.tex_obj_wave.enqueued_viewed =
                    self.tex_obj_wave.enqueued_viewed.saturating_add(1);
            }
        }
        self.tex_objs.push_back(job);
        true
    }

    fn finish_tex_obj(
        &mut self,
        outcome: crate::resource::PrecreateOutcome,
        elapsed_us: u64,
    ) -> Option<TexObjWaveReport> {
        let w = &mut self.tex_obj_wave;
        w.in_flight = w.in_flight.saturating_sub(1);
        match outcome {
            crate::resource::PrecreateOutcome::CreatedPool => {
                w.created_pool = w.created_pool.saturating_add(1);
                w.worker_us = w.worker_us.saturating_add(elapsed_us);
            }
            crate::resource::PrecreateOutcome::CreatedViewed => {
                w.created_viewed = w.created_viewed.saturating_add(1);
                w.worker_us = w.worker_us.saturating_add(elapsed_us);
            }
            crate::resource::PrecreateOutcome::AlreadyMade => {
                w.skipped_already = w.skipped_already.saturating_add(1);
            }
            crate::resource::PrecreateOutcome::Gone => {
                w.skipped_gone = w.skipped_gone.saturating_add(1);
            }
            crate::resource::PrecreateOutcome::Ineligible => {
                w.skipped_ineligible = w.skipped_ineligible.saturating_add(1);
            }
        }
        if w.in_flight == 0 && self.tex_objs.is_empty() {
            let wall_us = w
                .started_at
                .map_or(0, |t| t.elapsed().as_micros().min(u64::MAX as u128) as u64);
            let report = TexObjWaveReport {
                enqueued_pool: w.enqueued_pool,
                enqueued_viewed: w.enqueued_viewed,
                created_pool: w.created_pool,
                created_viewed: w.created_viewed,
                skipped_already: w.skipped_already,
                skipped_gone: w.skipped_gone,
                skipped_ineligible: w.skipped_ineligible,
                wall_us,
                worker_us: w.worker_us,
            };
            *w = TexObjWave::new();
            Some(report)
        } else {
            None
        }
    }

    /// Pops the next job with strict priority:
    /// 1. Buffer-heap refills (`heaps.rs`)
    /// 2. Owned-slab and default-heap spare refills (`ownedslab.rs`, `Host::buffer_heap`/`uav_buffer_in_heap`)
    /// 3. Off-frame zeroing of returned `Kind::Shared` slices (`heaps.rs`)
    /// 4. Texture-pool pregrows (`texheap.rs`)
    /// 5. Round-robin across loaded textures, buffer objects, and title texture host objects so none starves.
    fn pop(&mut self) -> Option<Job<D, T, B, P>> {
        if let Some((device, kind)) = self.heap_refills.pop_front() {
            self.heap_queued[kind] = false;
            return Some(Job::HeapRefill(device, kind));
        }
        if self.ownedslab_queued {
            self.ownedslab_queued = false;
            return Some(Job::OwnedSlabRefill);
        }
        if let Some((device, bytes)) = self.default_heap_refill.take() {
            return Some(Job::DefaultHeapRefill(device, bytes));
        }
        if let Some(device) = self.cardmap_buf_refill.take() {
            return Some(Job::CardMapBufRefill(device));
        }
        if let Some((device, kind)) = self.cmd_alloc_refills.pop_front() {
            self.cmd_alloc_queued[kind] = false;
            return Some(Job::CmdAllocRefill(device, kind));
        }
        if let Some(device) = self.shared_scrub.take() {
            return Some(Job::SharedScrub(device));
        }
        if let Some(pool) = self.tex_pregrows.pop_front() {
            self.tex_pool_queued[pool] = false;
            return Some(Job::TexPregrow(pool));
        }
        if let Some(job) = self.dlss_precreates.pop_front() {
            return Some(Job::DlssPrecreate(job));
        }
        if std::mem::take(&mut self.entry_ahead_queued) {
            return Some(Job::EntryAhead);
        }
        if self.scratch_prewarm_queued {
            self.scratch_prewarm_queued = false;
            return Some(Job::ScratchPrewarm);
        }
        if self.cmd_prewarm_queued {
            self.cmd_prewarm_queued = false;
            return Some(Job::CmdPrewarm);
        }
        if self.helper_prewarm_queued {
            self.helper_prewarm_queued = false;
            return Some(Job::HelperPrewarm);
        }
        for offset in 0..3u8 {
            let slot = (self.lane2_cursor + offset) % 3;
            match slot {
                0 => {
                    if let Some(tex) = self.textures.pop_front() {
                        self.lane2_cursor = (slot + 1) % 3;
                        return Some(Job::Texture(tex));
                    }
                }
                1 => {
                    if let Some(obj) = self.bufobjs.pop_front() {
                        self.lane2_cursor = (slot + 1) % 3;
                        return Some(Job::BufObj(obj));
                    }
                }
                _ => {
                    if let Some(job) = self.tex_objs.pop_front() {
                        self.tex_obj_queued.remove(&job.addr);
                        self.tex_obj_wave.in_flight += 1;
                        self.lane2_cursor = (slot + 1) % 3;
                        return Some(Job::TexObj(job));
                    }
                }
            }
        }
        None
    }
}

/// A mip or loaded handle's texture to make.
struct TextureJob {
    hosted: Weak<crate::texevents::Hosted>,
    /// Its bytes are not there yet (`XIAOHU_TEX_AHEAD_EARLY`): made only with
    /// room on the card, since many reads may wait in the storage queue.
    early: bool,
}

/// Whether a texture whose bytes are still being read may be made now.
fn early_allowed(room: bool, pressure: crate::commit_pressure::CommitPressure) -> bool {
    room && pressure == crate::commit_pressure::CommitPressure::Normal
}

type LiveQueue = Queue<
    ID3D12Device,
    TextureJob,
    ((u64, usize), Weak<crate::bufobj::Object>),
    crate::dlss::PrecreateJob,
>;

// SAFETY: `ID3D12Device` is free-threaded; `Weak<Hosted>` and `Weak<Object>` are `Send`.
struct SharedQueue(Mutex<LiveQueue>, Condvar);
unsafe impl Send for SharedQueue {}
unsafe impl Sync for SharedQueue {}

static QUEUE: SharedQueue = SharedQueue(Mutex::new(Queue::new()), Condvar::new());
static WORKERS_STARTED: OnceLock<bool> = OnceLock::new();

fn ensure_workers() -> bool {
    *WORKERS_STARTED.get_or_init(|| {
        let mut spawned = 0usize;
        for i in 0..WORKER_COUNT {
            match std::thread::Builder::new()
                .name(format!("xiaohu-alloc-{i}"))
                .spawn(worker_loop)
            {
                Ok(_) => spawned += 1,
                Err(e) => {
                    tracing::warn!(error = %e, worker = i, "alloc_bg: failed to spawn background allocation worker");
                }
            }
        }
        if spawned > 0 {
            tracing::info!(
                workers = spawned,
                vram_reserve_mb = VRAM_PREALLOC_RESERVE >> 20,
                ram_reserve_mb = RAM_PREALLOC_RESERVE >> 20,
                alloc_off_frame = crate::perf_flags::alloc_off_frame(),
                heap_grow_ahead = crate::perf_flags::heap_grow_ahead_watermark_pct(),
                buf_commit_pool = crate::perf_flags::buf_commit_pool(),
                shared_buf_pool = crate::perf_flags::shared_buf_pool(),
                cardmap_buf_pool = crate::perf_flags::cardmap_buf_pool(),
                dlss_precreate = crate::perf_flags::dlss_precreate(),
                scratch_prewarm = crate::perf_flags::scratch_prewarm(),
                cmd_prewarm = crate::perf_flags::cmd_prewarm(),
                helper_prewarm = crate::perf_flags::helper_prewarm(),
                cmd_alloc_spare = crate::perf_flags::cmd_alloc_spare(),
                tex_obj_ahead = crate::perf_flags::tex_obj_ahead().as_str(),
                "alloc_bg: background allocation workers started"
            );
            true
        } else {
            false
        }
    })
}

/// Whether the workers run beside the title's threads, not below them
/// (`XIAOHU_ALLOC_PACE`, off by default). Below normal, a worker gets no
/// processor while all are busy: the heap that was to be there before it was
/// asked for comes late, and the thread that needs it makes it itself.
/// `XIAOHU_LOCK_CEILING=2` raises a worker only once it has a job in hand,
/// which it needs a processor for first.
fn beside_the_title() -> bool {
    xiaohu_core::switch::on_either("XIAOHU_ALLOC_PACE", "VICTORY_ALLOC_PACE")
}

fn worker_loop() {
    #[cfg(windows)]
    if !beside_the_title() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: lowering the current background worker thread's priority prevents
        // off-frame heap/resource creation from preempting title render/submit threads.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
    // It makes the loaded textures the next submission shows.
    crate::ceiling::joins(crate::ceiling::Work::Lands);
    let heaps_too = crate::ceiling::raises(crate::ceiling::Work::Keeps);
    let _bg = crate::hitch::bg_alloc_scope();
    let mut bufobj_ops: u64 = 0;
    loop {
        let job = {
            let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
            while q.is_empty() {
                q = QUEUE.1.wait(q).unwrap_or_else(|e| e.into_inner());
            }
            q.pop()
        };
        let _raised = (heaps_too && job.as_ref().is_some_and(Job::makes_memory)).then(crate::ceiling::raise);
        match job {
            Some(Job::HeapRefill(device, kind)) => {
                if crate::heaps::refill_from_bg(&device, kind) {
                    HEAP_REFILLED.fetch_add(1, Relaxed);
                    note_bg_refill();
                }
            }
            Some(Job::OwnedSlabRefill) => {
                if crate::ownedslab::refill_from_bg() {
                    HEAP_REFILLED.fetch_add(1, Relaxed);
                    note_bg_refill();
                }
            }
            Some(Job::DefaultHeapRefill(device, bytes)) => {
                if refill_default_heap_from_bg(&device, bytes) {
                    HEAP_REFILLED.fetch_add(1, Relaxed);
                }
            }
            Some(Job::CardMapBufRefill(device)) => {
                let _ = crate::cardmap_pool::refill_from_bg(&device);
            }
            Some(Job::CmdAllocRefill(device, kind)) => {
                let _ = crate::allocators::refill_spare_from_bg(&device, kind);
            }
            Some(Job::SharedScrub(device)) => {
                let _ = crate::heaps::scrub_shared_from_bg(&device);
            }
            Some(Job::TexPregrow(pool_index)) => {
                if crate::texheap::pregrow_pool_from_bg(pool_index) {
                    TEX_POOL_PREGROWN.fetch_add(1, Relaxed);
                }
            }
            Some(Job::DlssPrecreate(job)) => {
                crate::dlss::run_precreate(job);
            }
            Some(Job::EntryAhead) => {
                crate::host::stock_for_entry_from_bg();
            }
            Some(Job::ScratchPrewarm) => {
                crate::host::prewarm_list_scratch_from_bg();
            }
            Some(Job::CmdPrewarm) => {
                crate::allocators::prewarm_cmd_objects_from_bg();
            }
            Some(Job::HelperPrewarm) => {
                crate::host::prewarm_helpers_from_bg();
            }
            Some(Job::Texture(TextureJob { hosted, early })) => {
                if let Some(hosted) = hosted.upgrade()
                    && !hosted.settled()
                    && (!early || early_allowed(vram_headroom_allows(0), crate::commit_pressure::current()))
                    && hosted.make_before_need()
                {
                    TEX_PREPPED.fetch_add(1, Relaxed);
                }
            }
            Some(Job::BufObj((key, weak))) => {
                if let Some(object) = weak.upgrade()
                    && object.in_class()
                {
                    if crate::shadow::prepare_uploaded_copy(key, object) {
                        BUFOBJ_PREPPED.fetch_add(1, Relaxed);
                    }
                }
                bufobj_ops = bufobj_ops.wrapping_add(1);
                if bufobj_ops & 63 == 0 {
                    crate::shadow::sweep_dead_prepared();
                }
            }
            Some(Job::TexObj(job)) => {
                let (outcome, elapsed_us) =
                    crate::resource::precreate_host_texture(job.addr, job.origin);
                match outcome {
                    crate::resource::PrecreateOutcome::CreatedPool => {
                        TEX_OBJ_PRECREATED_POOL.fetch_add(1, Relaxed);
                        TEX_OBJ_BG_US.fetch_add(elapsed_us, Relaxed);
                    }
                    crate::resource::PrecreateOutcome::CreatedViewed => {
                        TEX_OBJ_PRECREATED_VIEWED.fetch_add(1, Relaxed);
                        TEX_OBJ_BG_US.fetch_add(elapsed_us, Relaxed);
                    }
                    crate::resource::PrecreateOutcome::AlreadyMade => {
                        TEX_OBJ_SKIPPED_ALREADY.fetch_add(1, Relaxed);
                    }
                    crate::resource::PrecreateOutcome::Gone => {
                        TEX_OBJ_SKIPPED_GONE.fetch_add(1, Relaxed);
                    }
                    crate::resource::PrecreateOutcome::Ineligible => {
                        TEX_OBJ_SKIPPED_INELIGIBLE.fetch_add(1, Relaxed);
                    }
                }
                let finished = {
                    let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
                    q.finish_tex_obj(outcome, elapsed_us)
                };
                if let Some(report) = finished {
                    log_tex_obj_wave_finished(report);
                }
            }
            None => {}
        }
    }
}

/// Enqueues a background heap refill for `heaps::Kind` (`0..5`).
/// Returns `true` if queued; `false` if already queued or workers unavailable.
pub(crate) fn enqueue_heap_refill(device: ID3D12Device, kind: usize) -> bool {
    if !crate::heaps::bg_refill_allowed(kind) || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_heap_refill(device, kind)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues a background 16 MiB `ownedslab` spare creation (`XIAOHU_ALLOC_OFF_FRAME=1`).
/// Returns `true` if queued; `false` if switch is off, already queued, or workers unavailable.
pub(crate) fn enqueue_ownedslab_refill() -> bool {
    if !crate::perf_flags::alloc_off_frame() || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_ownedslab_refill()
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues a background pre-made default-heap spare of `bytes` (`<= DEFAULT_HEAP_SPARE_MAX`)
/// for `Host::buffer_heap` / `Host::uav_buffer_in_heap` when `XIAOHU_ALLOC_OFF_FRAME=1`.
pub(crate) fn enqueue_default_heap_refill(device: ID3D12Device, bytes: u64) -> bool {
    if !crate::perf_flags::alloc_off_frame()
        || bytes == 0
        || bytes > DEFAULT_HEAP_SPARE_MAX
        || !ensure_workers()
    {
        return false;
    }
    {
        let mut slot = DEFAULT_HEAP_SPARE.0.lock().unwrap_or_else(|e| e.into_inner());
        if slot.refill_in_flight
            || slot
                .spare
                .as_ref()
                .is_some_and(|(_, sz)| *sz >= bytes && *sz <= bytes.saturating_mul(2))
        {
            return false;
        }
        slot.refill_in_flight = true;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_default_heap_refill(device, bytes)
    };
    if queued {
        QUEUE.1.notify_one();
    } else {
        DEFAULT_HEAP_SPARE
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refill_in_flight = false;
    }
    queued
}

/// Enqueues a background `GPU_UPLOAD` spare buffer refill for `cardmap_pool`
/// when `XIAOHU_CARDMAP_BUF_POOL` is active.
/// Returns `true` if queued; `false` if inactive, already queued, or workers unavailable.
pub(crate) fn enqueue_cardmap_buf_refill(device: ID3D12Device) -> bool {
    if !crate::cardmap_pool::is_active() || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_cardmap_buf_refill(device)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues a background command-allocator spare refill for `allocators` kind
/// (`0 = DIRECT`, `1 = COPY`, `2 = COMPUTE`) when `XIAOHU_CMD_ALLOC_SPARE` is on.
/// Returns `true` if queued; `false` if switch is off, already queued, or workers unavailable.
pub(crate) fn enqueue_cmd_alloc_refill(device: ID3D12Device, kind: usize) -> bool {
    if crate::perf_flags::cmd_alloc_spare() == 0 || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_cmd_alloc_refill(device, kind)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues off-frame zeroing of returned `Kind::Shared` slices on the
/// background allocation workers (`XIAOHU_SHARED_BUF_POOL=1`).
/// Returns `true` if queued; `false` if already queued, inactive, or workers unavailable.
pub(crate) fn enqueue_shared_scrub(device: ID3D12Device) -> bool {
    if !crate::heaps::shared_buf_pool_active() || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_shared_scrub(device)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues a background D3D12MA texture-pool pregrow for `pool_index` (`0..3`).
pub(crate) fn enqueue_tex_pregrow(pool_index: usize) -> bool {
    if !crate::perf_flags::alloc_off_frame() || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_tex_pregrow(pool_index)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues a loaded texture's `Hosted` for background `ID3D12Resource` creation.
pub(crate) fn enqueue_texture(hosted: Weak<crate::texevents::Hosted>) -> bool {
    crate::perf_flags::loaded_tex_bg() && push_texture_job(TextureJob { hosted, early: false })
}

/// Enqueues the texture of a streamed level set whose reads have just been
/// asked for (`XIAOHU_TEX_AHEAD_EARLY`).
pub(crate) fn enqueue_early_texture(hosted: Weak<crate::texevents::Hosted>) -> bool {
    crate::perf_flags::tex_ahead_early() && push_texture_job(TextureJob { hosted, early: true })
}

fn push_texture_job(job: TextureJob) -> bool {
    if !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_texture(job, MAX_TEXTURE_QUEUE)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues a newly registered uploaded buffer object for background
/// `Shadow::uploaded_copy` preparation.
pub(crate) fn enqueue_bufobj(key: (u64, usize), object: Weak<crate::bufobj::Object>) -> bool {
    if !crate::perf_flags::alloc_off_frame() || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_bufobj((key, object), MAX_BUFOBJ_QUEUE)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Enqueues laid-out alias-pool title textures for off-frame host-object
/// creation (`XIAOHU_TEX_OBJ_AHEAD`, `PoolOnly` or `PoolAndViewed`).
/// Non-blocking; deduplicates by resource address and drops excess if full.
pub(crate) fn enqueue_tex_objs_pool(addrs: &[usize]) -> usize {
    let mode = crate::perf_flags::tex_obj_ahead();
    if addrs.is_empty() || !mode.is_enabled() || !ensure_workers() {
        return 0;
    }
    let (queued, queue_len) = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0usize;
        for &addr in addrs {
            if q.push_tex_obj(
                TexObjJob {
                    addr,
                    origin: TexObjOrigin::Pool,
                },
                MAX_TEX_OBJ_QUEUE,
            ) {
                count += 1;
            }
        }
        (count, q.tex_objs.len())
    };
    if queued > 1 {
        QUEUE.1.notify_all();
    } else if queued == 1 {
        QUEUE.1.notify_one();
    }
    tracing::info!(
        mode = mode.as_str(),
        origin = "pool",
        enqueued = queued,
        requested = addrs.len(),
        queue_len,
        "tex_obj_ahead: enqueued title textures for off-frame creation"
    );
    queued
}

/// Enqueues a single viewed title texture for off-frame host-object creation
/// (`XIAOHU_TEX_OBJ_AHEAD=1` / `pool`). Non-blocking; deduplicates by address.
pub(crate) fn enqueue_tex_obj_viewed(addr: usize) -> bool {
    let mode = crate::perf_flags::tex_obj_ahead();
    if addr == 0 || !mode.includes_viewed() || !ensure_workers() {
        return false;
    }
    let (queued, queue_len) = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        let ok = q.push_tex_obj(
            TexObjJob {
                addr,
                origin: TexObjOrigin::Viewed,
            },
            MAX_TEX_OBJ_QUEUE,
        );
        (ok, q.tex_objs.len())
    };
    if queued {
        QUEUE.1.notify_one();
        if !VIEWED_ENQUEUE_LOGGED.swap(true, Relaxed) {
            tracing::info!(
                mode = mode.as_str(),
                origin = "viewed",
                enqueued = 1usize,
                queue_len,
                "tex_obj_ahead: first viewed title texture enqueued for off-frame creation"
            );
        }
    }
    queued
}

/// Enqueues a one-shot DLSS Super Resolution feature pre-creation job on
/// `alloc_bg` (`XIAOHU_DLSS_PRECREATE=1`). Non-blocking; drops if queue full.
pub(crate) fn enqueue_dlss_precreate(job: crate::dlss::PrecreateJob) -> bool {
    if !crate::perf_flags::dlss_precreate() || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_dlss_precreate(job, MAX_DLSS_PRECREATE_QUEUE)
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// A world is about to appear behind the loading screen
/// (`XIAOHU_ENTRY_AHEAD`): what its first two frames otherwise make on the
/// title's recording threads is made here. Asked again for every world.
pub(crate) fn enqueue_entry_ahead() -> bool {
    // (The stock of upload heaps is begun here too: `crate::heaps::entry_target`.)
    if !(crate::perf_flags::entry_ahead() || crate::perf_flags::upload_heap_stock()) || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_entry_ahead()
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

static SCRATCH_PREWARM_ENQUEUED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Enqueues a one-shot background pre-warm of card-mapped `HostList` scratch
/// chunks into `SPARE` (`XIAOHU_SCRATCH_PREWARM=1`), triggered once when the
/// first alias pool is laid out during loading.
pub(crate) fn enqueue_scratch_prewarm_once() -> bool {
    if !crate::perf_flags::scratch_prewarm()
        || SCRATCH_PREWARM_ENQUEUED.swap(true, Relaxed)
        || !ensure_workers()
    {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_scratch_prewarm()
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

static CMD_PREWARM_ENQUEUED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Enqueues a one-shot background pre-creation and priming of D3D12 command
/// allocators, idle `HostList`s, and closed side command lists
/// (`XIAOHU_CMD_PREWARM=1`), triggered once when the first alias pool is laid
/// out during loading.
pub(crate) fn enqueue_cmd_prewarm_once() -> bool {
    if !crate::perf_flags::cmd_prewarm()
        || CMD_PREWARM_ENQUEUED.swap(true, Relaxed)
        || !ensure_workers()
    {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_cmd_prewarm()
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

static HELPER_PREWARM_ENQUEUED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Enqueues a one-shot background pre-compilation of lazy layer helper shaders
/// and pre-allocation of the 16 MiB raw-memory directory
/// (`XIAOHU_HELPER_PREWARM=1`), triggered once when the first alias pool is
/// laid out during loading.
pub(crate) fn enqueue_helper_prewarm_once() -> bool {
    if !crate::perf_flags::helper_prewarm()
        || HELPER_PREWARM_ENQUEUED.swap(true, Relaxed)
        || !ensure_workers()
    {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_helper_prewarm()
    };
    if queued {
        QUEUE.1.notify_one();
    }
    queued
}

/// Counters for diagnostics/tests: `[tex_prepped, bufobj_prepped, heap_refilled, tex_pool_pregrown]`.
#[allow(dead_code)]
pub(crate) fn counts() -> [u64; 4] {
    [
        TEX_PREPPED.load(Relaxed),
        BUFOBJ_PREPPED.load(Relaxed),
        HEAP_REFILLED.load(Relaxed),
        TEX_POOL_PREGROWN.load(Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_prioritizes_heaps_and_tex_pools_before_resources() {
        let mut q: Queue<u32, u32, u32> = Queue::new();
        assert!(q.push_texture(10, 8));
        assert!(q.push_bufobj(20, 8));
        assert!(q.push_tex_pregrow(2));
        assert!(q.push_heap_refill(99, 0));

        assert_eq!(q.pop(), Some(Job::HeapRefill(99, 0)));
        assert_eq!(q.pop(), Some(Job::TexPregrow(2)));
        assert_eq!(q.pop(), Some(Job::Texture(10)));
        assert_eq!(q.pop(), Some(Job::BufObj(20)));
        assert_eq!(q.pop(), None);
    }

    /// `XIAOHU_LOCK_CEILING=2` raises the thread for the short jobs that ask
    /// for memory, not for those that keep a processor for long.
    #[test]
    fn only_jobs_that_ask_for_memory_run_at_normal_priority() {
        let made: [Job<u32, u32, u32>; 3] = [Job::HeapRefill(1, 0), Job::TexPregrow(0), Job::BufObj(1)];
        assert!(made.iter().all(Job::makes_memory));
        let long: [Job<u32, u32, u32>; 3] = [Job::HelperPrewarm, Job::SharedScrub(1), Job::DlssPrecreate(1)];
        assert!(!long.iter().any(Job::makes_memory));
    }

    #[test]
    fn entry_ahead_is_asked_once_until_taken_and_goes_before_the_resources() {
        let mut q: Queue<u32, u32, u32> = Queue::new();
        assert!(q.push_texture(10, 8));
        assert!(q.push_entry_ahead());
        assert!(!q.push_entry_ahead(), "one is waiting");
        assert!(q.push_heap_refill(99, 0));
        assert_eq!(q.pop(), Some(Job::HeapRefill(99, 0)));
        assert_eq!(q.pop(), Some(Job::EntryAhead));
        assert!(q.push_entry_ahead(), "the next world asks again");
        assert!(!q.is_empty());
        assert_eq!(q.pop(), Some(Job::EntryAhead));
        assert_eq!(q.pop(), Some(Job::Texture(10)));
        assert!(q.is_empty());
    }

    #[test]
    fn queue_deduplicates_heap_refills_and_tex_pregrows_until_popped() {
        let mut q: Queue<u32, u32, u32> = Queue::new();
        assert!(q.push_heap_refill(1, 0));
        assert!(!q.push_heap_refill(2, 0));
        assert!(q.push_heap_refill(3, 1));
        assert!(q.push_heap_refill(6, 4));
        assert!(!q.push_heap_refill(7, 4));
        assert!(!q.push_heap_refill(4, 5));
        assert!(!q.push_heap_refill(4, 99));

        assert!(q.push_tex_pregrow(0));
        assert!(!q.push_tex_pregrow(0));
        assert!(!q.push_tex_pregrow(3));

        assert_eq!(q.pop(), Some(Job::HeapRefill(1, 0)));
        assert!(q.push_heap_refill(5, 0));
        assert_eq!(q.pop(), Some(Job::HeapRefill(3, 1)));
        assert_eq!(q.pop(), Some(Job::HeapRefill(6, 4)));
        assert_eq!(q.pop(), Some(Job::HeapRefill(5, 0)));
        assert_eq!(q.pop(), Some(Job::TexPregrow(0)));
        assert!(q.push_tex_pregrow(0));
        assert_eq!(q.pop(), Some(Job::TexPregrow(0)));
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn queue_interleaves_textures_and_bufobjs_and_enforces_bounds() {
        let mut q: Queue<u32, u32, u32> = Queue::new();
        assert!(q.push_texture(1, 2));
        assert!(q.push_texture(2, 2));
        assert!(!q.push_texture(3, 2));
        assert!(q.push_bufobj(10, 2));
        assert!(q.push_bufobj(20, 2));
        assert!(!q.push_bufobj(30, 2));

        assert_eq!(q.pop(), Some(Job::Texture(1)));
        assert_eq!(q.pop(), Some(Job::BufObj(10)));
        assert_eq!(q.pop(), Some(Job::Texture(2)));
        assert_eq!(q.pop(), Some(Job::BufObj(20)));
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn a_texture_without_its_bytes_waits_for_room_and_calm() {
        use crate::commit_pressure::CommitPressure;
        assert!(early_allowed(true, CommitPressure::Normal));
        assert!(!early_allowed(false, CommitPressure::Normal));
        assert!(!early_allowed(true, CommitPressure::Critical));
    }

    #[test]
    fn headroom_gates_respect_reserves_and_avoid_overflow() {
        let gib = 1u64 << 30;
        let mib = 1u64 << 20;
        assert!(has_vram_headroom(11 * gib, 6 * gib, 128 * mib, VRAM_PREALLOC_RESERVE));
        assert!(!has_vram_headroom(8 * gib, 7 * gib + 400 * mib, 128 * mib, VRAM_PREALLOC_RESERVE));
        assert!(!has_vram_headroom(0, 0, 64 * mib, VRAM_PREALLOC_RESERVE));
        assert!(!has_vram_headroom(12 * gib, u64::MAX, 64 * mib, VRAM_PREALLOC_RESERVE));

        assert!(has_ram_headroom(16 * gib, 128 * mib, RAM_PREALLOC_RESERVE));
        assert!(!has_ram_headroom(4 * gib, 128 * mib, RAM_PREALLOC_RESERVE));
        assert!(!has_ram_headroom(2 * gib, 128 * mib, RAM_PREALLOC_RESERVE));
    }

    #[test]
    fn queue_deduplicates_shared_scrub_and_prioritizes_after_heap_refills() {
        let mut q: Queue<u32, u32, u32> = Queue::new();
        assert!(q.push_texture(10, 8));
        assert!(q.push_tex_pregrow(1));
        assert!(q.push_shared_scrub(77));
        assert!(!q.push_shared_scrub(88));
        assert!(q.push_heap_refill(99, 3));

        assert_eq!(q.pop(), Some(Job::HeapRefill(99, 3)));
        assert_eq!(q.pop(), Some(Job::SharedScrub(77)));
        assert!(q.push_shared_scrub(88));
        assert_eq!(q.pop(), Some(Job::SharedScrub(88)));
        assert_eq!(q.pop(), Some(Job::TexPregrow(1)));
        assert_eq!(q.pop(), Some(Job::Texture(10)));
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn queue_prioritizes_ownedslab_and_default_heap_refills_and_deduplicates() {
        let mut q: Queue<u32, u32, u32> = Queue::new();
        assert!(q.push_texture(1, 4));
        assert!(q.push_shared_scrub(50));
        assert!(q.push_default_heap_refill(70, 256 << 10));
        assert!(!q.push_default_heap_refill(71, 256 << 10));
        assert!(!q.push_default_heap_refill(72, 0));
        assert!(q.push_ownedslab_refill());
        assert!(!q.push_ownedslab_refill());
        assert!(q.push_heap_refill(90, 2));

        assert_eq!(q.pop(), Some(Job::HeapRefill(90, 2)));
        assert_eq!(q.pop(), Some(Job::OwnedSlabRefill));
        assert_eq!(q.pop(), Some(Job::DefaultHeapRefill(70, 256 << 10)));
        assert_eq!(q.pop(), Some(Job::SharedScrub(50)));
        assert_eq!(q.pop(), Some(Job::Texture(1)));
        assert_eq!(q.pop(), None);

        // Once popped, both can be queued again.
        assert!(q.push_ownedslab_refill());
        assert!(q.push_default_heap_refill(80, 1 << 20));
        assert_eq!(q.pop(), Some(Job::OwnedSlabRefill));
        assert_eq!(q.pop(), Some(Job::DefaultHeapRefill(80, 1 << 20)));
    }

    #[test]
    fn default_heap_spare_matches_within_2x_and_releases_cleanly() {
        let mut s = DefaultHeapSpare::<u32>::new();
        assert_eq!(s.take_fit(256 << 10), None);

        assert_eq!(s.install(1, 256 << 10), None);
        // Too small for 512 KiB -> miss, spare kept.
        assert_eq!(s.take_fit(512 << 10), None);
        // Too large for 64 KiB (> 2x waste) -> miss, spare kept.
        assert_eq!(s.take_fit(64 << 10), None);
        // Exact fit or within 2x (128 KiB..=256 KiB) -> hit.
        assert_eq!(s.take_fit(256 << 10), Some((1, 256 << 10)));
        assert_eq!(s.take_fit(256 << 10), None);

        // Install and release under pressure.
        assert_eq!(s.install(2, 1 << 20), None);
        assert_eq!(s.release(), Some((2, 1 << 20)));
        assert_eq!(s.release(), None);
    }

    #[test]
    fn test_free_ram_parser_treats_zero_and_unset_as_off_and_rejects_below_floor() {
        for off in [None, Some(""), Some("   "), Some("0"), Some(" 0 "), Some("off"), Some("OFF"), Some("false"), Some("no"), Some("default")] {
            assert_eq!(parse_test_free_ram_mb(off), (None, None), "expected off for {off:?}");
        }
        for bad in ["1", "63", "lots", "-100", "2000000"] {
            assert_eq!(
                parse_test_free_ram_mb(Some(bad)),
                (None, Some(bad.to_owned())),
                "expected rejected invalid value for {bad:?}"
            );
        }
        assert_eq!(parse_test_free_ram_mb(Some("64")), (Some(64 << 20), None));
        assert_eq!(parse_test_free_ram_mb(Some(" 1500 ")), (Some(1500 << 20), None));
        assert_eq!(parse_test_free_ram_mb(Some("1048576")), (Some(1_048_576 << 20), None));
    }

    #[test]
    fn heap_grow_status_line_reports_refills_and_fg_kind_and_size() {
        let mut by_kind = [0u64; HEAP_GROW_KIND_COUNT];
        by_kind[HeapGrowKind::Upload as usize] = 1;
        by_kind[HeapGrowKind::OwnedSlab as usize] = 2;
        let line = format_heap_grow_status_line(
            4,
            3,
            1,
            HeapGrowStats {
                bg_refills: 12,
                maker_spare_hits: 9,
                fg_grows: 3,
                fg_by_kind: by_kind,
                fg_last_kind: HeapGrowKind::OwnedSlab.name(),
                fg_last_bytes: 16 << 20,
                fg_max_bytes: 128 << 20,
            },
        );
        assert!(line.contains("+4 bg refills (+3 spare hits, +1 fg grows)"));
        assert!(line.contains("total 12 bg refills, 9 spare hits, 3 fg grows"));
        assert!(line.contains("last=ownedslab 16384 KiB, max=131072 KiB"));
        assert!(line.contains("upload=1"));
        assert!(line.contains("ownedslab=2"));
    }

    #[test]
    fn queue_deduplicates_cmd_alloc_refills_and_prioritizes_ahead_of_textures() {
        let mut q = Queue::<u32, u32, u32>::new();
        assert!(q.push_texture(99, 8));
        assert!(q.push_cmd_alloc_refill(7, 0));
        assert!(!q.push_cmd_alloc_refill(7, 0), "same kind deduplicated while queued");
        assert!(q.push_cmd_alloc_refill(7, 1));
        assert!(!q.push_cmd_alloc_refill(7, 3), "out-of-range kind rejected");
        assert!(q.push_heap_refill(5, 0));

        assert_eq!(q.pop(), Some(Job::HeapRefill(5, 0)));
        assert_eq!(q.pop(), Some(Job::CmdAllocRefill(7, 0)));
        assert_eq!(q.pop(), Some(Job::CmdAllocRefill(7, 1)));
        assert_eq!(q.pop(), Some(Job::Texture(99)));
        assert!(q.is_empty());

        // Re-enqueueing after pop is allowed.
        assert!(q.push_cmd_alloc_refill(8, 0));
        assert_eq!(q.pop(), Some(Job::CmdAllocRefill(8, 0)));
    }

    #[test]
    fn queue_deduplicates_cardmap_buf_refill_and_prioritizes_ahead_of_textures() {
        let mut q = Queue::<u32, u32, u32>::new();
        assert!(q.push_texture(99, 8));
        assert!(q.push_cardmap_buf_refill(42));
        assert!(!q.push_cardmap_buf_refill(43), "duplicate cardmap refill ignored while queued");
        assert!(q.push_heap_refill(5, 0));

        assert_eq!(q.pop(), Some(Job::HeapRefill(5, 0)));
        assert_eq!(q.pop(), Some(Job::CardMapBufRefill(42)));
        assert_eq!(q.pop(), Some(Job::Texture(99)));
        assert!(q.is_empty());

        // Re-enqueueing after pop is allowed.
        assert!(q.push_cardmap_buf_refill(44));
        assert_eq!(q.pop(), Some(Job::CardMapBufRefill(44)));
    }

    #[test]
    fn queue_deduplicates_bounds_and_interleaves_tex_objs() {
        let mut q = Queue::<u32, u32, u32>::new();
        let pool_a = TexObjJob { addr: 0x1000, origin: TexObjOrigin::Pool };
        let pool_b = TexObjJob { addr: 0x2000, origin: TexObjOrigin::Pool };
        let viewed_a = TexObjJob { addr: 0x1000, origin: TexObjOrigin::Viewed };
        let viewed_c = TexObjJob { addr: 0x3000, origin: TexObjOrigin::Viewed };
        let zero = TexObjJob { addr: 0, origin: TexObjOrigin::Pool };

        assert!(!q.push_tex_obj(zero, 2), "null resource address rejected");
        assert!(q.push_tex_obj(pool_a, 2));
        assert!(!q.push_tex_obj(viewed_a, 2), "same address deduplicated across origins");
        assert!(q.push_tex_obj(pool_b, 2));
        assert!(!q.push_tex_obj(viewed_c, 2), "max_len bound enforced");

        assert!(q.push_texture(10, 4));
        assert!(q.push_bufobj(20, 4));
        assert!(q.push_heap_refill(99, 0));

        // Lane 1 heap refill always runs before Lane 2 jobs.
        assert_eq!(q.pop(), Some(Job::HeapRefill(99, 0)));
        // Lane 2 round-robins across Texture, BufObj, and TexObj.
        assert_eq!(q.pop(), Some(Job::Texture(10)));
        assert_eq!(q.pop(), Some(Job::BufObj(20)));
        assert_eq!(q.pop(), Some(Job::TexObj(pool_a)));
        assert_eq!(q.pop(), Some(Job::TexObj(pool_b)));
        assert!(q.is_empty());

        // Once popped, the same address may be re-queued.
        assert!(q.push_tex_obj(viewed_a, 2));
        assert_eq!(q.pop(), Some(Job::TexObj(viewed_a)));
        assert!(q.is_empty());
    }

    #[test]
    fn tex_obj_ahead_status_line_formats_counts_time_and_waits() {
        let line = format_tex_obj_ahead_status_line(
            crate::perf_flags::TexObjAheadMode::PoolAndViewed,
            TexObjAheadStats {
                precreated_pool: 505,
                precreated_viewed: 12,
                skipped_already: 2,
                skipped_gone: 1,
                skipped_ineligible: 10,
                bg_us: 241_300,
                waited_in_flight: 1,
                wait_us: 600,
            },
        );
        assert!(line.contains("XIAOHU_TEX_OBJ_AHEAD=pool"));
        assert!(line.contains("made_ahead=517 (pool=505 viewed=12) in 241.3 ms"));
        assert!(line.contains("first_use_waited=3 (in_flight=1 wait_ms=0.6 fg_first=2)"));
        assert!(line.contains("skipped_gone=1 skipped_ineligible=10"));
    }

    #[test]
    fn tex_obj_wave_reports_only_after_last_in_flight_job_and_resets() {
        use crate::resource::PrecreateOutcome;

        let mut q = Queue::<u32, u32, u32>::new();
        let p1 = TexObjJob { addr: 0x1000, origin: TexObjOrigin::Pool };
        let p2 = TexObjJob { addr: 0x2000, origin: TexObjOrigin::Pool };
        let v1 = TexObjJob { addr: 0x3000, origin: TexObjOrigin::Viewed };

        assert!(q.push_tex_obj(p1, 8));
        assert!(q.push_tex_obj(p2, 8));
        assert!(q.push_tex_obj(v1, 8));

        // Two workers pop concurrently; one job remains queued.
        assert_eq!(q.pop(), Some(Job::TexObj(p1)));
        assert_eq!(q.pop(), Some(Job::TexObj(p2)));
        assert_eq!(q.finish_tex_obj(PrecreateOutcome::CreatedPool, 400), None);

        // Worker pops the final job while the other worker is still in flight.
        assert_eq!(q.pop(), Some(Job::TexObj(v1)));
        assert!(q.tex_objs.is_empty());
        // Finishing v1 first must not close the wave while p2 is still in flight.
        assert_eq!(q.finish_tex_obj(PrecreateOutcome::Ineligible, 0), None);

        // Finishing the last in-flight job emits the complete wave report.
        let report = q
            .finish_tex_obj(PrecreateOutcome::CreatedPool, 600)
            .expect("wave should finish once queue and in-flight are both empty");
        assert_eq!(report.enqueued(), 3);
        assert_eq!(report.enqueued_pool, 2);
        assert_eq!(report.enqueued_viewed, 1);
        assert_eq!(report.created(), 2);
        assert_eq!(report.created_pool, 2);
        assert_eq!(report.created_viewed, 0);
        assert_eq!(report.skipped_already, 0);
        assert_eq!(report.skipped_gone, 0);
        assert_eq!(report.skipped_ineligible, 1);
        assert_eq!(report.worker_us, 1_000);

        let line = format_tex_obj_wave_finished(
            crate::perf_flags::TexObjAheadMode::PoolOnly,
            report,
        );
        assert!(line.contains("lane finished 3 queued title textures (pool=2 viewed=1)"));
        assert!(line.contains("(1.0 ms worker): created=2 (pool=2 viewed=0)"));
        assert!(line.contains("fg_first=0 gone=0 ineligible=1 mode=pool-only"));

        // Next wave starts cleanly from zero.
        let p3 = TexObjJob { addr: 0x4000, origin: TexObjOrigin::Pool };
        assert!(q.push_tex_obj(p3, 8));
        assert_eq!(q.pop(), Some(Job::TexObj(p3)));
        let wave2 = q
            .finish_tex_obj(PrecreateOutcome::AlreadyMade, 0)
            .expect("second wave should report independently");
        assert_eq!(wave2.enqueued(), 1);
        assert_eq!(wave2.created(), 0);
        assert_eq!(wave2.skipped_already, 1);
        assert_eq!(wave2.worker_us, 0);
    }

    #[test]
    fn queue_prioritizes_dlss_precreate_and_scratch_prewarm_after_heaps_and_before_lane2() {
        let mut q: Queue<u32, u32, u32, u32> = Queue::new();
        assert!(q.push_texture(100, 8));
        assert!(q.push_scratch_prewarm());
        assert!(!q.push_scratch_prewarm(), "scratch prewarm deduplicates");
        assert!(q.push_dlss_precreate(7, 2));
        assert!(q.push_dlss_precreate(8, 2));
        assert!(!q.push_dlss_precreate(9, 2), "dlss precreate respects cap");
        assert!(q.push_tex_pregrow(0));

        assert_eq!(q.pop(), Some(Job::TexPregrow(0)));
        assert_eq!(q.pop(), Some(Job::DlssPrecreate(7)));
        assert_eq!(q.pop(), Some(Job::DlssPrecreate(8)));
        assert_eq!(q.pop(), Some(Job::ScratchPrewarm));
        assert_eq!(q.pop(), Some(Job::Texture(100)));
        assert!(q.is_empty());
    }

    #[test]
    fn queue_prioritizes_cmd_prewarm_after_scratch_and_before_lane2() {
        let mut q: Queue<u32, u32, u32, u32> = Queue::new();
        assert!(q.push_texture(100, 8));
        assert!(q.push_cmd_prewarm());
        assert!(!q.push_cmd_prewarm(), "cmd prewarm deduplicates");
        assert!(q.push_scratch_prewarm());
        assert!(q.push_tex_pregrow(0));

        assert_eq!(q.pop(), Some(Job::TexPregrow(0)));
        assert_eq!(q.pop(), Some(Job::ScratchPrewarm));
        assert_eq!(q.pop(), Some(Job::CmdPrewarm));
        assert_eq!(q.pop(), Some(Job::Texture(100)));
        assert!(q.is_empty());
    }

    #[test]
    fn queue_prioritizes_helper_prewarm_after_cmd_and_before_lane2() {
        let mut q: Queue<u32, u32, u32, u32> = Queue::new();
        assert!(q.push_texture(100, 8));
        assert!(q.push_helper_prewarm());
        assert!(!q.push_helper_prewarm(), "helper prewarm deduplicates");
        assert!(q.push_cmd_prewarm());
        assert!(q.push_scratch_prewarm());

        assert_eq!(q.pop(), Some(Job::ScratchPrewarm));
        assert_eq!(q.pop(), Some(Job::CmdPrewarm));
        assert_eq!(q.pop(), Some(Job::HelperPrewarm));
        assert_eq!(q.pop(), Some(Job::Texture(100)));
        assert!(q.is_empty());
    }
}
