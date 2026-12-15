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

use std::collections::VecDeque;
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

static TEX_PREPPED: AtomicU64 = AtomicU64::new(0);
static BUFOBJ_PREPPED: AtomicU64 = AtomicU64::new(0);
static HEAP_REFILLED: AtomicU64 = AtomicU64::new(0);
static TEX_POOL_PREGROWN: AtomicU64 = AtomicU64::new(0);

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
/// since the last report. Silent when `XIAOHU_ALLOC_OFF_FRAME` is off.
pub(crate) fn heap_grow_status_line() {
    if !crate::perf_flags::alloc_off_frame() {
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
            drop(heap);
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

/// Checks whether host physical RAM headroom allows pre-allocating `extra` bytes.
pub(crate) fn ram_headroom_allows(extra: u64) -> bool {
    match crate::host::available_physical_ram() {
        Some(avail) => has_ram_headroom(avail, extra, RAM_PREALLOC_RESERVE),
        None => true,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Job<D, T, B> {
    HeapRefill(D, usize),
    OwnedSlabRefill,
    DefaultHeapRefill(D, u64),
    CmdAllocRefill(D, usize),
    SharedScrub(D),
    TexPregrow(usize),
    Texture(T),
    BufObj(B),
}

struct Queue<D, T, B> {
    heap_refills: VecDeque<(D, usize)>,
    heap_queued: [bool; 5],
    ownedslab_queued: bool,
    default_heap_refill: Option<(D, u64)>,
    cmd_alloc_refills: VecDeque<(D, usize)>,
    cmd_alloc_queued: [bool; 3],
    shared_scrub: Option<D>,
    tex_pregrows: VecDeque<usize>,
    tex_pool_queued: [bool; 3],
    textures: VecDeque<T>,
    bufobjs: VecDeque<B>,
    prefer_tex: bool,
}

impl<D, T, B> Queue<D, T, B> {
    const fn new() -> Self {
        Self {
            heap_refills: VecDeque::new(),
            heap_queued: [false; 5],
            ownedslab_queued: false,
            default_heap_refill: None,
            cmd_alloc_refills: VecDeque::new(),
            cmd_alloc_queued: [false; 3],
            shared_scrub: None,
            tex_pregrows: VecDeque::new(),
            tex_pool_queued: [false; 3],
            textures: VecDeque::new(),
            bufobjs: VecDeque::new(),
            prefer_tex: true,
        }
    }

    fn is_empty(&self) -> bool {
        self.heap_refills.is_empty()
            && !self.ownedslab_queued
            && self.default_heap_refill.is_none()
            && self.cmd_alloc_refills.is_empty()
            && self.shared_scrub.is_none()
            && self.tex_pregrows.is_empty()
            && self.textures.is_empty()
            && self.bufobjs.is_empty()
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

    /// Pops the next job with strict priority:
    /// 1. Buffer-heap refills (`heaps.rs`)
    /// 2. Owned-slab and default-heap spare refills (`ownedslab.rs`, `Host::buffer_heap`/`uav_buffer_in_heap`)
    /// 3. Off-frame zeroing of returned `Kind::Shared` slices (`heaps.rs`)
    /// 4. Texture-pool pregrows (`texheap.rs`)
    /// 5. Interleaved loaded textures and buffer objects so neither starves.
    fn pop(&mut self) -> Option<Job<D, T, B>> {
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
        let has_tex = !self.textures.is_empty();
        let has_buf = !self.bufobjs.is_empty();
        match (has_tex, has_buf) {
            (true, true) => {
                let take_tex = self.prefer_tex;
                self.prefer_tex = !self.prefer_tex;
                if take_tex {
                    self.textures.pop_front().map(Job::Texture)
                } else {
                    self.bufobjs.pop_front().map(Job::BufObj)
                }
            }
            (true, false) => self.textures.pop_front().map(Job::Texture),
            (false, true) => self.bufobjs.pop_front().map(Job::BufObj),
            (false, false) => None,
        }
    }
}

type LiveQueue = Queue<
    ID3D12Device,
    Weak<crate::texevents::Hosted>,
    ((u64, usize), Weak<crate::bufobj::Object>),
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
                buf_commit_pool = crate::perf_flags::buf_commit_pool(),
                shared_buf_pool = crate::perf_flags::shared_buf_pool(),
                cmd_alloc_spare = crate::perf_flags::cmd_alloc_spare(),
                "alloc_bg: background allocation workers started"
            );
            true
        } else {
            false
        }
    })
}

fn worker_loop() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: lowering the current background worker thread's priority prevents
        // off-frame heap/resource creation from preempting title render/submit threads.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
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
            Some(Job::Texture(weak)) => {
                if let Some(hosted) = weak.upgrade()
                    && hosted.made().is_none()
                {
                    let (_, created) = hosted.texture_making(crate::texevents::Maker::Thread);
                    if created {
                        TEX_PREPPED.fetch_add(1, Relaxed);
                    }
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
    if !crate::perf_flags::alloc_off_frame() || !ensure_workers() {
        return false;
    }
    let queued = {
        let mut q = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
        q.push_texture(hosted, MAX_TEXTURE_QUEUE)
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
}
