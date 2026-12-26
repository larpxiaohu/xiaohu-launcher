//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap. A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A card heap's size, the smaller PC heap size on `< 20 GiB` RAM hosts, and
/// the largest buffer cut from one (larger ones are committed, as before).
const HEAP: u64 = 128 << 20;
const PC_HEAP_SMALL_RAM: u64 = 64 << 20;
const SMALL_RAM_THRESHOLD: u64 = 20 << 30;
const LOW_AVAIL_RAM: u64 = 2 << 30;
const SPARE_IDLE: Duration = Duration::from_secs(15);
/// Minimum effective card-memory budget to retain idle 128 MiB spare heaps
/// when another kind is about to grow.
const SPARE_BUDGET_MIN: u64 = 10 << 30;
/// Treat the last 5% of DXGI non-local (shared) memory as headroom before
/// parking idle host-visible spare heaps, matching `cardmem`'s shared margin.
const NON_LOCAL_MARGIN_DIVISOR: u64 = 20;
/// Reserve room for four regular spares (`Card`, `Upload`, `ReadBack`, `Shared`)
/// before retaining spares indefinitely under `cardmem` headroom.
const BASE_SPARE_BYTES: u64 = 4 * HEAP;
const BRIEF_IDLE: Duration = Duration::from_secs(30);
/// Continuous disuse before idle buffer spares expire under Tight commit pressure (`XIAOHU_COMMIT_PRESSURE_LIVE=1`).
const TIGHT_SPARE_IDLE: Duration = Duration::from_secs(30);
/// Keep a short reuse window even at Critical commit pressure to avoid creating
/// and releasing the same heap every frame (`XIAOHU_COMMIT_PRESSURE_LIVE=1`).
const CRITICAL_SPARE_IDLE: Duration = Duration::from_secs(5);

fn pressure_idle_limit(pressure: crate::commit_pressure::CommitPressure) -> Option<Duration> {
    use crate::commit_pressure::CommitPressure;
    match pressure {
        CommitPressure::Normal => None,
        CommitPressure::Tight => Some(TIGHT_SPARE_IDLE),
        CommitPressure::Critical => Some(CRITICAL_SPARE_IDLE),
    }
}
static CARD_SPLIT: OnceLock<bool> = OnceLock::new();

fn card_split_in(value: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_core::switch::word_in("XIAOHU_CARD_SPLIT", value, &["0", "1"]) == Some("1")
}

/// Whether RT lists get their own pool for transient device-local buffers (`XIAOHU_CARD_SPLIT=1`).
pub(crate) fn card_split() -> bool {
    *CARD_SPLIT.get_or_init(|| {
        let env = std::env::var_os("XIAOHU_CARD_SPLIT")
            .or_else(|| std::env::var_os("VICTORY_CARD_SPLIT"));
        card_split_in(env.as_deref())
    })
}
const MOST: u64 = 32 << 20;
/// Maximum single-buffer size eligible for placed-buffer pooling (`32 MiB`).
pub(crate) const MOST_BYTES: u64 = MOST;
/// Compact `Kind::Shared` heap block size when `XIAOHU_SHARED_BUF_POOL=1`
/// runs standalone (`32 MiB` held idle in system RAM, `0 MiB` VRAM).
pub(crate) const SHARED_BUF_POOL_BLOCK: u64 = 32 << 20;
/// Compact `Kind::ReadBack` heap block size when `XIAOHU_ALLOC_OFF_FRAME=1`
/// (`32 MiB` held idle in system RAM, `0 MiB` VRAM; equals [`MOST`] so every
/// pooled read-back buffer fits in a single spare).
const READBACK_HEAP_OFF_FRAME: u64 = 32 << 20;
/// Number of pool requests per sliding-window bucket for tracking the largest
/// recent request size in [`Pool::needs_refill`].
const RECENT_REQ_WINDOW: u32 = 128;
/// Maximum contiguous dirty range zeroed per background scrub pass (`4 MiB`).
const SCRUB_CHUNK: u64 = 4 << 20;
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Total host physical RAM in bytes (`0` if unavailable), cached once.
fn total_physical_ram() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain POD structure sized with `dwLength`.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: valid sized pointer.
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            xiaohu_core::sim_pc::total_ram(m.ullTotalPhys)
        } else {
            0
        }
    })
}

/// Smaller card heap block size under the 12 GB Series X profile (`32 MiB` vs
/// `128 MiB`) to cut empty heap stranding and spare size in VRAM.
const CARD_HEAP_CARD12: u64 = 32 << 20;
/// `D3D12_HEAP_TYPE_GPU_UPLOAD` pool block size (`64 MiB` normal, `32 MiB` under
/// the 12 GB profile) to keep peak spare VRAM bounded while covering 256 KiB / 1 MiB /
/// 4 MiB scratch and window buffers without per-buffer committed resources.
const GPU_UPLOAD_HEAP: u64 = 64 << 20;
const GPU_UPLOAD_HEAP_CARD12: u64 = 32 << 20;

/// Optional environment override (`XIAOHU_CARD_HEAP_MB` / `VICTORY_CARD_HEAP_MB`,
/// in MiB, 16..=512) for `Kind::Card` heap block size.
fn card_heap_override() -> Option<u64> {
    static OVERRIDE: OnceLock<Option<u64>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let mb = std::env::var("XIAOHU_CARD_HEAP_MB")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_CARD_HEAP_MB")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .and_then(|v| v.trim().parse::<u64>().ok())?;
        let bytes = mb.clamp(16, 512) << 20;
        tracing::info!("heaps: card heap block size {} MiB (XIAOHU_CARD_HEAP_MB)", bytes >> 20);
        Some(bytes)
    })
}

fn card_heap_size_for_profile(len: u64, env_override: Option<u64>, card12: bool) -> u64 {
    let base = env_override.unwrap_or(if card12 { CARD_HEAP_CARD12 } else { HEAP });
    base.max(len)
}

fn gpu_upload_heap_size_for_profile(len: u64, card12: bool) -> u64 {
    let base = if card12 { GPU_UPLOAD_HEAP_CARD12 } else { GPU_UPLOAD_HEAP };
    base.max(len)
}

fn pc_heap_block() -> u64 {
    static PC_BLOCK: OnceLock<u64> = OnceLock::new();
    *PC_BLOCK.get_or_init(|| {
        let small = std::env::var("XIAOHU_SMALL_PC_HEAPS").as_deref() == Ok("1");
        let total = total_physical_ram();
        let block = if small {
            32 << 20
        } else if total > 0 && total < SMALL_RAM_THRESHOLD {
            PC_HEAP_SMALL_RAM
        } else {
            HEAP
        };
        tracing::info!(small, mib = block >> 20, "PC heap block size (XIAOHU_SMALL_PC_HEAPS)");
        block
    })
}

fn shared_heap_size_for(
    len: u64,
    pc_block: impl FnOnce() -> u64,
    buf_commit_pool: bool,
    shared_buf_pool: bool,
) -> u64 {
    let base = if shared_buf_pool && !buf_commit_pool {
        SHARED_BUF_POOL_BLOCK
    } else {
        pc_block()
    };
    base.max(len)
}

fn readback_heap_size_for(
    len: u64,
    pc_block: impl FnOnce() -> u64,
    alloc_off_frame: bool,
) -> u64 {
    let base = if alloc_off_frame {
        READBACK_HEAP_OFF_FRAME
    } else {
        pc_block()
    };
    base.max(len)
}

/// The heaps of `XIAOHU_HEAP_PARTS`: the largest buffer that is placed fits.
///
/// While any thread makes a heap, the card's queue stands at the next change
/// of a tiled buffer's memory (`UpdateTileMappings`, `crate::sparse`), and a
/// small committed buffer or a descriptor heap made on a frame thread waits,
/// for as long as the making takes. Work without those does not wait. Beside
/// one upload heap of 128 MiB the longest such wait was 5.5 ms (the longest of
/// 25: 12.5), beside four of 32 MiB made one after the other 1.7 (4.1); card
/// heaps 3.7 (7.3) and 2.2 (3.4). A device of its own with free memory; short
/// of it, a heap takes several times as long.
const PART: u64 = MOST;

/// A heap of `whole` bytes in parts: the size of each and how many.
const fn in_parts(whole: u64) -> (u64, usize) {
    if whole > PART { (PART, whole.div_ceil(PART) as usize) } else { (whole, 1) }
}

/// The heap size of `kind` without `XIAOHU_HEAP_PARTS`; only the kinds it cuts.
fn whole_heap_size(kind: Kind) -> u64 {
    match kind {
        Kind::Upload => pc_heap_block(),
        _ => card_heap_size_for_profile(STEP, card_heap_override(), crate::cardmem::card12_profile()),
    }
}

/// Whether `XIAOHU_HEAP_PARTS` cuts the heaps of `kind`.
fn in_parts_asked(kind: Kind) -> bool {
    match kind {
        Kind::Card => crate::perf_flags::heap_parts(),
        Kind::Upload => crate::perf_flags::heap_parts_uploads(),
        _ => false,
    }
}

/// How many heaps of `kind` take the place of one: 1 without `XIAOHU_HEAP_PARTS`.
/// What is kept and made ahead is counted in heaps, and is multiplied by this.
fn parts_of(kind: Kind) -> usize {
    if in_parts_asked(kind) { in_parts(whole_heap_size(kind)).1 } else { 1 }
}

/// The room asked for before a heap of `kind` is made ahead or kept: the whole
/// one's, as without `XIAOHU_HEAP_PARTS`. The card's figures are up to a frame
/// old and the parts are made one after the other: asked for one part each,
/// all four would pass on the room for one.
fn room_ahead(kind: Kind) -> u64 {
    heap_size_for(kind, STEP).saturating_mul(parts_of(kind) as u64)
}

/// Whether so few empty heaps are left that the parts of a whole one are
/// filled up again. Never where a heap is not in parts.
const fn parts_short(empties: usize, parts: usize) -> bool {
    empties < parts / 2
}

/// Until when ([`crate::host::now_us`]) no refill is asked for by
/// [`parts_short`], by kind: the last one was refused or not wanted.
static PARTS_REFUSED_US: [AtomicU64; KIND_COUNT] = [const { AtomicU64::new(0) }; KIND_COUNT];
const PARTS_REFUSED_SPAN_US: u64 = 1_000_000;

/// Heap size for `kind`, ensuring at least `len` bytes fit even for oversized
/// single allocations: `64 MiB` for PC heaps (`Upload`/`ReadBack`/`Shared`) on
/// `< 20 GiB` RAM hosts, `128 MiB` otherwise (`32 MiB` for `Kind::ReadBack` when
/// `XIAOHU_ALLOC_OFF_FRAME=1`; `32 MiB` for `Kind::Shared` when standalone
/// `XIAOHU_SHARED_BUF_POOL=1` is active; `32 MiB` for `Card` under the 12 GB
/// Series X profile, overridable via `XIAOHU_CARD_HEAP_MB`; `64 MiB` / `32 MiB`
/// for `GpuUpload`).
fn heap_size_for(kind: Kind, len: u64) -> u64 {
    match kind {
        Kind::Card | Kind::Upload if in_parts_asked(kind) => in_parts(whole_heap_size(kind)).0.max(len),
        Kind::Card | Kind::Brief => {
            card_heap_size_for_profile(len, card_heap_override(), crate::cardmem::card12_profile())
        }
        Kind::GpuUpload => gpu_upload_heap_size_for_profile(len, crate::cardmem::card12_profile()),
        Kind::Upload => pc_heap_block().max(len),
        Kind::ReadBack => readback_heap_size_for(
            len,
            pc_heap_block,
            crate::perf_flags::alloc_off_frame() || crate::perf_flags::heap_grow_ahead(),
        ),
        Kind::Shared => shared_heap_size_for(
            len,
            pc_heap_block,
            crate::perf_flags::buf_commit_pool(),
            crate::perf_flags::shared_buf_pool(),
        ),
    }
}

/// Sentinel in `SAMPLED_FREE_RAM` meaning the last query returned `None`.
const FREE_RAM_UNKNOWN: u64 = u64::MAX;

static FREE_RAM_SAMPLE_US: AtomicU64 = AtomicU64::new(0);
static SAMPLED_FREE_RAM: AtomicU64 = AtomicU64::new(FREE_RAM_UNKNOWN);

/// Available host physical RAM sampled at most once per second. Shared by
/// [`low_physical_ram`], `upload_keep`, and [`crate::hitch_light`] so
/// `GlobalMemoryStatusEx` runs at most once per second across `heaps`.
pub(crate) fn sampled_free_ram() -> Option<u64> {
    let now = crate::host::now_us();
    let prev = FREE_RAM_SAMPLE_US.load(Ordering::Relaxed);
    if (prev == 0 || now.saturating_sub(prev) >= 1_000_000)
        && FREE_RAM_SAMPLE_US
            .compare_exchange(prev, now.max(1), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        let avail = crate::alloc_bg::free_ram();
        SAMPLED_FREE_RAM.store(avail.unwrap_or(FREE_RAM_UNKNOWN), Ordering::Relaxed);
        return avail;
    }
    let v = SAMPLED_FREE_RAM.load(Ordering::Relaxed);
    (v != FREE_RAM_UNKNOWN).then_some(v)
}

/// Samples available host physical RAM immediately and refreshes the shared
/// 1 Hz cache so frame threads calling [`low_physical_ram`] reuse it.
fn refresh_free_ram() -> Option<u64> {
    let now = crate::host::now_us().max(1);
    let avail = crate::alloc_bg::free_ram();
    SAMPLED_FREE_RAM.store(avail.unwrap_or(FREE_RAM_UNKNOWN), Ordering::Relaxed);
    FREE_RAM_SAMPLE_US.store(now, Ordering::Relaxed);
    avail
}

/// Whether available host physical RAM is below [`LOW_AVAIL_RAM`] (2 GiB),
/// sampled at most once per second.
fn low_physical_ram() -> bool {
    sampled_free_ram().is_some_and(|avail| avail < LOW_AVAIL_RAM)
}

#[inline]
fn commit_critical() -> bool {
    crate::commit_pressure::current() == crate::commit_pressure::CommitPressure::Critical
}

/// Whether the last look found the memory low enough for `upload_keep`: it then
/// stays in force until `upload_keep::RESUME` is free.
static UPLOAD_KEEP_LOW: AtomicBool = AtomicBool::new(false);

fn upload_keep_memory(free_ram: Option<u64>) -> crate::upload_keep::Memory {
    let was = UPLOAD_KEEP_LOW.load(Ordering::Relaxed);
    let memory = crate::upload_keep::memory_after(was, free_ram, commit_critical());
    let low = !crate::upload_keep::uses_legacy(memory);
    if low != was {
        UPLOAD_KEEP_LOW.store(low, Ordering::Relaxed);
    }
    memory
}

/// Whether `XIAOHU_UPLOAD_HEAP_KEEP` is currently active (switch ON and free
/// physical RAM fallen below `alloc_bg::RAM_PREALLOC_RESERVE`). With room,
/// returns `false` so `Kind::Upload` follows the exact legacy path.
#[inline]
fn upload_keep_active_for(free_ram: Option<u64>) -> bool {
    !crate::upload_keep::uses_legacy(upload_keep_memory(free_ram))
}

/// Cooldown deadline (`host::now_us`) suppressing doomed `Kind::Upload`
/// background refills for 1 s after `refill_from_bg` fails PC headroom while
/// `XIAOHU_UPLOAD_HEAP_KEEP` is on. `0` when RAM headroom is healthy.
static UPLOAD_REFILL_BACKOFF_US: AtomicU64 = AtomicU64::new(0);
const UPLOAD_REFILL_BACKOFF_SPAN_US: u64 = 1_000_000;

/// Lock-free summary of empty `Kind::Upload` heaps (and whether any have
/// Intel-retired pieces waiting to empty), updated under `POOLS` only when
/// `XIAOHU_UPLOAD_HEAP_KEEP` is on. Lets `sweep_kept_uploads` skip both memory
/// queries and locking when nothing can be released, and lets
/// `waited_creates_line` report kept bytes without locking `POOLS`.
static UPLOAD_EMPTY_COUNT: AtomicUsize = AtomicUsize::new(0);
static UPLOAD_EMPTY_BYTES: AtomicU64 = AtomicU64::new(0);
static UPLOAD_HAS_RETIRED: AtomicBool = AtomicBool::new(false);

fn sync_upload_empty_state(pool: &Pool) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    let mut retired = false;
    for h in pool.heaps.iter().flatten() {
        if h.empty() {
            count += 1;
            bytes = bytes.saturating_add(h.slots.size);
        } else if h.slots.has_retired() {
            retired = true;
        }
    }
    UPLOAD_EMPTY_COUNT.store(count, Ordering::Relaxed);
    UPLOAD_EMPTY_BYTES.store(bytes, Ordering::Relaxed);
    UPLOAD_HAS_RETIRED.store(retired, Ordering::Relaxed);
}

#[inline]
fn upload_refill_backed_off(kind: Kind, keep_upload: bool) -> bool {
    if !keep_upload || kind != Kind::Upload {
        return false;
    }
    let until = UPLOAD_REFILL_BACKOFF_US.load(Ordering::Relaxed);
    until != 0 && crate::host::now_us() < until
}

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
    /// Card memory the CPU maps (write-combined, `D3D12_HEAP_TYPE_GPU_UPLOAD`).
    GpuUpload = 4,
    /// Device-local scratch, decoded inputs and instance arrays held by RT lists (`XIAOHU_CARD_SPLIT=1`).
    Brief = 5,
}

const KIND_COUNT: usize = Kind::Brief as usize + 1;
const ALL_KINDS: [Kind; KIND_COUNT] = [
    Kind::Card,
    Kind::Upload,
    Kind::ReadBack,
    Kind::Shared,
    Kind::GpuUpload,
    Kind::Brief,
];

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Card => "card",
            Kind::Upload => "upload",
            Kind::ReadBack => "readback",
            Kind::Shared => "shared",
            Kind::GpuUpload => "gpu_upload",
            Kind::Brief => "brief",
        }
    }

    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if self.is_card_side() { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc }
    }

    #[inline]
    fn is_card_side(self) -> bool {
        matches!(self, Kind::Card | Kind::GpuUpload | Kind::Brief)
    }

    /// The priority of its heaps, and of a buffer made alone in place of a
    /// piece of one.
    #[inline]
    pub(crate) fn residency_priority(self) -> crate::residency::Priority {
        match self {
            Kind::Card | Kind::Brief => crate::residency::Priority::Critical,
            Kind::GpuUpload => crate::residency::Priority::Elevated,
            Kind::Upload | Kind::ReadBack | Kind::Shared => crate::residency::Priority::Low,
        }
    }

    #[inline]
    fn grow_kind(self) -> crate::alloc_bg::HeapGrowKind {
        match self {
            Kind::Card | Kind::Brief => crate::alloc_bg::HeapGrowKind::Card,
            Kind::Upload => crate::alloc_bg::HeapGrowKind::Upload,
            Kind::ReadBack => crate::alloc_bg::HeapGrowKind::ReadBack,
            Kind::Shared => crate::alloc_bg::HeapGrowKind::Shared,
            Kind::GpuUpload => crate::alloc_bg::HeapGrowKind::GpuUpload,
        }
    }
}

/// Whether standalone `XIAOHU_SHARED_BUF_POOL` mode is active (`XIAOHU_SHARED_BUF_POOL=1`
/// and `XIAOHU_BUF_COMMIT_POOL=0`). When both are on, `XIAOHU_BUF_COMMIT_POOL` wins unchanged.
#[inline]
pub(crate) fn shared_buf_pool_active() -> bool {
    !crate::perf_flags::buf_commit_pool() && crate::perf_flags::shared_buf_pool()
}

/// Rounds a `Host::shared_buffer` request to the 64 KiB placement step,
/// returning `None` if it exceeds [`MOST`] (`32 MiB`) and must fall back to
/// a committed resource.
#[inline]
fn shared_pool_slice_len(size: u64) -> Option<u64> {
    let len = size.max(1).checked_next_multiple_of(STEP)?;
    (len <= MOST).then_some(len)
}

/// Hysteresis active-pool usage percentage below which an idle spare heap
/// created under `XIAOHU_HEAP_GROW_AHEAD` is considered unneeded and released
/// after [`SPARE_IDLE`].
const HEAP_GROW_AHEAD_RELEASE_PCT: u64 = 50;
/// Bounded wait when foreground `take_inner` coalesces onto an actively
/// running background `CreateHeap` under `XIAOHU_HEAP_GROW_AHEAD`.
/// Card heaps average ~5 ms (`15 ms` cap); PC upload/readback heaps average
/// ~15-34 ms (`50 ms` cap).
const HEAP_GROW_AHEAD_COALESCE_WAIT_CARD: Duration = Duration::from_millis(15);
const HEAP_GROW_AHEAD_COALESCE_WAIT_PC: Duration = Duration::from_millis(50);
/// Sliding burst-detection window and hold duration for `XIAOHU_HEAP_GROW_AHEAD`:
/// `>= 2` grows or pregrown spare hits within `3 s` transiently raise the target
/// spare cap from `1` to `2` for `Card` (12 GB+ cards with `>= 1 GiB` free VRAM
/// headroom only) and `Upload` (`>= 4 GiB + 2 blocks` free RAM, Normal commit),
/// decaying back to `1` after `5 s` of quiet.
const HEAP_GROW_AHEAD_BURST_WINDOW: Duration = Duration::from_secs(3);
const HEAP_GROW_AHEAD_BURST_THRESHOLD: u8 = 2;
const HEAP_GROW_AHEAD_BURST_HOLD: Duration = Duration::from_secs(5);
const HEAP_GROW_AHEAD_MAX_BURST_SPARES: usize = 2;
/// Minimum DXGI local budget (`8.5 GiB`) required for speculative `Kind::Card`
/// grow-ahead when dedicated VRAM is unknown, keeping 6 GB and 8 GB cards at
/// `0 MiB` extra card memory.
const HEAP_GROW_AHEAD_CARD_BUDGET_MIN: u64 = 8_704 << 20;
/// Minimum DXGI VRAM free headroom (`1,024 MiB`) required before a 12 GB+ card
/// may transiently hold a 2nd `Kind::Card` spare during a burst.
const HEAP_GROW_AHEAD_CARD_BURST_RESERVE: u64 = 1 << 30;

#[inline]
fn grow_ahead_coalesce_wait(kind: Kind) -> Duration {
    if kind.is_card_side() {
        HEAP_GROW_AHEAD_COALESCE_WAIT_CARD
    } else {
        HEAP_GROW_AHEAD_COALESCE_WAIT_PC
    }
}

/// Pure policy check: whether `kind` participates in background prewarm,
/// proactive refill, and headroom-gated single-spare retention.
#[inline]
fn bg_refill_enabled_for(
    kind: Kind,
    alloc_off_frame: bool,
    buf_commit_pool: bool,
    shared_buf_pool: bool,
) -> bool {
    match kind {
        Kind::Card => alloc_off_frame || buf_commit_pool,
        Kind::Upload => alloc_off_frame,
        Kind::ReadBack => alloc_off_frame,
        Kind::Shared => buf_commit_pool || shared_buf_pool,
        Kind::GpuUpload => buf_commit_pool,
        Kind::Brief => false,
    }
}

/// Pure policy check extending [`bg_refill_enabled_for`] with standalone
/// `XIAOHU_HEAP_GROW_AHEAD` (`Card`, `Upload`, `ReadBack` even when
/// `XIAOHU_ALLOC_OFF_FRAME` is off, e.g. under `XIAOHU_SIMULATE_VRAM_MB=8192`).
#[inline]
fn bg_refill_enabled_with_grow_ahead(
    kind: Kind,
    alloc_off_frame: bool,
    buf_commit_pool: bool,
    shared_buf_pool: bool,
    heap_grow_ahead: bool,
) -> bool {
    if heap_grow_ahead && matches!(kind, Kind::Card | Kind::Upload | Kind::ReadBack) {
        return true;
    }
    bg_refill_enabled_for(kind, alloc_off_frame, buf_commit_pool, shared_buf_pool)
}

/// Low-water threshold below which a background refill is triggered.
/// Standalone `XIAOHU_SHARED_BUF_POOL` uses half a block (`16 MiB`) so one
/// `32 MiB` heap stays idle at startup and steady state while refilling well
/// ahead of exhaustion.
#[inline]
fn refill_low_water(
    kind: Kind,
    block_size: u64,
    buf_commit_pool: bool,
    shared_buf_pool: bool,
) -> u64 {
    if kind == Kind::Shared && shared_buf_pool && !buf_commit_pool {
        (block_size / 2).max(STEP)
    } else {
        block_size
    }
}

/// What `XIAOHU_ALLOC_OFF_FRAME` says for one kind. It is off below 10 GB of
/// card memory because the heaps it holds ahead take card memory; an upload
/// heap takes none, and `XIAOHU_UPLOAD_HEAP_AHEAD` (`upload_ahead`) has that
/// kind made ahead on such cards too.
const fn off_frame_with(kind: Kind, alloc_off_frame: bool, upload_ahead: bool) -> bool {
    alloc_off_frame || (upload_ahead && matches!(kind, Kind::Upload))
}

/// [`off_frame_with`] under the active startup switches.
fn off_frame_for(kind: Kind) -> bool {
    off_frame_with(kind, crate::perf_flags::alloc_off_frame(), crate::perf_flags::upload_heap_ahead())
}

/// Whether `alloc_bg::enqueue_heap_refill` may accept `kind_idx` under the
/// active startup switches.
#[inline]
pub(crate) fn bg_refill_allowed(kind_idx: usize) -> bool {
    kind_from_index(kind_idx).is_some_and(|kind| {
        bg_refill_enabled_with_grow_ahead(
            kind,
            off_frame_for(kind),
            crate::perf_flags::buf_commit_pool(),
            crate::perf_flags::shared_buf_pool(),
            crate::perf_flags::heap_grow_ahead(),
        )
    })
}

/// A returned piece waiting for its retiring submission (`until`) to finish
/// before it may be handed out again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RetiredPiece {
    at: u64,
    len: u64,
    until: u64,
}

/// Pure free-block allocator for one heap of `size` bytes.
///
/// Tracks:
/// - `free`: coalesced free pieces (`offset -> len`), none touching another.
/// - `fresh_from`: monotonic high-water mark; bytes in `[fresh_from, size)`
///   have never been handed out since the heap was created (so D3D12's initial
///   zeros still hold there). Any allocation with `at >= fresh_from` is fresh
///   (guaranteed zeroed); any allocation with `at < fresh_from` is reused and
///   may contain previous-tenant bytes.
/// - `retired`: pieces whose retiring submission has not yet finished; they
///   are not counted in `free_bytes` and cannot be allocated or allow the heap
///   to become `empty()` until `reclaim(finished)` reaches `until`.
struct HeapSlots {
    size: u64,
    free: BTreeMap<u64, u64>,
    free_bytes: u64,
    fresh_from: u64,
    retired: Vec<RetiredPiece>,
    /// Coalesced returned slices awaiting off-frame zeroing before reuse
    /// (standalone `XIAOHU_SHARED_BUF_POOL`). Never handed out until scrubbed.
    dirty: BTreeMap<u64, u64>,
    dirty_bytes: u64,
    /// Bytes currently checked out by a background worker for off-frame zeroing.
    scrubbing_bytes: u64,
    /// Bytes that could not be scrubbed (e.g. device lost) and are withheld from
    /// `free` so unzeroed memory is never handed out.
    unusable_bytes: u64,
}

impl HeapSlots {
    fn new(size: u64) -> Self {
        let mut free = BTreeMap::new();
        if size > 0 {
            free.insert(0, size);
        }
        Self {
            size,
            free,
            free_bytes: size,
            fresh_from: 0,
            retired: Vec::new(),
            dirty: BTreeMap::new(),
            dirty_bytes: 0,
            scrubbing_bytes: 0,
            unusable_bytes: 0,
        }
    }

    /// True iff no live buffers, no retired in-flight pieces, and no active
    /// background scrubber reference this heap.
    fn empty(&self) -> bool {
        self.free_bytes + self.dirty_bytes + self.unusable_bytes == self.size
    }

    fn has_retired(&self) -> bool {
        !self.retired.is_empty()
    }

    fn has_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    fn has_unusable(&self) -> bool {
        self.unusable_bytes > 0
    }

    /// Moves pieces whose retiring submission has finished (`until <= finished`)
    /// back onto `free` (when `to_dirty == false`) or `dirty` (when `to_dirty == true`),
    /// coalescing adjacent ranges. Returns `true` if any piece was reclaimed.
    fn reclaim_to(&mut self, finished: u64, to_dirty: bool) -> bool {
        if self.retired.is_empty() {
            return false;
        }
        let mut reclaimed = false;
        let mut i = 0;
        while i < self.retired.len() {
            if self.retired[i].until <= finished {
                let piece = self.retired.swap_remove(i);
                if to_dirty {
                    self.give_dirty(piece.at, piece.len);
                } else {
                    self.give(piece.at, piece.len);
                }
                reclaimed = true;
            } else {
                i += 1;
            }
        }
        reclaimed
    }

    /// Moves pieces whose retiring submission has finished (`until <= finished`)
    /// back onto the free list, coalescing adjacent ranges.
    #[cfg(test)]
    fn reclaim(&mut self, finished: u64) {
        let _ = self.reclaim_to(finished, false);
    }

    fn find_fit(&self, len: u64) -> Option<(u64, u64)> {
        self.free.iter().find(|&(_, &n)| n >= len).map(|(&at, &n)| (at, n))
    }

    /// Largest single contiguous free slice in this heap (`0` when full).
    fn max_free_run(&self) -> u64 {
        self.free.values().copied().max().unwrap_or(0)
    }

    /// Finds a free sub-range starting at or above `self.fresh_from` of at least
    /// `len` bytes, even when the untouched tail was coalesced with a reused
    /// free range below `self.fresh_from`. Returns `(entry_at, entry_n, cut_at)`.
    fn find_fresh_fit(&self, len: u64) -> Option<(u64, u64, u64)> {
        if let Some((&at, &n)) = self.free.range(..=self.fresh_from).next_back()
            && let Some(end) = at.checked_add(n)
            && end > self.fresh_from
        {
            let cut_at = self.fresh_from;
            if end - cut_at >= len {
                return Some((at, n, cut_at));
            }
        }
        self.free
            .range(self.fresh_from..)
            .find(|&(_, &n)| n >= len)
            .map(|(&at, &n)| (at, n, at))
    }

    /// Cuts `len` bytes at `at` (which must be an existing free entry of length `n >= len`).
    /// Returns `fresh = true` iff `[at, at + len)` has never been allocated before.
    fn cut(&mut self, at: u64, n: u64, len: u64) -> bool {
        self.cut_at(at, n, at, len)
    }

    /// Cuts `len` bytes at `cut_at` inside existing free entry `(entry_at, entry_n)`.
    /// Preserves any free prefix `[entry_at, cut_at)` and suffix `[cut_at + len, entry_at + entry_n)`.
    /// Returns `fresh = true` iff `cut_at >= self.fresh_from`.
    fn cut_at(&mut self, entry_at: u64, entry_n: u64, cut_at: u64, len: u64) -> bool {
        debug_assert!(cut_at >= entry_at && cut_at + len <= entry_at + entry_n);
        self.free.remove(&entry_at);
        if cut_at > entry_at {
            self.free.insert(entry_at, cut_at - entry_at);
        }
        let end = cut_at + len;
        let entry_end = entry_at + entry_n;
        if entry_end > end {
            self.free.insert(end, entry_end - end);
        }
        self.free_bytes -= len;
        let fresh = cut_at >= self.fresh_from;
        self.fresh_from = self.fresh_from.max(end);
        fresh
    }

    /// First-fit allocation of `len` bytes: returns `(offset, fresh)`.
    #[cfg(test)]
    fn take(&mut self, len: u64, finished: u64) -> Option<(u64, bool)> {
        self.reclaim(finished);
        let (at, n) = self.find_fit(len)?;
        let fresh = self.cut(at, n, len);
        Some((at, fresh))
    }

    /// Returns `[at, at + len)` immediately to the free list (coalescing neighbors).
    fn give(&mut self, mut at: u64, mut len: u64) {
        self.free_bytes += len;
        if let Some((&before, &n)) = self.free.range(..at).next_back()
            && before + n == at
        {
            self.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = self.free.get(&(at + len)) {
            self.free.remove(&(at + len));
            len += n;
        }
        self.free.insert(at, len);
    }

    /// Returns `[at, at + len)` immediately to the dirty queue (coalescing
    /// neighbors) so a background worker zeroes it before it enters `free`.
    fn give_dirty(&mut self, mut at: u64, mut len: u64) {
        self.dirty_bytes += len;
        if let Some((&before, &n)) = self.dirty.range(..at).next_back()
            && before + n == at
        {
            self.dirty.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = self.dirty.get(&(at + len)) {
            self.dirty.remove(&(at + len));
            len += n;
        }
        self.dirty.insert(at, len);
    }

    /// Returns `[at, at + len)` once submission `until` has finished (`until <= finished`).
    fn retire(&mut self, at: u64, len: u64, until: u64, finished: u64) {
        if until <= finished {
            self.give(at, len);
        } else {
            self.retired.push(RetiredPiece { at, len, until });
        }
    }

    /// Returns `[at, at + len)` to the dirty queue once submission `until` has finished.
    fn retire_dirty(&mut self, at: u64, len: u64, until: u64, finished: u64) {
        if until <= finished {
            self.give_dirty(at, len);
        } else {
            self.retired.push(RetiredPiece { at, len, until });
        }
    }

    /// Checks out up to `max_chunk` bytes of the lowest coalesced dirty range
    /// for off-frame zeroing. While checked out (`scrubbing_bytes > 0`), the
    /// heap cannot be considered `empty()` and cannot be released.
    fn take_dirty_range(&mut self, max_chunk: u64) -> Option<(u64, u64)> {
        let (&at, &len) = self.dirty.iter().next()?;
        self.dirty.remove(&at);
        let take = if max_chunk > 0 && len > max_chunk {
            self.dirty.insert(at + max_chunk, len - max_chunk);
            max_chunk
        } else {
            len
        };
        self.dirty_bytes -= take;
        self.scrubbing_bytes += take;
        Some((at, take))
    }

    /// Completes an off-frame zeroing pass for `[at, at + len)`: returns the
    /// range to `free` iff zeroing succeeded, else withholds it permanently in
    /// `unusable_bytes` so unzeroed memory is never handed out.
    fn finish_scrub(&mut self, at: u64, len: u64, ok: bool) {
        self.scrubbing_bytes -= len;
        if ok {
            self.give(at, len);
        } else {
            self.unusable_bytes += len;
        }
    }
}

struct Heap<T = ID3D12Heap> {
    heap: T,
    slots: HeapSlots,
    /// When this heap became completely empty (`None` while any piece is taken).
    empty_since: Option<Instant>,
    /// True when pre-created on `alloc_bg` and not yet cut by a foreground allocation.
    pregrown: bool,
}

impl<T> Heap<T> {
    fn empty(&self) -> bool {
        self.slots.empty()
    }
}

/// Give memory pressure time to ease before another 128 MiB allocation.
const HEAP_RETRY_DELAY: Duration = Duration::from_secs(1);

enum HeapCreation {
    Ready(u64),
    Cooling(u64, Instant),
    Retrying(u64),
    Refused,
}

#[derive(Debug, PartialEq, Eq)]
enum CreationNotice {
    OutOfMemory,
    Refused,
}

impl HeapCreation {
    /// Open one retry after the cooldown. The caller holds the pool lock.
    fn begin(&mut self, now: impl FnOnce() -> Instant) -> Option<u64> {
        match *self {
            Self::Ready(epoch) => Some(epoch),
            Self::Cooling(epoch, until) if now() >= until => {
                *self = Self::Retrying(epoch);
                Some(epoch)
            }
            _ => None,
        }
    }

    fn failed(
        &mut self,
        attempt: u64,
        error: Option<HRESULT>,
        now: impl FnOnce() -> Instant,
    ) -> Option<CreationNotice> {
        if matches!(self, Self::Refused) {
            return None;
        }
        if error != Some(HRESULT(crate::object::E_OUTOFMEMORY)) {
            *self = Self::Refused;
            return Some(CreationNotice::Refused);
        }
        let notice = match *self {
            Self::Ready(epoch) if epoch == attempt => Some(CreationNotice::OutOfMemory),
            Self::Retrying(epoch) if epoch == attempt => None,
            _ => return None,
        };
        // A new epoch leaves outstanding allocations unable to move the
        // deadline or reopen creation, whichever order they finish in.
        *self = Self::Cooling(attempt.wrapping_add(1), now() + HEAP_RETRY_DELAY);
        notice
    }

    /// The heap `attempt` was opened for is not made after all: its caller
    /// looks again for room first. A retry it opened is due again at once;
    /// left standing, no heap of the kind would be asked for again.
    fn handed_back(&mut self, attempt: u64, now: impl FnOnce() -> Instant) {
        if matches!(*self, Self::Retrying(epoch) if epoch == attempt) {
            *self = Self::Cooling(attempt, now());
        }
    }

    fn succeeded(&mut self, attempt: u64) -> bool {
        if matches!(*self, Self::Retrying(epoch) if epoch == attempt) {
            *self = Self::Ready(attempt);
            true
        } else {
            false
        }
    }
}

struct Pool<T = ID3D12Heap> {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap<T>>>,
    creation: HeapCreation,
    /// True while a background heap refill is queued or running for this kind.
    refill_in_flight: bool,
    /// True only while `refill_from_bg` is actively inside `CreateHeap` (not
    /// merely queued behind other `alloc_bg` work), so foreground coalescing
    /// never stalls on a busy background worker queue.
    refill_running: bool,
    /// True while a background dirty-slice zeroing pass is queued or running.
    scrub_in_flight: bool,
    /// Sliding 2-bucket high-water window of recent allocation request sizes.
    recent_req_cur: u64,
    recent_req_prev: u64,
    recent_req_count: u32,
    /// Burst tracking for `XIAOHU_HEAP_GROW_AHEAD` (only mutated when on).
    burst_grows: u8,
    burst_window_start: Option<Instant>,
    burst_until: Option<Instant>,
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Pool {}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
enum HeapRequest<T> {
    /// The heap, its number, the offset, and whether the piece was never handed out before.
    Existing(T, usize, u64, bool),
    Grow(u64),
}

impl<T> Pool<T> {
    const fn new() -> Self {
        Self {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            refill_in_flight: false,
            refill_running: false,
            scrub_in_flight: false,
            recent_req_cur: 0,
            recent_req_prev: 0,
            recent_req_count: 0,
            burst_grows: 0,
            burst_window_start: None,
            burst_until: None,
        }
    }
}

impl<T: Clone> Pool<T> {
    fn note_request(&mut self, len: u64) {
        if len > self.recent_req_cur {
            self.recent_req_cur = len;
        }
        self.recent_req_count = self.recent_req_count.saturating_add(1);
        if self.recent_req_count >= RECENT_REQ_WINDOW {
            self.recent_req_prev = self.recent_req_cur;
            self.recent_req_cur = 0;
            self.recent_req_count = 0;
        }
    }

    fn largest_recent_request(&self) -> u64 {
        self.recent_req_cur.max(self.recent_req_prev)
    }

    fn max_free_run(&self) -> u64 {
        self.heaps
            .iter()
            .flatten()
            .map(|h| h.slots.max_free_run())
            .max()
            .unwrap_or(0)
    }

    /// Target contiguous free run required when `XIAOHU_ALLOC_OFF_FRAME=1`:
    /// twice the largest recent request size (at least one `STEP`, capped at
    /// `block_size`) so a single fresh empty block satisfies it while a
    /// fragmented pool whose largest contiguous run cannot absorb upcoming
    /// requests triggers a background refill even when summed free bytes look high.
    fn refill_target_run(&self, block_size: u64) -> u64 {
        self.largest_recent_request()
            .saturating_mul(2)
            .max(STEP)
            .min(block_size)
    }

    fn total_free_bytes(&self) -> u64 {
        self.heaps
            .iter()
            .flatten()
            .map(|h| h.slots.free_bytes)
            .fold(0u64, u64::saturating_add)
    }

    fn total_reclaimable_bytes(&self) -> u64 {
        self.heaps
            .iter()
            .flatten()
            .map(|h| h.slots.dirty_bytes.saturating_add(h.slots.scrubbing_bytes))
            .fold(0u64, u64::saturating_add)
    }

    fn available_for_refill(&self, kind: Kind, buf_commit_pool: bool, shared_buf_pool: bool) -> u64 {
        if kind == Kind::Shared && shared_buf_pool && !buf_commit_pool {
            self.total_free_bytes().saturating_add(self.total_reclaimable_bytes())
        } else {
            self.total_free_bytes()
        }
    }

    fn has_dirty(&self) -> bool {
        self.heaps.iter().flatten().any(|h| h.slots.has_dirty())
    }

    fn below_refill_water(
        &self,
        kind: Kind,
        block_size: u64,
        alloc_off_frame: bool,
        buf_commit_pool: bool,
        shared_buf_pool: bool,
    ) -> bool {
        if alloc_off_frame && !(kind == Kind::Shared && shared_buf_pool && !buf_commit_pool) {
            let parts = parts_of(kind);
            // Not beside `XIAOHU_HEAP_GROW_AHEAD`: it lets spares go that the
            // heaps in use have room for, and these would be made again at once.
            if parts > 1
                && !crate::perf_flags::heap_grow_ahead()
                && parts_short(self.empty_heap_count(), parts)
                && crate::host::now_us() >= PARTS_REFUSED_US[kind as usize].load(Ordering::Relaxed)
            {
                return true;
            }
            self.max_free_run() < self.refill_target_run(block_size)
        } else {
            self.available_for_refill(kind, buf_commit_pool, shared_buf_pool)
                < refill_low_water(kind, block_size, buf_commit_pool, shared_buf_pool)
        }
    }

    /// The empty heaps, for [`crate::upload_keep`].
    fn empties(&self, now: Instant) -> Vec<crate::upload_keep::Empty> {
        self.heaps
            .iter()
            .enumerate()
            .filter_map(|(number, h)| {
                let h = h.as_ref().filter(|h| h.empty())?;
                let idle = h.empty_since.map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                Some(crate::upload_keep::Empty { number, size: h.slots.size, idle })
            })
            .collect()
    }

    fn take_numbers(&mut self, numbers: &[usize]) -> Vec<Heap<T>> {
        numbers.iter().filter_map(|&i| self.heaps.get_mut(i)?.take()).collect()
    }

    fn empty_heap_count(&self) -> usize {
        self.heaps.iter().flatten().filter(|h| h.empty()).count()
    }

    /// `(used_bytes, total_bytes)` summed across all non-empty (actively used)
    /// heaps in this pool.
    fn active_usage_bytes(&self) -> (u64, u64) {
        let mut used = 0u64;
        let mut total = 0u64;
        for h in self.heaps.iter().flatten() {
            if h.empty() {
                continue;
            }
            let sz = h.slots.size;
            let u = sz.saturating_sub(h.slots.free_bytes);
            used = used.saturating_add(u);
            total = total.saturating_add(sz);
        }
        (used, total)
    }

    fn non_empty_max_free_run(&self) -> u64 {
        self.heaps
            .iter()
            .flatten()
            .filter(|h| !h.empty())
            .map(|h| h.slots.max_free_run())
            .max()
            .unwrap_or(0)
    }

    fn usage_above_watermark(&self, watermark_pct: u64) -> bool {
        if watermark_pct == 0 {
            return false;
        }
        let (used, total) = self.active_usage_bytes();
        total > 0 && u128::from(used) * 100 >= u128::from(total) * u128::from(watermark_pct)
    }

    fn note_grow_ahead_activity(&mut self, now: Instant) {
        let in_window = self
            .burst_window_start
            .is_some_and(|start| now.saturating_duration_since(start) <= HEAP_GROW_AHEAD_BURST_WINDOW);
        if in_window {
            self.burst_grows = self.burst_grows.saturating_add(1);
        } else {
            self.burst_window_start = Some(now);
            self.burst_grows = 1;
        }
        if self.burst_grows >= HEAP_GROW_AHEAD_BURST_THRESHOLD {
            self.burst_until = Some(now + HEAP_GROW_AHEAD_BURST_HOLD);
        }
    }

    fn in_grow_ahead_burst(&self, now: Instant) -> bool {
        self.burst_until.is_some_and(|until| now < until)
    }

    fn grow_ahead_target_spares(&self, kind: Kind, now: Instant) -> usize {
        if matches!(kind, Kind::Card | Kind::Upload) && self.in_grow_ahead_burst(now) {
            HEAP_GROW_AHEAD_MAX_BURST_SPARES
        } else {
            1
        }
    }

    /// Watermark trigger for `XIAOHU_HEAP_GROW_AHEAD`:
    /// - Caps pre-growth at `target_spares` (`1` steady state, `2` during a burst).
    /// - Never speculatively pre-grows an unused pool (`heaps` all empty/none).
    /// - Triggers once active heap usage crosses `watermark_pct` (default 75%)
    ///   OR `non_empty_max_free_run` drops below `refill_target_run(block_size)`.
    fn below_grow_ahead_water_for(
        &self,
        block_size: u64,
        watermark_pct: u64,
        target_spares: usize,
    ) -> bool {
        if watermark_pct == 0 || target_spares == 0 || self.empty_heap_count() >= target_spares {
            return false;
        }
        let has_active = self.heaps.iter().flatten().any(|h| !h.empty());
        if !has_active {
            return false;
        }
        self.usage_above_watermark(watermark_pct)
            || self.non_empty_max_free_run() < self.refill_target_run(block_size)
    }

    #[cfg(test)]
    fn below_grow_ahead_water(&self, block_size: u64, watermark_pct: u64) -> bool {
        self.below_grow_ahead_water_for(block_size, watermark_pct, 1)
    }

    /// Whether an idle empty spare heap in this pool is no longer needed under
    /// `XIAOHU_HEAP_GROW_AHEAD`: either no active heaps remain, or active usage
    /// has dropped below [`HEAP_GROW_AHEAD_RELEASE_PCT`] (50%) with a contiguous
    /// free run large enough for recent requests.
    fn spare_unneeded_when_idle(&self, block_size: u64) -> bool {
        let (_, total) = self.active_usage_bytes();
        if total == 0 {
            return true;
        }
        !self.usage_above_watermark(HEAP_GROW_AHEAD_RELEASE_PCT)
            && self.non_empty_max_free_run() >= self.refill_target_run(block_size)
    }

    #[allow(clippy::too_many_arguments)]
    fn below_refill_water_with_grow_ahead_cap(
        &self,
        kind: Kind,
        block_size: u64,
        alloc_off_frame: bool,
        buf_commit_pool: bool,
        shared_buf_pool: bool,
        grow_ahead_pct: u64,
        target_spares: usize,
    ) -> bool {
        if grow_ahead_pct > 0 && matches!(kind, Kind::Card | Kind::Upload | Kind::ReadBack) {
            if self.below_grow_ahead_water_for(block_size, grow_ahead_pct, target_spares) {
                return true;
            }
            if !bg_refill_enabled_for(kind, alloc_off_frame, buf_commit_pool, shared_buf_pool) {
                return false;
            }
        }
        self.below_refill_water(kind, block_size, alloc_off_frame, buf_commit_pool, shared_buf_pool)
    }

    fn needs_refill(
        &self,
        kind: Kind,
        block_size: u64,
        alloc_off_frame: bool,
        buf_commit_pool: bool,
        shared_buf_pool: bool,
    ) -> bool {
        self.needs_refill_with_grow_ahead_cap(
            kind,
            block_size,
            alloc_off_frame,
            buf_commit_pool,
            shared_buf_pool,
            0,
            1,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn needs_refill_with_grow_ahead(
        &self,
        kind: Kind,
        block_size: u64,
        alloc_off_frame: bool,
        buf_commit_pool: bool,
        shared_buf_pool: bool,
        grow_ahead_pct: u64,
    ) -> bool {
        self.needs_refill_with_grow_ahead_cap(
            kind,
            block_size,
            alloc_off_frame,
            buf_commit_pool,
            shared_buf_pool,
            grow_ahead_pct,
            1,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn needs_refill_with_grow_ahead_cap(
        &self,
        kind: Kind,
        block_size: u64,
        alloc_off_frame: bool,
        buf_commit_pool: bool,
        shared_buf_pool: bool,
        grow_ahead_pct: u64,
        target_spares: usize,
    ) -> bool {
        bg_refill_enabled_with_grow_ahead(
            kind,
            alloc_off_frame,
            buf_commit_pool,
            shared_buf_pool,
            grow_ahead_pct > 0,
        ) && !self.refill_in_flight
            && matches!(self.creation, HeapCreation::Ready(_))
            && self.below_refill_water_with_grow_ahead_cap(
                kind,
                block_size,
                alloc_off_frame,
                buf_commit_pool,
                shared_buf_pool,
                grow_ahead_pct,
                target_spares,
            )
    }

    fn install_empty(&mut self, heap: T, heap_size: u64, now: Instant) -> usize {
        let made = Heap {
            heap,
            slots: HeapSlots::new(heap_size),
            empty_since: Some(now),
            pregrown: true,
        };
        match self.heaps.iter().position(Option::is_none) {
            Some(i) => {
                self.heaps[i] = Some(made);
                i
            }
            None => {
                self.heaps.push(Some(made));
                self.heaps.len() - 1
            }
        }
    }

    fn reclaim_retired_to(&mut self, to_dirty: bool) -> bool {
        let mut finished = None;
        let mut any = false;
        for h in self.heaps.iter_mut().flatten() {
            if h.slots.has_retired() {
                let done = *finished.get_or_insert_with(crate::host::finished);
                if h.slots.reclaim_to(done, to_dirty) {
                    any = true;
                    // Its last piece came back here and not in `put_back` (Intel cards): without
                    // the time no sweep would ever let the heap go.
                    if h.empty() && h.empty_since.is_none() {
                        h.empty_since = Some(Instant::now());
                    }
                }
            }
        }
        any
    }

    fn reclaim_retired(&mut self) {
        let _ = self.reclaim_retired_to(false);
    }

    fn take_empty_heaps(&mut self, safe_retire: bool, finished: u64, to_dirty: bool) -> Vec<Heap<T>> {
        let mut out = Vec::new();
        for slot in &mut self.heaps {
            if safe_retire
                && let Some(h) = slot.as_mut()
                && h.slots.has_retired()
            {
                let _ = h.slots.reclaim_to(finished, to_dirty);
            }
            if slot.as_ref().is_some_and(Heap::empty)
                && let Some(h) = slot.take()
            {
                out.push(h);
            }
        }
        out
    }

    /// Take an existing fit (pieces whose retiring submission finished are
    /// reclaimed first) before consulting the growth cooldown.
    fn request_with_reclaim(
        &mut self,
        len: u64,
        to_dirty: bool,
        now: impl FnOnce() -> Instant,
    ) -> (Option<HeapRequest<T>>, bool) {
        self.note_request(len);
        let reclaimed = self.reclaim_retired_to(to_dirty);
        let fullest = self
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (at, n) = h.slots.find_fit(len)?;
                Some((h.slots.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = self.heaps[i].as_mut()
        {
            let fresh = h.slots.cut(at, n, len);
            h.empty_since = None;
            let hit_pregrown = std::mem::take(&mut h.pregrown);
            let out = HeapRequest::Existing(h.heap.clone(), i, at, fresh);
            if hit_pregrown {
                note_grow_ahead_spare_hit();
                if crate::perf_flags::heap_grow_ahead() {
                    self.note_grow_ahead_activity(Instant::now());
                }
            }
            return (Some(out), reclaimed);
        }
        (self.creation.begin(now).map(HeapRequest::Grow), reclaimed)
    }

    #[cfg(test)]
    fn request(&mut self, len: u64, now: impl FnOnce() -> Instant) -> Option<HeapRequest<T>> {
        self.request_with_reclaim(len, false, now).0
    }

    /// Non-blocking take: returns an existing clean fit from `free`, or `None`
    /// without ever requesting a synchronous `Grow` on the caller thread.
    fn request_existing_only(&mut self, len: u64, to_dirty: bool) -> (Option<(T, usize, u64, bool)>, bool) {
        self.note_request(len);
        let reclaimed = self.reclaim_retired_to(to_dirty);
        let fullest = self
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (at, n) = h.slots.find_fit(len)?;
                Some((h.slots.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = self.heaps[i].as_mut()
        {
            let fresh = h.slots.cut(at, n, len);
            h.empty_since = None;
            let hit_pregrown = std::mem::take(&mut h.pregrown);
            let out = (h.heap.clone(), i, at, fresh);
            if hit_pregrown {
                note_grow_ahead_spare_hit();
                if crate::perf_flags::heap_grow_ahead() {
                    self.note_grow_ahead_activity(Instant::now());
                }
            }
            return (Some(out), reclaimed);
        }
        (None, reclaimed)
    }

    /// Take a never-previously-allocated (guaranteed D3D12-zeroed) slice from an
    /// existing heap. Only requests a new heap if the pool has less than `len`
    /// total free bytes so reused pools never waste extra VRAM.
    fn request_fresh(&mut self, len: u64, now: impl FnOnce() -> Instant) -> Option<HeapRequest<T>> {
        self.note_request(len);
        self.reclaim_retired();
        let fullest = self
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (entry_at, entry_n, cut_at) = h.slots.find_fresh_fit(len)?;
                Some((h.slots.free_bytes, i, entry_at, entry_n, cut_at))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, entry_at, entry_n, cut_at)) = fullest
            && let Some(h) = self.heaps[i].as_mut()
        {
            let fresh = h.slots.cut_at(entry_at, entry_n, cut_at, len);
            debug_assert!(fresh);
            h.empty_since = None;
            let hit_pregrown = std::mem::take(&mut h.pregrown);
            let out = HeapRequest::Existing(h.heap.clone(), i, cut_at, true);
            if hit_pregrown {
                note_grow_ahead_spare_hit();
                if crate::perf_flags::heap_grow_ahead() {
                    self.note_grow_ahead_activity(Instant::now());
                }
            }
            return Some(out);
        }
        if self.total_free_bytes() < len {
            self.creation.begin(now).map(HeapRequest::Grow)
        } else {
            None
        }
    }
}

static POOLS: Mutex<[Pool; KIND_COUNT]> = Mutex::new([const { Pool::new() }; KIND_COUNT]);
/// Notified whenever a background heap refill clears `refill_in_flight` so
/// foreground coalescing waiters (`XIAOHU_HEAP_GROW_AHEAD`) wake promptly.
static REFILL_DONE: Condvar = Condvar::new();

/// `XIAOHU_HEAP_MAKE_COALESCE` (alias `VICTORY_HEAP_MAKE_COALESCE`, default OFF
/// for every kind until a run has shown the gain): threads that want a heap of
/// the same kind at once wait for one that makes it ([`MakerGate`]) instead of
/// each making its own. Never holds up the `alloc_bg` workers and leaves
/// `upload_keep` and `XIAOHU_HEAP_GROW_AHEAD` alone.
///
/// Why: in twelve bursts of 4 to 12 upload heaps wanted by as many threads at
/// once, in the first frames of a world, one came back after another, 10 to
/// 100 ms apart, the last after 0.07 to 0.97 s, and most lay empty a few seconds
/// later: a thread wanted a part of one.
fn heap_make_coalesce() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either(
            "XIAOHU_HEAP_MAKE_COALESCE",
            "VICTORY_HEAP_MAKE_COALESCE",
        );
        if on {
            tracing::info!(
                "placed buffer heaps: one thread makes a heap, the others that want one wait for it \
                 (XIAOHU_HEAP_MAKE_COALESCE): on"
            );
        }
        on
    })
}

/// The makings of heaps that others may wait for, of one kind.
///
/// **The rule.** A thread that finds no room takes `len` of what a making that
/// runs will leave over, and waits for that one making only, once. If none has
/// that much left it makes a heap itself, beside those that run, and others may
/// wait for that. After its one wait it takes its part, or, where that is gone
/// or the making failed, makes its own.
///
/// So twelve threads that want a quarter of a heap each make three. No thread
/// waits for a turn, for a clock or for another waiter: only for a making the
/// system had in hand before this thread's own would have been asked for.
struct MakerState {
    /// Number and room not spoken for yet, the oldest first.
    running: Vec<(u64, u64)>,
    last_number: u64,
    #[cfg(test)]
    waiters: usize,
}

impl MakerState {
    /// Speaks for `len` of the room a making will leave: that making's number.
    fn join(&mut self, len: u64) -> Option<u64> {
        let (number, left) = self.running.iter_mut().find(|making| making.1 >= len)?;
        *left -= len;
        Some(*number)
    }

    fn runs(&self, number: u64) -> bool {
        self.running.iter().any(|making| making.0 == number)
    }
}

/// [`MakerState`] and who waits. Lock order is strictly `MakerGate::state ->
/// POOLS`.
struct MakerGate {
    state: Mutex<MakerState>,
    ended: Condvar,
    #[cfg(test)]
    waiters_changed: Condvar,
}

impl MakerGate {
    const fn new() -> Self {
        Self {
            state: Mutex::new(MakerState {
                running: Vec::new(),
                last_number: 0,
                #[cfg(test)]
                waiters: 0,
            }),
            ended: Condvar::new(),
            #[cfg(test)]
            waiters_changed: Condvar::new(),
        }
    }

    /// The caller, who holds `state`, makes a heap that leaves `room` for others.
    fn begin(&self, state: &mut MakerState, room: u64) -> Making<'_> {
        state.last_number += 1;
        state.running.push((state.last_number, room));
        Making { gate: self, number: state.last_number }
    }

    #[cfg(test)]
    fn wait_until_waiting(&self, count: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.waiters < count {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            state = self
                .waiters_changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}

/// A making others may wait for, until this is dropped, on unwind too.
struct Making<'a> {
    gate: &'a MakerGate,
    number: u64,
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        state.running.retain(|making| making.0 != self.number);
        drop(state);
        self.gate.ended.notify_all();
    }
}

static MAKER_GATES: [MakerGate; KIND_COUNT] = [const { MakerGate::new() }; KIND_COUNT];

/// Whether others may wait for a heap this thread makes. Not for a thread below
/// normal priority (the texture workers): on a full processor it stands for as
/// long as anything above it runs, and the recorders and the present with it.
fn may_be_waited_for() -> bool {
    crate::ceiling::priority() >= 0
}

/// `make`, for which a retry behind a shortage may have been opened
/// ([`HeapCreation::begin`]); where it unwinds, `hand_back` hands that back.
/// Else the kind stood in [`HeapCreation::Retrying`] for the rest of the run,
/// no heap was made any more and every buffer was one alone.
fn handed_back_on_unwind<R>(make: impl FnOnce() -> R, hand_back: impl FnMut()) -> R {
    struct OnUnwind<F: FnMut()>(F);
    impl<F: FnMut()> Drop for OnUnwind<F> {
        fn drop(&mut self) {
            (self.0)();
        }
    }
    let on_unwind = OnUnwind(hand_back);
    let made = make();
    std::mem::forget(on_unwind);
    made
}

/// Outcome of [`take_from_pool_maker`] when `XIAOHU_HEAP_MAKE_COALESCE=1`.
enum MakerTaken<T> {
    Existing(T, usize, u64, bool),
    Created(T, usize, u64, bool),
}

/// A part of `len` bytes by the rule of [`MakerState`], with no lock held while
/// `make_and_install` runs or this thread waits. `room`: what a heap made here
/// would leave for others; `None`: nobody is to wait for this thread. Behind a
/// shortage nobody waits either: one retries, the others get none, as without
/// the gate. Also how long the thread waited; its own making is not in it.
fn take_from_pool_maker<T, Guard>(
    len: u64,
    to_dirty: bool,
    mut lock_pool: impl FnMut() -> Guard,
    gate: &MakerGate,
    room: Option<u64>,
    mut on_pool_check: impl FnMut(&mut Pool<T>, bool, bool),
    make_and_install: impl FnOnce(u64) -> Option<(T, usize, u64, bool)>,
) -> (Option<MakerTaken<T>>, Duration)
where
    T: Clone,
    Guard: std::ops::DerefMut<Target = Pool<T>>,
{
    let mut waited = Duration::ZERO;
    let mut has_waited = false;
    let mut state = gate.state.lock().unwrap_or_else(|e| e.into_inner());
    let (attempt, making) = loop {
        let mut pool = lock_pool();
        let (existing, reclaimed) = pool.request_existing_only(len, to_dirty);
        if existing.is_some() || reclaimed {
            on_pool_check(&mut pool, existing.is_some(), reclaimed);
        }
        if let Some((heap, number, at, fresh)) = existing {
            return (Some(MakerTaken::Existing(heap, number, at, fresh)), waited);
        }
        let joined = if !has_waited && matches!(pool.creation, HeapCreation::Ready(_)) {
            state.join(len)
        } else {
            None
        };
        if let Some(number) = joined {
            drop(pool);
            has_waited = true;
            #[cfg(test)]
            {
                state.waiters += 1;
                gate.waiters_changed.notify_all();
            }
            let began = Instant::now();
            state = gate.ended.wait_while(state, |s| s.runs(number)).unwrap_or_else(|e| e.into_inner());
            waited = began.elapsed();
            #[cfg(test)]
            {
                state.waiters -= 1;
            }
            continue;
        }
        let Some(attempt) = pool.creation.begin(Instant::now) else {
            return (None, waited);
        };
        break (attempt, room.map(|room| gate.begin(&mut state, room)));
    };
    drop(state);
    let made = handed_back_on_unwind(
        || make_and_install(attempt),
        || lock_pool().creation.handed_back(attempt, Instant::now),
    );
    // The heap is in the pool, or is not coming.
    drop(making);
    (made.map(|(heap, number, at, fresh)| MakerTaken::Created(heap, number, at, fresh)), waited)
}

struct PoolGuard {
    pools: std::sync::MutexGuard<'static, [Pool; KIND_COUNT]>,
    kind: usize,
}

impl std::ops::Deref for PoolGuard {
    type Target = Pool;

    fn deref(&self) -> &Self::Target {
        &self.pools[self.kind]
    }
}

impl std::ops::DerefMut for PoolGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.pools[self.kind]
    }
}

/// Snapshot of card-memory pressure signals sampled outside `POOLS` to decide
/// whether `XIAOHU_HEAP_GROW_AHEAD` may pre-create or retain a card-side spare.
#[derive(Clone, Copy, Debug)]
struct CardPressureInput {
    snapshot: Option<crate::cardmem::Snapshot>,
    dedicated_vram_mb: Option<u64>,
    commit_pressure: crate::commit_pressure::CommitPressure,
    low_reserve_raw: bool,
    trim_pressure_raw: bool,
    pressure_level: u32,
    shared_or_commit_tight: bool,
    may_grow_ok: bool,
}

impl CardPressureInput {
    fn sample_for(heap_size: u64) -> Self {
        Self {
            snapshot: crate::cardmem::snapshot(),
            dedicated_vram_mb: crate::host::host_if_initialized()
                .and_then(|h| h.dedicated_vram_mb()),
            commit_pressure: crate::commit_pressure::current(),
            low_reserve_raw: crate::cardmem::low_reserve_raw(),
            trim_pressure_raw: crate::cardmem::trim_pressure_raw(),
            pressure_level: crate::cardmem::pressure_level(),
            shared_or_commit_tight: crate::cardmem::shared_or_commit_tight(),
            may_grow_ok: crate::cardmem::may_grow(heap_size),
        }
    }
}

/// Returns `true` only on cards with `>= 10 GB` dedicated VRAM
/// (`ALLOC_OFF_FRAME_MIN_VRAM_MB = 9,216 MiB`, respecting `XIAOHU_SIMULATE_VRAM_MB`),
/// or `>= 8.5 GiB` DXGI local budget when dedicated VRAM is unavailable.
/// Keeps 6 GB and 8 GB cards at `0 MiB` extra card memory from `XIAOHU_HEAP_GROW_AHEAD`.
#[inline]
fn card_grow_ahead_tier_ok(
    dedicated_vram_mb: Option<u64>,
    snapshot: Option<crate::cardmem::Snapshot>,
) -> bool {
    match dedicated_vram_mb {
        Some(mb) if mb > 0 => mb >= crate::perf_flags::ALLOC_OFF_FRAME_MIN_VRAM_MB,
        _ => snapshot.is_none_or(|s| {
            s.local.budget == 0 || s.local.budget >= HEAP_GROW_AHEAD_CARD_BUDGET_MIN
        }),
    }
}

/// Fast device-level check so 6 GB and 8 GB cards do not wake `alloc_bg` for
/// speculative `Kind::Card` refills when `XIAOHU_HEAP_GROW_AHEAD` is enabled.
#[inline]
fn card_grow_ahead_enabled_for_device() -> bool {
    let dedicated = crate::host::host_if_initialized().and_then(|h| h.dedicated_vram_mb());
    if let Some(mb) = dedicated.filter(|&mb| mb > 0) {
        return mb >= crate::perf_flags::ALLOC_OFF_FRAME_MIN_VRAM_MB;
    }
    true
}

/// Whether `XIAOHU_HEAP_GROW_AHEAD` (`on`) manages the spares of `kind`. Not
/// those of card memory where it makes none ahead (`card_ok` false, cards
/// under 10 GB): the usual rules keep their one spare there.
#[inline]
fn grow_ahead_manages_for(kind: Kind, on: bool, card_ok: bool) -> bool {
    on && match kind {
        Kind::Card => card_ok,
        Kind::Upload | Kind::ReadBack => true,
        Kind::Shared | Kind::GpuUpload | Kind::Brief => false,
    }
}

#[inline]
fn grow_ahead_manages(kind: Kind) -> bool {
    crate::perf_flags::heap_grow_ahead()
        && grow_ahead_manages_for(kind, true, kind != Kind::Card || card_grow_ahead_enabled_for_device())
}

/// Pure card-memory pressure gate for `XIAOHU_HEAP_GROW_AHEAD`:
/// never pre-grows a card-side spare heap on `< 10 GB`
/// cards (6 GB / 8 GB) or whenever card/commit memory is under pressure —
/// honouring `--card-budget` and `XIAOHU_SIMULATE_VRAM_MB=8192` even when
/// `XIAOHU_VRAM_WATERMARKS=0`.
fn card_grow_ahead_allowed(input: CardPressureInput, heap_size: u64) -> bool {
    if !card_grow_ahead_tier_ok(input.dedicated_vram_mb, input.snapshot)
        || input.commit_pressure != crate::commit_pressure::CommitPressure::Normal
        || input.trim_pressure_raw
        || input.low_reserve_raw
        || input.pressure_level > 0
        || input.shared_or_commit_tight
        || !input.may_grow_ok
    {
        return false;
    }
    if let Some(s) = input.snapshot {
        if s.under_pressure() {
            return false;
        }
        if !crate::alloc_bg::has_vram_headroom(
            s.local.budget,
            s.local.used,
            heap_size,
            crate::alloc_bg::VRAM_PREALLOC_RESERVE,
        ) {
            return false;
        }
        let target = s.local.target();
        let reserve = s.local.reserve();
        if s.local
            .used
            .saturating_add(heap_size)
            .saturating_add(reserve)
            > target
        {
            return false;
        }
    }
    true
}

/// Stricter card headroom gate required before a 12 GB+ card may hold a 2nd
/// transient `Kind::Card` spare during a grow burst (`>= 1 GiB` DXGI free
/// headroom and `used + 2 * heap_size + reserve <= target`).
fn card_grow_ahead_burst_allowed(input: CardPressureInput, heap_size: u64) -> bool {
    if !card_grow_ahead_allowed(input, heap_size.saturating_mul(2)) {
        return false;
    }
    if let Some(s) = input.snapshot
        && !crate::alloc_bg::has_vram_headroom(
            s.local.budget,
            s.local.used,
            heap_size,
            HEAP_GROW_AHEAD_CARD_BURST_RESERVE,
        )
    {
        return false;
    }
    true
}

/// Pure host-memory headroom gate for `XIAOHU_HEAP_GROW_AHEAD` (`Upload`/`ReadBack`):
/// steps back immediately under non-Normal Windows commit pressure, shared/commit
/// tightness, `< 2 GiB` free RAM, or `< 4 GiB + extra_bytes` free physical RAM.
fn pc_grow_ahead_allowed(
    free_ram: Option<u64>,
    extra_bytes: u64,
    shared_or_commit_tight: bool,
    commit_pressure: crate::commit_pressure::CommitPressure,
) -> bool {
    if shared_or_commit_tight || commit_pressure != crate::commit_pressure::CommitPressure::Normal {
        return false;
    }
    match free_ram {
        Some(avail) => {
            avail >= LOW_AVAIL_RAM
                && crate::alloc_bg::has_ram_headroom(
                    avail,
                    extra_bytes,
                    crate::alloc_bg::RAM_PREALLOC_RESERVE,
                )
        }
        None => true,
    }
}

/// `XIAOHU_HEAP_GROW_AHEAD` telemetry counters:
/// `[0]` bg_pregrown, `[1]` bg_pregrown_us, `[2]` spare_hits,
/// `[3]` fg_fallback, `[4]` fg_fallback_us, `[5]` coalesced, `[6]` coalesced_us,
/// `[7]` pressure_skips, `[8]` released_idle, `[9]` released_pressure,
/// `[10]` burst_spares, `[11]` released_burst, `[12]` peak_spares.
static GROW_AHEAD_STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];
const GA_BG_PREGROWN: usize = 0;
const GA_BG_PREGROWN_US: usize = 1;
const GA_SPARE_HITS: usize = 2;
const GA_FG_FALLBACK: usize = 3;
const GA_FG_FALLBACK_US: usize = 4;
const GA_COALESCED: usize = 5;
const GA_COALESCED_US: usize = 6;
const GA_PRESSURE_SKIPS: usize = 7;
const GA_RELEASED_IDLE: usize = 8;
const GA_RELEASED_PRESSURE: usize = 9;
const GA_BURST_SPARES: usize = 10;
const GA_RELEASED_BURST: usize = 11;
const GA_PEAK_SPARES: usize = 12;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GrowAheadStats {
    pub(crate) bg_pregrown: u64,
    pub(crate) bg_pregrown_us: u64,
    pub(crate) spare_hits: u64,
    pub(crate) fg_fallback: u64,
    pub(crate) fg_fallback_us: u64,
    pub(crate) coalesced: u64,
    pub(crate) coalesced_us: u64,
    pub(crate) pressure_skips: u64,
    pub(crate) released_idle: u64,
    pub(crate) released_pressure: u64,
    pub(crate) burst_spares: u64,
    pub(crate) released_burst: u64,
    pub(crate) peak_spares: u64,
}

#[inline]
fn note_grow_ahead_spare_hit() {
    if crate::perf_flags::heap_grow_ahead() {
        GROW_AHEAD_STATS[GA_SPARE_HITS].fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn grow_ahead_stats() -> GrowAheadStats {
    GrowAheadStats {
        bg_pregrown: GROW_AHEAD_STATS[GA_BG_PREGROWN].load(Ordering::Relaxed),
        bg_pregrown_us: GROW_AHEAD_STATS[GA_BG_PREGROWN_US].load(Ordering::Relaxed),
        spare_hits: GROW_AHEAD_STATS[GA_SPARE_HITS].load(Ordering::Relaxed),
        fg_fallback: GROW_AHEAD_STATS[GA_FG_FALLBACK].load(Ordering::Relaxed),
        fg_fallback_us: GROW_AHEAD_STATS[GA_FG_FALLBACK_US].load(Ordering::Relaxed),
        coalesced: GROW_AHEAD_STATS[GA_COALESCED].load(Ordering::Relaxed),
        coalesced_us: GROW_AHEAD_STATS[GA_COALESCED_US].load(Ordering::Relaxed),
        pressure_skips: GROW_AHEAD_STATS[GA_PRESSURE_SKIPS].load(Ordering::Relaxed),
        released_idle: GROW_AHEAD_STATS[GA_RELEASED_IDLE].load(Ordering::Relaxed),
        released_pressure: GROW_AHEAD_STATS[GA_RELEASED_PRESSURE].load(Ordering::Relaxed),
        burst_spares: GROW_AHEAD_STATS[GA_BURST_SPARES].load(Ordering::Relaxed),
        released_burst: GROW_AHEAD_STATS[GA_RELEASED_BURST].load(Ordering::Relaxed),
        peak_spares: GROW_AHEAD_STATS[GA_PEAK_SPARES].load(Ordering::Relaxed),
    }
}

fn format_grow_ahead_status_line(watermark_pct: u64, s: GrowAheadStats) -> String {
    format!(
        "  heap_grow_ahead (XIAOHU_HEAP_GROW_AHEAD, watermark={watermark_pct}%): \
         bg_pregrown={} ({:.1} ms, burst_spares={}, peak_spares={}), spare_hits={}, \
         fg_fallback={} ({:.1} ms), coalesced={} ({:.1} ms), pressure_skips={}, \
         released_idle={}, released_burst={}, released_pressure={}",
        s.bg_pregrown,
        s.bg_pregrown_us as f64 / 1000.0,
        s.burst_spares,
        s.peak_spares,
        s.spare_hits,
        s.fg_fallback,
        s.fg_fallback_us as f64 / 1000.0,
        s.coalesced,
        s.coalesced_us as f64 / 1000.0,
        s.pressure_skips,
        s.released_idle,
        s.released_burst,
        s.released_pressure,
    )
}

/// Emits one INFO status line in the 5-second status block whenever
/// `XIAOHU_HEAP_GROW_AHEAD` is enabled and any counter changed since the last
/// report. Silent when the switch is off.
pub(crate) fn grow_ahead_status_line() {
    let pct = crate::perf_flags::heap_grow_ahead_watermark_pct();
    if pct == 0 {
        return;
    }
    let stats = grow_ahead_stats();
    static LAST: Mutex<Option<GrowAheadStats>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let has_activity = stats.bg_pregrown > 0
        || stats.spare_hits > 0
        || stats.fg_fallback > 0
        || stats.coalesced > 0
        || stats.pressure_skips > 0
        || stats.released_idle > 0
        || stats.released_burst > 0
        || stats.released_pressure > 0;
    if !has_activity || *last == Some(stats) {
        return;
    }
    *last = Some(stats);
    drop(last);
    tracing::info!("{}", format_grow_ahead_status_line(pct, stats));
}

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Standalone `XIAOHU_SHARED_BUF_POOL` counters:
/// `[hits, fallbacks, largest_request_bytes, scrubbed_slices]`.
static SHARED_POOL_COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SharedPoolStats {
    pub(crate) hits: u64,
    pub(crate) fallbacks: u64,
    pub(crate) largest_request: u64,
    pub(crate) scrubbed: u64,
}

pub(crate) fn note_shared_pool_hit(size: u64) {
    SHARED_POOL_COUNT[0].fetch_add(1, Ordering::Relaxed);
    SHARED_POOL_COUNT[2].fetch_max(size, Ordering::Relaxed);
}

pub(crate) fn note_shared_pool_fallback(size: u64) {
    SHARED_POOL_COUNT[1].fetch_add(1, Ordering::Relaxed);
    SHARED_POOL_COUNT[2].fetch_max(size, Ordering::Relaxed);
}

pub(crate) fn shared_pool_stats() -> SharedPoolStats {
    SharedPoolStats {
        hits: SHARED_POOL_COUNT[0].load(Ordering::Relaxed),
        fallbacks: SHARED_POOL_COUNT[1].load(Ordering::Relaxed),
        largest_request: SHARED_POOL_COUNT[2].load(Ordering::Relaxed),
        scrubbed: SHARED_POOL_COUNT[3].load(Ordering::Relaxed),
    }
}

fn format_shared_buf_pool_line(d_hits: u64, d_fallbacks: u64, stats: SharedPoolStats) -> String {
    format!(
        "  shared buffer pool (XIAOHU_SHARED_BUF_POOL): +{d_hits} hits (+{d_fallbacks} fallbacks) since last line; \
         total {} hits, {} fallbacks, {} scrubbed, largest request {} KiB",
        stats.hits,
        stats.fallbacks,
        stats.scrubbed,
        stats.largest_request.div_ceil(1024),
    )
}

/// Emits one status line in the 5-second status block whenever standalone
/// `XIAOHU_SHARED_BUF_POOL` recorded hits or fallbacks since the last report.
pub(crate) fn shared_buf_pool_line() {
    if !shared_buf_pool_active() {
        return;
    }
    let stats = shared_pool_stats();
    static LAST_HITS: AtomicU64 = AtomicU64::new(0);
    static LAST_FALLBACKS: AtomicU64 = AtomicU64::new(0);
    let prev_hits = LAST_HITS.swap(stats.hits, Ordering::Relaxed);
    let prev_fallbacks = LAST_FALLBACKS.swap(stats.fallbacks, Ordering::Relaxed);
    let d_hits = stats.hits.saturating_sub(prev_hits);
    let d_fallbacks = stats.fallbacks.saturating_sub(prev_fallbacks);
    if d_hits > 0 || d_fallbacks > 0 {
        tracing::info!("{}", format_shared_buf_pool_line(d_hits, d_fallbacks, stats));
    }
}

fn pools() -> std::sync::MutexGuard<'static, [Pool; KIND_COUNT]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

fn try_cut_card<T: Clone>(
    pools: &Mutex<[Pool<T>; KIND_COUNT]>,
    len: u64,
) -> Option<(T, usize, u64, bool)> {
    let mut pools = match pools.try_lock() {
        Ok(pools) => pools,
        Err(std::sync::TryLockError::Poisoned(err)) => err.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    pools[Kind::Card as usize].request_existing_only(len, false).0
}

fn kind_from_index(idx: usize) -> Option<Kind> {
    match idx {
        0 => Some(Kind::Card),
        1 => Some(Kind::Upload),
        2 => Some(Kind::ReadBack),
        3 => Some(Kind::Shared),
        4 => Some(Kind::GpuUpload),
        5 => Some(Kind::Brief),
        _ => None,
    }
}

#[track_caller]
fn create_heap_raw(
    device: &ID3D12Device,
    kind: Kind,
    heap_size: u64,
) -> windows::core::Result<Option<ID3D12Heap>> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_size,
        Properties: match kind {
            Kind::Card | Kind::Brief => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            Kind::GpuUpload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    let began = Instant::now();
    let made = {
        let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::HeapGrow);
        let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateHeap);
        // SAFETY: plain creation.
        unsafe { device.CreateHeap(&desc, &mut heap) }.map(|()| heap)
    };
    let took = began.elapsed();
    // (One made on a frame's own thread: `waited_creates_us_total`.)
    if crate::hitch::in_bg_alloc() {
        crate::freeze::add(crate::freeze::Stand::Background, took.as_micros() as u64);
    }
    if took >= SLOW_CREATE {
        note_slow_create(kind, heap_size, took);
    }
    made
}

/// The creation of a heap that is told of, on whichever thread. Creations wait
/// for each other in the driver or the system: five upload heaps of 128 MiB
/// asked for at once came back 13 ms apart, after 35 to 81 ms. One alone takes
/// 8 to 20 ms; the few of 44 to 93 ms on our thread lay beside long frames.
/// Which of the two held up the other is not known.
const SLOW_CREATE: Duration = Duration::from_millis(8);

fn note_slow_create(kind: Kind, bytes: u64, took: Duration) {
    static TOLD: AtomicU64 = AtomicU64::new(0);
    let times = TOLD.fetch_add(1, Ordering::Relaxed) + 1;
    crate::late::add(crate::late::Count::SlowHeaps, took.as_micros() as u64);
    if times <= 256 {
        tracing::info!(
            kind = kind.name(),
            mb = bytes >> 20,
            ms = took.as_millis() as u64,
            background = crate::hitch::in_bg_alloc(),
            frame = crate::frame::current(),
            times,
            "heaps: a heap took long to make"
        );
    }
}

fn dispatch_refill(device: &ID3D12Device, kind: Kind) {
    if !crate::alloc_bg::enqueue_heap_refill(device.clone(), kind as usize) {
        pools()[kind as usize].refill_in_flight = false;
        REFILL_DONE.notify_all();
    }
}

fn dispatch_shared_scrub(device: &ID3D12Device) {
    if !crate::alloc_bg::enqueue_shared_scrub(device.clone()) {
        pools()[Kind::Shared as usize].scrub_in_flight = false;
    }
}

fn prewarm_kinds(device: &ID3D12Device, kinds: &[Kind]) {
    let buf_commit_pool = crate::perf_flags::buf_commit_pool();
    let shared_buf_pool = crate::perf_flags::shared_buf_pool();
    for &kind in kinds {
        let alloc_off_frame = off_frame_for(kind);
        if !bg_refill_enabled_for(kind, alloc_off_frame, buf_commit_pool, shared_buf_pool) {
            continue;
        }
        let block = heap_size_for(kind, STEP);
        let trigger = {
            let mut p = pools();
            let pool = &mut p[kind as usize];
            if pool.needs_refill(kind, block, alloc_off_frame, buf_commit_pool, shared_buf_pool) {
                pool.refill_in_flight = true;
                true
            } else {
                false
            }
        };
        if trigger {
            dispatch_refill(device, kind);
        }
    }
}

/// Schedules initial background pre-allocation of enabled buffer heap pools
/// (`Card`/`Upload`/`ReadBack` when `XIAOHU_ALLOC_OFF_FRAME=1`; `Upload` when
/// `XIAOHU_UPLOAD_HEAP_AHEAD=1`;
/// `Card`/`Shared`/`GpuUpload` when `XIAOHU_BUF_COMMIT_POOL=1`;
/// `Shared` only when `XIAOHU_SHARED_BUF_POOL=1`).
pub(crate) fn prewarm(device: &ID3D12Device, gpu_upload_supported: bool) {
    let alloc_off_frame = crate::perf_flags::alloc_off_frame();
    let buf_commit_pool = crate::perf_flags::buf_commit_pool();
    let shared_buf_pool = crate::perf_flags::shared_buf_pool();
    let upload_ahead = crate::perf_flags::upload_heap_ahead();
    if !alloc_off_frame && !buf_commit_pool && !shared_buf_pool && !upload_ahead {
        return;
    }
    if gpu_upload_supported {
        prewarm_kinds(
            device,
            &[Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared, Kind::GpuUpload],
        );
    } else {
        prewarm_kinds(device, &[Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared]);
    }
}

/// Idempotent one-time prewarm trigger for `XIAOHU_BUF_COMMIT_POOL=1`, called
/// when the first buffer-commit pool allocation runs (in case it precedes `texheap`).
pub(crate) fn prewarm_buf_commit_once(device: &ID3D12Device, gpu_upload_supported: bool) {
    if !crate::perf_flags::buf_commit_pool() {
        return;
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if gpu_upload_supported {
            prewarm_kinds(device, &[Kind::Card, Kind::Shared, Kind::GpuUpload]);
        } else {
            prewarm_kinds(device, &[Kind::Card, Kind::Shared]);
        }
    });
}

/// Idempotent one-time prewarm trigger for standalone `XIAOHU_SHARED_BUF_POOL=1`,
/// called at host device creation so the 32 MiB `Kind::Shared` heap is pre-made
/// on `alloc_bg` before the first world load or streaming burst.
pub(crate) fn prewarm_shared_buf_pool_once(device: &ID3D12Device) {
    if !shared_buf_pool_active() {
        return;
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        prewarm_kinds(device, &[Kind::Shared]);
    });
}

/// Zeroes `[at, at + len)` of a `Kind::Shared` heap off the frame thread by
/// creating a temporary non-overlapping placed buffer, mapping it, zeroing,
/// unmapping, and dropping it before the slice re-enters `free`.
fn zero_shared_slice(device: &ID3D12Device, heap: &ID3D12Heap, at: u64, len: u64) -> bool {
    if len == 0 {
        return true;
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: len,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: `[at, at + len)` is checked out in `scrubbing_bytes` (not in `free`,
    // no live or retiring `ID3D12Resource` overlaps it) and `heap` is held alive.
    let placed = unsafe {
        device.CreatePlacedResource(heap, at, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
    };
    let Some(buffer) = placed.ok().and(made) else {
        return false;
    };
    let mut data = std::ptr::null_mut();
    // SAFETY: `buffer` is a live buffer in CPU-mapped write-back L0 memory.
    if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_err() || data.is_null() {
        return false;
    }
    // SAFETY: `data` points to `len` mapped write-back bytes exclusively owned by this scrub.
    unsafe {
        std::ptr::write_bytes(data.cast::<u8>(), 0, len as usize);
        buffer.Unmap(0, None);
    }
    true
}

/// Called on the background allocation worker (`xiaohu-alloc-0/1`) to zero
/// returned `Kind::Shared` slices before placing them back into `free`.
pub(crate) fn scrub_shared_from_bg(device: &ID3D12Device) -> u64 {
    let mut scrubbed = 0u64;
    loop {
        let work = {
            let mut p = pools();
            let pool = &mut p[Kind::Shared as usize];
            let _ = pool.reclaim_retired_to(shared_buf_pool_active());
            let mut found = None;
            for (idx, slot) in pool.heaps.iter_mut().enumerate() {
                if let Some(h) = slot.as_mut()
                    && let Some((at, len)) = h.slots.take_dirty_range(SCRUB_CHUNK)
                {
                    found = Some((h.heap.clone(), idx, at, len));
                    break;
                }
            }
            if found.is_none() {
                pool.scrub_in_flight = false;
            }
            found
        };
        let Some((heap, idx, at, len)) = work else {
            break;
        };
        let ok = zero_shared_slice(device, &heap, at, len);
        let released_heap = {
            let mut p = pools();
            let pool = &mut p[Kind::Shared as usize];
            let mut release = None;
            if let Some(Some(h)) = pool.heaps.get_mut(idx) {
                h.slots.finish_scrub(at, len, ok);
                if h.empty() {
                    if h.empty_since.is_none() {
                        h.empty_since = Some(Instant::now());
                    }
                    let has_unusable = h.slots.has_unusable();
                    let other_empty = pool
                        .heaps
                        .iter()
                        .enumerate()
                        .any(|(i, slot)| i != idx && slot.as_ref().is_some_and(Heap::empty));
                    if has_unusable || other_empty || low_physical_ram() {
                        release = pool.heaps[idx].take();
                    }
                }
            }
            if !ok {
                pool.scrub_in_flight = false;
            }
            release
        };
        if let Some(h) = released_heap {
            let size = h.slots.size;
            crate::hostmem::heap_of_pieces_gone(Kind::Shared.place(), size);
            COUNT[3].fetch_add(1, Ordering::Relaxed);
            if crate::intelgen::intel_heap_retire() {
                crate::host::drop_later(h);
            } else {
                drop(h);
            }
        }
        if ok {
            scrubbed += 1;
            SHARED_POOL_COUNT[3].fetch_add(1, Ordering::Relaxed);
        } else {
            break;
        }
    }
    scrubbed
}

/// How many empty card heaps, and upload heaps, wait for a world that is about
/// to appear (`XIAOHU_ENTRY_AHEAD`). Its first frame cuts into the card heap
/// kept ready and had the next (4 to 10 ms) made on a recording thread in most
/// runs: the refill it set off came too late. The upload heaps' refill came in
/// the first seconds of play, beside long frames ([`note_slow_create`]).
const ENTRY_SPARES: usize = 2;
/// How long the second is kept: past the entry, which is about 2 s away.
const ENTRY_HOLD_US: u64 = 8_000_000;
/// Until when ([`crate::host::now_us`]); 0: never asked.
static ENTRY_UNTIL_US: AtomicU64 = AtomicU64::new(0);

/// How many empty upload heaps are kept (`XIAOHU_UPLOAD_HEAP_STOCK`) while
/// [`UPLOAD_STOCK_FREE_RAM`] of the PC's memory are free. With one, the second
/// that a burst of uploads leaves empty goes at once, and the next burst has
/// it made again: a session in the city made one every 2 s for as long as it
/// lasted, at 9 to 23 ms each, with 10 GB free. A frame's submissions stand
/// while one is made, on whichever thread: in 21 of 602 long frames one
/// was being made in that very frame or the next (by chance: one), and those that
/// took 40 ms or more cost most. So the first ones are made before the world ([`entry_target`]),
/// and what the title had in use at once a moment ago is held.
const UPLOAD_STOCK: usize = 3;
/// The same with [`UPLOAD_STOCK_AMPLE_RAM`] free: 1 GiB, or 512 MiB in the
/// 64 MiB blocks of a PC with less than 20 GiB.
const UPLOAD_STOCK_AMPLE: usize = 8;
/// Where heaps stop being made ahead, too, and `XIAOHU_UPLOAD_HEAP_KEEP` takes
/// over with a rule of its own.
const UPLOAD_STOCK_FREE_RAM: u64 = crate::alloc_bg::RAM_PREALLOC_RESERVE;
/// Free memory from which the larger stock is held.
const UPLOAD_STOCK_AMPLE_RAM: u64 = 8 << 30;
/// How many of the larger stock are made while the loading screen shows, and
/// with `XIAOHU_UPLOAD_STOCK_EARLY` of the smaller one (all three): before a
/// run's first world too, whose burst was the largest seen (4 to 12 heaps, and
/// the first gate of [`crate::draw`] opens only behind it).
const UPLOAD_STOCK_AT_ENTRY: usize = 4;

/// How many are made then on a PC short of memory (`XIAOHU_UPLOAD_AHEAD_SHORT`):
/// as many as `upload_keep` holds until they are used.
const UPLOAD_SHORT_AT_ENTRY: usize = crate::upload_keep::MAX_KEPT;

/// Whether an upload heap may still be made ahead though less than
/// [`UPLOAD_STOCK_FREE_RAM`] is free (`XIAOHU_UPLOAD_AHEAD_SHORT`).
fn upload_ahead_though_short(kind: Kind, free_ram: Option<u64>) -> bool {
    kind == Kind::Upload
        && crate::perf_flags::upload_heap_keep()
        && crate::intelgen::upload_ahead_short()
        && crate::upload_keep::one_ahead(
            free_ram,
            crate::commit_pressure::current() == crate::commit_pressure::CommitPressure::Normal,
            room_ahead(kind),
        )
}

/// [`entry_target`], and [`UPLOAD_SHORT_AT_ENTRY`] upload heaps at least where
/// `though_short` ([`upload_ahead_though_short`]).
fn entry_target_with(kind: Kind, entry_ahead: bool, stock: usize, early: bool, though_short: bool) -> usize {
    let target = entry_target(kind, entry_ahead, stock, early);
    if though_short && stock == 0 && kind == Kind::Upload { target.max(UPLOAD_SHORT_AT_ENTRY) } else { target }
}

/// How many empty heaps of `kind` are made for a world about to appear:
/// `entry_ahead`: `XIAOHU_ENTRY_AHEAD` is on; `stock`: [`stock_now`]; `early`:
/// `XIAOHU_UPLOAD_STOCK_EARLY` is on, and the smaller stock counts.
fn entry_target(kind: Kind, entry_ahead: bool, stock: usize, early: bool) -> usize {
    let asked = if entry_ahead { ENTRY_SPARES } else { 0 };
    match kind {
        Kind::Upload if stock >= UPLOAD_STOCK_AMPLE || early => asked.max(stock.min(UPLOAD_STOCK_AT_ENTRY)),
        _ => asked,
    }
}

/// How many empty heaps of `kind` stay in their pool. `entry`: a world is
/// about to appear; `stock`: how many upload heaps are kept in stock
/// ([`stock_now`]; 0: none are).
fn empties_kept(kind: Option<Kind>, entry: bool, stock: usize) -> usize {
    match kind {
        Some(Kind::Upload) if stock > 0 => stock,
        Some(Kind::Card | Kind::Upload) if entry => ENTRY_SPARES,
        _ => 1,
    }
}

/// [`empties_kept`] where `XIAOHU_HEAP_GROW_AHEAD` manages the pool and keeps
/// `ahead` itself: the larger of the two, not their sum. By `ahead` alone its
/// sweeps, one a second, took back what was made for the world about to appear
/// before the world was there.
fn empties_kept_beside(ahead: usize, kind: Option<Kind>, entry: bool, stock: usize) -> usize {
    ahead.max(empties_kept(kind, entry, stock))
}

/// Whether a world is about to appear, or has just appeared.
fn entry_now() -> bool {
    let until = ENTRY_UNTIL_US.load(Ordering::Relaxed);
    until != 0 && crate::host::now_us() < until
}

/// How many upload heaps are kept in stock with `free_ram` of the PC's memory
/// free: none where that is not known, short, or `commit_room` is not left.
fn upload_stock_for(free_ram: Option<u64>, commit_room: bool) -> usize {
    match free_ram {
        Some(free) if commit_room && free >= UPLOAD_STOCK_AMPLE_RAM => UPLOAD_STOCK_AMPLE,
        Some(free) if commit_room && free >= UPLOAD_STOCK_FREE_RAM => UPLOAD_STOCK,
        _ => 0,
    }
}

/// [`upload_stock_for`] now; 0 with `XIAOHU_UPLOAD_HEAP_STOCK=0`.
fn stock_now(free_ram: Option<u64>) -> usize {
    if !crate::perf_flags::upload_heap_stock() {
        return 0;
    }
    let commit = crate::commit_pressure::current();
    upload_stock_for(free_ram, commit == crate::commit_pressure::CommitPressure::Normal)
}

/// Makes the empty heaps for a world that is about to appear, on the calling
/// background thread: how many card and upload heaps it made. None on cards
/// under 10 GB, where nothing is held ahead, nor where the room is short
/// ([`refill_from_bg`]).
pub(crate) fn stock_for_entry(device: &ID3D12Device) -> [usize; 2] {
    let entry_ahead = crate::perf_flags::entry_ahead();
    if entry_ahead {
        ENTRY_UNTIL_US.store(crate::host::now_us().saturating_add(ENTRY_HOLD_US), Ordering::Relaxed);
    }
    let free_ram = sampled_free_ram();
    let stock = stock_now(free_ram);
    let early = crate::perf_flags::upload_stock_early();
    [Kind::Card, Kind::Upload].map(|kind| {
        let though_short = upload_ahead_though_short(kind, free_ram);
        let target = entry_target_with(kind, entry_ahead, stock, early, though_short);
        stock_kind_for_entry(device, kind, target * parts_of(kind))
    })
}

fn stock_kind_for_entry(device: &ID3D12Device, kind: Kind, target: usize) -> usize {
    if target == 0 || !off_frame_for(kind) {
        return 0;
    }
    let mut made = 0;
    for _ in 0..target {
        {
            let mut p = pools();
            let pool = &mut p[kind as usize];
            if pool.refill_in_flight || pool.empty_heap_count() >= target {
                break;
            }
            pool.refill_in_flight = true;
        }
        if !refill_to(device, kind as usize, target) {
            break;
        }
        made += 1;
    }
    made
}

/// Called on the background allocation worker to create and install one fresh
/// empty spare heap ahead of pool exhaustion.
pub(crate) fn refill_from_bg(device: &ID3D12Device, kind_idx: usize) -> bool {
    let parts = kind_from_index(kind_idx).map_or(1, parts_of);
    if parts == 1 {
        return refill_to(device, kind_idx, 0);
    }
    // Each part is a call of its own, with no lock held between two: what waits
    // for one goes on before the next.
    let mut made = false;
    for part in 1..=parts {
        if !refill_to(device, kind_idx, parts) {
            if !made {
                let until = crate::host::now_us().saturating_add(PARTS_REFUSED_SPAN_US);
                PARTS_REFUSED_US[kind_idx].store(until, Ordering::Relaxed);
            }
            break;
        }
        made = true;
        // Only claim a refill this loop will actually run. Another worker
        // may already own the flag after the last part was installed.
        if part == parts {
            break;
        }
        let mut p = pools();
        let pool = &mut p[kind_idx];
        if pool.refill_in_flight || pool.empty_heap_count() >= parts {
            break;
        }
        pool.refill_in_flight = true;
    }
    made
}

/// [`refill_from_bg`]; also with room left in the pool, while it has fewer
/// than `stock` empty heaps. The caller has set `refill_in_flight`.
fn refill_to(device: &ID3D12Device, kind_idx: usize, stock: usize) -> bool {
    let Some(kind) = kind_from_index(kind_idx) else {
        return false;
    };
    let alloc_off_frame = off_frame_for(kind);
    let buf_commit_pool = crate::perf_flags::buf_commit_pool();
    let shared_buf_pool = crate::perf_flags::shared_buf_pool();
    let grow_ahead_pct = if grow_ahead_manages(kind) {
        crate::perf_flags::heap_grow_ahead_watermark_pct()
    } else {
        0
    };
    let grow_ahead_on = grow_ahead_pct > 0;
    let clear_in_flight = || {
        let mut p = pools();
        p[kind_idx].refill_running = false;
        p[kind_idx].refill_in_flight = false;
        REFILL_DONE.notify_all();
    };
    if !bg_refill_enabled_with_grow_ahead(
        kind,
        alloc_off_frame,
        buf_commit_pool,
        shared_buf_pool,
        grow_ahead_on,
    ) {
        clear_in_flight();
        return false;
    }
    let heap_size = heap_size_for(kind, STEP);
    let room = room_ahead(kind);
    let (headroom_ok, burst_headroom_ok) = if kind.is_card_side() {
        if grow_ahead_on {
            let pause = crate::vram_stock::should_pause_pregrow();
            let input = CardPressureInput::sample_for(room);
            (
                !pause && card_grow_ahead_allowed(input, room),
                !pause && card_grow_ahead_burst_allowed(input, room),
            )
        } else {
            let ok = !should_skip_card_refill(
                kind,
                crate::cardmem::low_reserve() || crate::vram_stock::should_pause_pregrow(),
            ) && crate::cardmem::may_grow(room)
                && crate::alloc_bg::vram_headroom_allows(room);
            (ok, false)
        }
    } else if grow_ahead_on {
        let free_ram = sampled_free_ram();
        let tight = crate::cardmem::shared_or_commit_tight();
        let cp = crate::commit_pressure::current();
        (
            pc_grow_ahead_allowed(free_ram, room, tight, cp),
            pc_grow_ahead_allowed(free_ram, room.saturating_mul(2), tight, cp),
        )
    } else {
        let ok = (!low_physical_ram() && crate::alloc_bg::ram_headroom_allows(room))
            || upload_ahead_though_short(kind, sampled_free_ram());
        (ok, false)
    };
    let keep_upload = kind == Kind::Upload && crate::perf_flags::upload_heap_keep();
    if !headroom_ok {
        if keep_upload {
            let until = crate::host::now_us().saturating_add(UPLOAD_REFILL_BACKOFF_SPAN_US).max(1);
            UPLOAD_REFILL_BACKOFF_US.store(until, Ordering::Relaxed);
        }
        if grow_ahead_on {
            GROW_AHEAD_STATS[GA_PRESSURE_SKIPS].fetch_add(1, Ordering::Relaxed);
        }
        clear_in_flight();
        return false;
    }
    if keep_upload && UPLOAD_REFILL_BACKOFF_US.load(Ordering::Relaxed) != 0 {
        UPLOAD_REFILL_BACKOFF_US.store(0, Ordering::Relaxed);
    }
    let attempt = {
        let mut p = pools();
        let pool = &mut p[kind_idx];
        let target_spares = if grow_ahead_on {
            let t = pool.grow_ahead_target_spares(kind, Instant::now());
            if t > 1 && !burst_headroom_ok { 1 } else { t }
        } else {
            1
        };
        let wanted = pool.empty_heap_count() < stock
            || pool.below_refill_water_with_grow_ahead_cap(
                kind,
                heap_size,
                alloc_off_frame,
                buf_commit_pool,
                shared_buf_pool,
                grow_ahead_pct,
                target_spares,
            );
        if !wanted || !matches!(pool.creation, HeapCreation::Ready(_))
        {
            pool.refill_running = false;
            pool.refill_in_flight = false;
            REFILL_DONE.notify_all();
            return false;
        }
        match pool.creation.begin(Instant::now) {
            Some(attempt) => {
                pool.refill_running = true;
                attempt
            }
            None => {
                pool.refill_running = false;
                pool.refill_in_flight = false;
                REFILL_DONE.notify_all();
                return false;
            }
        }
    };
    let t0 = grow_ahead_on.then(Instant::now);
    let made = create_heap_raw(device, kind, heap_size);
    let Some(heap) = made.as_ref().ok().and_then(|h| h.clone()) else {
        let error = made.err().map(|err| err.code());
        let notice = {
            let mut p = pools();
            let pool = &mut p[kind_idx];
            pool.refill_running = false;
            pool.refill_in_flight = false;
            let notice = pool.creation.failed(attempt, error, Instant::now);
            REFILL_DONE.notify_all();
            notice
        };
        if out_of_memory(error) {
            give_back_kept_uploads(heap_size);
        }
        match notice {
            Some(CreationNotice::OutOfMemory) => tracing::warn!(
                kind = kind_idx,
                cooldown = ?HEAP_RETRY_DELAY,
                "out of memory pre-allocating a heap for placed buffers; pausing heap creation of this kind"
            ),
            Some(CreationNotice::Refused) => tracing::warn!(
                kind = kind_idx,
                ?error,
                "no heap for placed buffers during pre-allocation; disabling heap creation of this kind"
            ),
            None => (),
        }
        return false;
    };
    crate::made::at("heap of placed buffers", heap_size);
    crate::hostmem::heap_of_pieces(kind.place(), heap_size);
    crate::residency::set_heap(device, &heap, kind.residency_priority());
    crate::host::name(&heap, || "a heap of placed buffers".into());
    if let Some(start) = t0 {
        let elapsed_us = start.elapsed().as_micros().min(u64::MAX as u128) as u64;
        GROW_AHEAD_STATS[GA_BG_PREGROWN].fetch_add(1, Ordering::Relaxed);
        GROW_AHEAD_STATS[GA_BG_PREGROWN_US].fetch_add(elapsed_us, Ordering::Relaxed);
    }
    let mut discard_heap: Option<ID3D12Heap> = None;
    let mut discard_pressure = false;
    let mut chain_next = false;
    let post_pc_pressure = grow_ahead_on
        && !kind.is_card_side()
        && !pc_grow_ahead_allowed(
            sampled_free_ram(),
            0,
            crate::cardmem::shared_or_commit_tight(),
            crate::commit_pressure::current(),
        );
    let post_card_pressure = grow_ahead_on
        && kind.is_card_side()
        && (crate::cardmem::trim_pressure_raw()
            || crate::cardmem::low_reserve_raw()
            || crate::cardmem::pressure_level() > 0
            || crate::cardmem::shared_or_commit_tight()
            || crate::commit_pressure::current() != crate::commit_pressure::CommitPressure::Normal);
    let recovered = {
        let mut p = pools();
        let pool = &mut p[kind_idx];
        let now = Instant::now();
        let cur_empty = pool.empty_heap_count();
        let allowed_spares = if grow_ahead_on {
            let t = pool.grow_ahead_target_spares(kind, now);
            if t > 1 && !burst_headroom_ok { 1 } else { t }
        } else {
            1
        }
        .max(stock);
        let pressure_now = post_card_pressure || post_pc_pressure;
        let excess_now = grow_ahead_on && cur_empty >= allowed_spares;
        if pressure_now || excess_now {
            discard_heap = Some(heap);
            discard_pressure = pressure_now;
            pool.refill_in_flight = false;
        } else {
            pool.install_empty(heap, heap_size, now);
            let new_empty = cur_empty + 1;
            if grow_ahead_on {
                GROW_AHEAD_STATS[GA_PEAK_SPARES].fetch_max(new_empty as u64, Ordering::Relaxed);
                if new_empty > 1 {
                    GROW_AHEAD_STATS[GA_BURST_SPARES].fetch_add(1, Ordering::Relaxed);
                }
            }
            if keep_upload {
                sync_upload_empty_state(pool);
            }
            let can_chain = grow_ahead_on
                && new_empty < allowed_spares
                && matches!(pool.creation, HeapCreation::Ready(_))
                && pool.below_grow_ahead_water_for(heap_size, grow_ahead_pct, allowed_spares);
            if can_chain {
                chain_next = true;
                pool.refill_in_flight = true;
            } else {
                pool.refill_in_flight = false;
            }
        }
        pool.refill_running = false;
        let recovered = pool.creation.succeeded(attempt);
        REFILL_DONE.notify_all();
        recovered
    };
    let installed = discard_heap.is_none();
    if chain_next {
        dispatch_refill(device, kind);
    }
    if let Some(unused) = discard_heap {
        crate::hostmem::heap_of_pieces_gone(kind.place(), heap_size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        if discard_pressure {
            GROW_AHEAD_STATS[GA_RELEASED_PRESSURE].fetch_add(1, Ordering::Relaxed);
        }
        drop(unused);
    }
    if recovered {
        tracing::info!(kind = kind_idx, "heap creation for placed buffers resumed");
    }
    installed
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Two takes short of room at once can make a heap each.
/// Out of memory pauses growth of that kind and admits one retry at a time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TakeMode {
    /// Any free slice; synchronously creates a heap if none fits.
    AnyOrGrow,
    /// Only untouched (D3D12-zeroed) slice; grows only if total_free < len.
    FreshOrGrow,
    /// Only an already-available clean free slice from an existing heap; never
    /// creates a heap synchronously on the caller thread.
    ExistingCleanNoWait,
}

/// Card-memory figures used to decide whether to retain an empty spare heap
/// across a pre-grow sweep.
#[derive(Clone, Copy, Debug)]
struct SpareBudget {
    local: crate::cardmem::Figures,
    card_spare_ceiling: u64,
    non_local_budget: u64,
    non_local_used: u64,
}

impl SpareBudget {
    fn from_snapshot(s: crate::cardmem::Snapshot) -> Self {
        Self {
            local: s.local,
            card_spare_ceiling: crate::cardmem::spare_bytes(Some(s), 0)
                .min(crate::vram_stock::spare_pool_limit()),
            non_local_budget: s.non_local_budget,
            non_local_used: s.non_local_used,
        }
    }
}

fn current_spare_budget() -> Option<SpareBudget> {
    crate::cardmem::snapshot().map(SpareBudget::from_snapshot)
}

/// Whether `kind` may retain its idle empty spare heap past [`SPARE_IDLE`]
/// under `budget`. Without DXGI figures (`None`), every kind retains its spare.
/// Device-local kinds (`Card`, `GpuUpload`) are gated by local budget (>= 10 GiB)
/// and `cardmem::spare_bytes` headroom (including combined local+shared spill
/// pressure); host-visible kinds (`Upload`, `ReadBack`, `Shared`) are governed
/// solely by DXGI non-local headroom.
fn should_retain_spare_under_budget(kind: Kind, budget: Option<SpareBudget>) -> bool {
    if kind == Kind::Brief {
        return false;
    }
    let Some(b) = budget else {
        return true;
    };
    let place = kind.place();
    if place == crate::hostmem::Place::Card {
        if b.local.budget < SPARE_BUDGET_MIN {
            return false;
        }
        let room = b.local.target().saturating_sub(b.local.used);
        if room < b.local.reserve() || b.card_spare_ceiling < BASE_SPARE_BYTES {
            return false;
        }
    }
    if place == crate::hostmem::Place::Pc && b.non_local_budget != 0 {
        let non_local_room = b.non_local_budget.saturating_sub(b.non_local_used);
        let non_local_floor = (b.non_local_budget / NON_LOCAL_MARGIN_DIVISOR).max(BASE_SPARE_BYTES);
        if non_local_room < non_local_floor {
            return false;
        }
    }
    true
}

fn due_idle_kinds<T>(
    pools: &[Pool<T>; KIND_COUNT],
    skip_kind: Option<Kind>,
    skip_upload: bool,
    now: Instant,
) -> [bool; KIND_COUNT] {
    let mut due = [false; KIND_COUNT];
    for kind in ALL_KINDS {
        if skip_kind == Some(kind) || (skip_upload && kind == Kind::Upload) {
            continue;
        }
        let idle_limit = if kind == Kind::Brief { BRIEF_IDLE } else { SPARE_IDLE };
        let pool = &pools[kind as usize];
        if pool.heaps.iter().flatten().any(|h| {
            h.empty()
                && h.empty_since
                    .is_some_and(|since| now.saturating_duration_since(since) >= idle_limit)
        }) {
            due[kind as usize] = true;
        }
    }
    due
}

fn trim_idle_pools<T>(
    pools: &mut [Pool<T>; KIND_COUNT],
    budget: Option<SpareBudget>,
    skip_kind: Option<Kind>,
    skip_upload: bool,
    now: Instant,
) -> Vec<(Kind, Heap<T>)> {
    let mut released = Vec::new();
    for kind in ALL_KINDS {
        if skip_kind == Some(kind)
            || (skip_upload && kind == Kind::Upload)
            || should_retain_spare_under_budget(kind, budget)
        {
            continue;
        }
        let idle_limit = if kind == Kind::Brief { BRIEF_IDLE } else { SPARE_IDLE };
        let pool = &mut pools[kind as usize];
        for slot in &mut pool.heaps {
            let expired = slot.as_ref().is_some_and(|h| {
                h.empty()
                    && h.empty_since
                        .is_some_and(|since| now.saturating_duration_since(since) >= idle_limit)
            });
            if expired && let Some(heap) = slot.take() {
                released.push((kind, heap));
            }
        }
    }
    released
}

/// Reclaims idle empty spare heaps of other kinds that have aged at least
/// [`SPARE_IDLE`] and are disallowed under `cardmem` budget/headroom.
/// When `skip_upload` is true (`XIAOHU_UPLOAD_HEAP_KEEP` active below the RAM
/// reserve), `Kind::Upload` is left to the off-thread `upload_keep` sweeper so
/// it is never released synchronously on a growing frame thread.
/// Lock order: samples `read_budget()` (`cardmem::snapshot()`) and retires
/// heaps strictly outside `POOLS`, re-verifying `Heap::empty()` under `POOLS`.
fn sweep_idle_before_grow<T>(
    table: &Mutex<[Pool<T>; KIND_COUNT]>,
    now: Instant,
    skip_kind: Option<Kind>,
    skip_upload: bool,
    read_budget: impl FnOnce() -> Option<SpareBudget>,
    mut retire: impl FnMut(Kind, Heap<T>),
) {
    let due = {
        let pools = table.lock().unwrap_or_else(|e| e.into_inner());
        due_idle_kinds(&pools, skip_kind, skip_upload, now)
    };
    if !due.iter().any(|&d| d) {
        return;
    }
    let budget = read_budget();
    let any_evictable = ALL_KINDS
        .into_iter()
        .any(|kind| due[kind as usize] && !should_retain_spare_under_budget(kind, budget));
    if !any_evictable {
        return;
    }
    let released = {
        let mut pools = table.lock().unwrap_or_else(|e| e.into_inner());
        trim_idle_pools(&mut pools, budget, skip_kind, skip_upload, now)
    };
    for (kind, heap) in released {
        retire(kind, heap);
    }
}

fn release_empty_heap_now(kind: Kind, heap: Heap) {
    let size = heap.slots.size;
    if crate::perf_flags::defer_empty_drops() {
        // Keep hostmem charged until `ReleasedHeap` drops on `xiaohu-reaper`.
        crate::host::release_later(
            crate::host::DeferredDropKind::Heap,
            vec![ReleasedHeap { kind, size, _heap: heap }],
            size,
        );
    } else {
        crate::hostmem::heap_of_pieces_gone(kind.place(), size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        drop(heap);
    }
}

fn release_idle_heap(kind: Kind, heap: Heap) {
    if kind == Kind::Brief {
        retire_brief_heap(heap);
        return;
    }
    release_empty_heap_now(kind, heap);
}

#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64, bool)> {
    take_inner(device, kind, len, TakeMode::AnyOrGrow)
}

#[track_caller]
fn take_inner(
    device: &ID3D12Device,
    kind: Kind,
    len: u64,
    mode: TakeMode,
) -> Option<(ID3D12Heap, usize, u64, bool)> {
    let alloc_off_frame = off_frame_for(kind);
    let buf_commit_pool = crate::perf_flags::buf_commit_pool();
    let shared_buf_pool = crate::perf_flags::shared_buf_pool();
    let grow_ahead_raw_pct = crate::perf_flags::heap_grow_ahead_watermark_pct();
    let grow_ahead_pct = if grow_ahead_manages(kind) { grow_ahead_raw_pct } else { 0 };
    let grow_ahead_on = grow_ahead_pct > 0;
    let keep_upload = crate::perf_flags::upload_heap_keep();
    let shared_dirty_mode = kind == Kind::Shared && shared_buf_pool && !buf_commit_pool;
    let refill_on = bg_refill_enabled_with_grow_ahead(
        kind,
        alloc_off_frame,
        buf_commit_pool,
        shared_buf_pool,
        grow_ahead_on,
    );
    let block = if refill_on { heap_size_for(kind, STEP) } else { 0 };
    let card_fast_pressure = grow_ahead_on
        && kind.is_card_side()
        && (crate::cardmem::trim_pressure_raw()
            || crate::cardmem::low_reserve_raw()
            || crate::cardmem::pressure_level() > 0
            || crate::cardmem::shared_or_commit_tight()
            || crate::commit_pressure::current() != crate::commit_pressure::CommitPressure::Normal);
    if mode == TakeMode::ExistingCleanNoWait {
        let (found, trigger_refill, trigger_scrub) = {
            let mut p = pools();
            let pool = &mut p[kind as usize];
            let (found, reclaimed) = pool.request_existing_only(len, shared_dirty_mode);
            let trigger_scrub = if shared_dirty_mode && (reclaimed || found.is_none()) && pool.has_dirty() && !pool.scrub_in_flight {
                pool.scrub_in_flight = true;
                true
            } else {
                false
            };
            let target_spares = if grow_ahead_on {
                pool.grow_ahead_target_spares(kind, Instant::now())
            } else {
                1
            };
            let trigger_refill = if refill_on
                && !card_fast_pressure
                && !upload_refill_backed_off(kind, keep_upload)
                && pool.needs_refill_with_grow_ahead_cap(
                    kind,
                    block,
                    alloc_off_frame,
                    buf_commit_pool,
                    shared_buf_pool,
                    grow_ahead_pct,
                    target_spares,
                ) {
                pool.refill_in_flight = true;
                true
            } else {
                false
            };
            (found, trigger_refill, trigger_scrub)
        };
        if trigger_scrub {
            dispatch_shared_scrub(device);
        }
        if trigger_refill {
            dispatch_refill(device, kind);
        }
        return found;
    }
    let coalesce_active =
        mode == TakeMode::AnyOrGrow && !crate::hitch::in_bg_alloc() && heap_make_coalesce();
    let create_and_install = |attempt: u64| -> Option<(ID3D12Heap, usize, u64, bool)> {
        let heap_size = heap_size_for(kind, len);
        let fg_create = !crate::hitch::in_bg_alloc();
        if fg_create {
            crate::alloc_bg::note_fg_heap_grow(kind.grow_kind(), heap_size);
        }
        let fg_t0 = ((grow_ahead_raw_pct > 0 || keep_upload) && fg_create).then(Instant::now);
        let made = create_heap_raw(device, kind, heap_size);
        if let Some(start) = fg_t0 {
            let elapsed_us = start.elapsed().as_micros().min(u64::MAX as u128) as u64;
            if keep_upload {
                note_waited_create(kind, heap_size, elapsed_us);
            }
            if grow_ahead_raw_pct > 0 {
                GROW_AHEAD_STATS[GA_FG_FALLBACK].fetch_add(1, Ordering::Relaxed);
                GROW_AHEAD_STATS[GA_FG_FALLBACK_US].fetch_add(elapsed_us, Ordering::Relaxed);
            }
        }
        let Some(heap) = made.as_ref().ok().and_then(|h| h.clone()) else {
            let error = made.err().map(|err| err.code());
            let notice = pools()[kind as usize].creation.failed(attempt, error, Instant::now);
            // Every time, not only when it is said: the caller asks for the
            // buffer alone next.
            if out_of_memory(error) {
                give_back_kept_uploads(heap_size);
            }
            match notice {
                Some(CreationNotice::OutOfMemory) => tracing::warn!(
                    kind = kind as usize,
                    cooldown = ?HEAP_RETRY_DELAY,
                    "out of memory creating a heap for placed buffers; pausing heap creation of this kind"
                ),
                Some(CreationNotice::Refused) => tracing::warn!(
                    kind = kind as usize,
                    ?error,
                    "no heap for placed buffers; disabling heap creation of this kind"
                ),
                None => (),
            }
            return None;
        };
        crate::made::at("heap of placed buffers", heap_size);
        crate::hostmem::heap_of_pieces(kind.place(), heap_size);
        crate::residency::set_heap(device, &heap, kind.residency_priority());
        crate::host::name(&heap, || "a heap of placed buffers".into());
        let mut slots = HeapSlots::new(heap_size);
        let fresh = slots.cut(0, heap_size, len);
        let made = Heap {
            heap: heap.clone(),
            slots,
            empty_since: None,
            pregrown: false,
        };
        let mut pools = pools();
        let pool = &mut pools[kind as usize];
        let number = match pool.heaps.iter().position(Option::is_none) {
            Some(i) => {
                pool.heaps[i] = Some(made);
                i
            }
            None => {
                pool.heaps.push(Some(made));
                pool.heaps.len() - 1
            }
        };
        let recovered = pool.creation.succeeded(attempt);
        let target_spares = if grow_ahead_on {
            let now = Instant::now();
            if fg_create {
                pool.note_grow_ahead_activity(now);
            }
            pool.grow_ahead_target_spares(kind, now)
        } else {
            1
        };
        let trigger_next = if refill_on
            && !card_fast_pressure
            && !upload_refill_backed_off(kind, keep_upload)
            && pool.needs_refill_with_grow_ahead_cap(
                kind,
                block,
                alloc_off_frame,
                buf_commit_pool,
                shared_buf_pool,
                grow_ahead_pct,
                target_spares,
            ) {
            pool.refill_in_flight = true;
            true
        } else {
            false
        };
        drop(pools);
        if recovered {
            tracing::info!(kind = kind as usize, "heap creation for placed buffers resumed");
        }
        if trigger_next {
            dispatch_refill(device, kind);
        }
        Some((heap, number, 0, fresh))
    };
    if coalesce_active {
        let mut trigger_scrub = false;
        let fast_hit = {
            let mut p = pools();
            let mut found = {
                let pool = &mut p[kind as usize];
                let (existing, reclaimed) = pool.request_existing_only(len, shared_dirty_mode);
                if shared_dirty_mode && reclaimed && pool.has_dirty() && !pool.scrub_in_flight {
                    pool.scrub_in_flight = true;
                    trigger_scrub = true;
                }
                if keep_upload && kind == Kind::Upload {
                    if reclaimed {
                        let now = Instant::now();
                        for h in pool.heaps.iter_mut().flatten() {
                            if h.empty() && h.empty_since.is_none() {
                                h.empty_since = Some(now);
                            }
                        }
                    }
                    sync_upload_empty_state(pool);
                }
                existing
            };
            if grow_ahead_on && found.is_none() && len <= block && p[kind as usize].refill_running {
                let wait_t0 = Instant::now();
                let deadline = wait_t0 + grow_ahead_coalesce_wait(kind);
                while p[kind as usize].refill_running {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    if rem.is_zero() {
                        break;
                    }
                    let (guard, timeout) = REFILL_DONE
                        .wait_timeout(p, rem)
                        .unwrap_or_else(|e| e.into_inner());
                    p = guard;
                    if timeout.timed_out() {
                        break;
                    }
                }
                let pool = &mut p[kind as usize];
                let (retry, reclaimed) = pool.request_existing_only(len, shared_dirty_mode);
                if shared_dirty_mode && reclaimed && pool.has_dirty() && !pool.scrub_in_flight {
                    pool.scrub_in_flight = true;
                    trigger_scrub = true;
                }
                if keep_upload && kind == Kind::Upload {
                    if reclaimed {
                        let now = Instant::now();
                        for h in pool.heaps.iter_mut().flatten() {
                            if h.empty() && h.empty_since.is_none() {
                                h.empty_since = Some(now);
                            }
                        }
                    }
                    sync_upload_empty_state(pool);
                }
                if retry.is_some() {
                    let waited_us = wait_t0.elapsed().as_micros().min(u64::MAX as u128) as u64;
                    GROW_AHEAD_STATS[GA_COALESCED].fetch_add(1, Ordering::Relaxed);
                    GROW_AHEAD_STATS[GA_COALESCED_US].fetch_add(waited_us, Ordering::Relaxed);
                }
                found = retry;
            }
            if let Some(hit) = found {
                let pool = &mut p[kind as usize];
                let target_spares = if grow_ahead_on {
                    pool.grow_ahead_target_spares(kind, Instant::now())
                } else {
                    1
                };
                let trigger = if refill_on
                    && !card_fast_pressure
                    && !upload_refill_backed_off(kind, keep_upload)
                    && pool.needs_refill_with_grow_ahead_cap(
                        kind,
                        block,
                        alloc_off_frame,
                        buf_commit_pool,
                        shared_buf_pool,
                        grow_ahead_pct,
                        target_spares,
                    ) {
                    pool.refill_in_flight = true;
                    true
                } else {
                    false
                };
                Some((hit, trigger))
            } else {
                None
            }
        };
        if trigger_scrub {
            dispatch_shared_scrub(device);
        }
        if let Some((hit, trigger_refill)) = fast_hit {
            if trigger_refill {
                dispatch_refill(device, kind);
            }
            return Some(hit);
        }
        // Run idle-spare reclamation strictly outside both `POOLS` and `MakerGate`,
        // preserving our `upload_keep` skip rule for `Kind::Upload`.
        let skip_upload_idle = keep_upload && upload_keep_active_for(sampled_free_ram());
        sweep_idle_before_grow(
            &POOLS,
            Instant::now(),
            Some(kind),
            skip_upload_idle,
            current_spare_budget,
            release_idle_heap,
        );
        let mut gate_scrub = false;
        let mut gate_refill = false;
        // The storage readers run below normal priority, and a burst of upload
        // heaps is theirs: normal while the others wait for this one.
        let _raised = (kind == Kind::Upload).then(crate::ceiling::raise_to_be_waited_for);
        let (taken, waited) = take_from_pool_maker(
            len,
            shared_dirty_mode,
            || PoolGuard { pools: pools(), kind: kind as usize },
            &MAKER_GATES[kind as usize],
            may_be_waited_for().then(|| heap_size_for(kind, len).saturating_sub(len)),
            |pool, found, reclaimed| {
                if shared_dirty_mode && reclaimed && pool.has_dirty() && !pool.scrub_in_flight {
                    pool.scrub_in_flight = true;
                    gate_scrub = true;
                }
                if keep_upload && kind == Kind::Upload {
                    if reclaimed {
                        let now = Instant::now();
                        for h in pool.heaps.iter_mut().flatten() {
                            if h.empty() && h.empty_since.is_none() {
                                h.empty_since = Some(now);
                            }
                        }
                    }
                    sync_upload_empty_state(pool);
                }
                let target_spares = if found && grow_ahead_on {
                    pool.grow_ahead_target_spares(kind, Instant::now())
                } else {
                    1
                };
                if found
                    && refill_on
                    && !card_fast_pressure
                    && !upload_refill_backed_off(kind, keep_upload)
                    && pool.needs_refill_with_grow_ahead_cap(
                        kind,
                        block,
                        alloc_off_frame,
                        buf_commit_pool,
                        shared_buf_pool,
                        grow_ahead_pct,
                        target_spares,
                    )
                {
                    pool.refill_in_flight = true;
                    gate_refill = true;
                }
            },
            create_and_install,
        );
        if keep_upload {
            note_waited_for_maker(waited);
        }
        if gate_scrub {
            dispatch_shared_scrub(device);
        }
        if gate_refill {
            dispatch_refill(device, kind);
        }
        return taken.map(|t| match t {
            MakerTaken::Existing(h, n, at, fresh) | MakerTaken::Created(h, n, at, fresh) => {
                (h, n, at, fresh)
            }
        });
    }
    let attempt = {
        let mut p = pools();
        let mut trigger_scrub = false;
        let first_req = {
            let pool = &mut p[kind as usize];
            let (req, reclaimed) = match mode {
                TakeMode::FreshOrGrow => (pool.request_fresh(len, Instant::now), false),
                TakeMode::AnyOrGrow => pool.request_with_reclaim(len, shared_dirty_mode, Instant::now),
                TakeMode::ExistingCleanNoWait => unreachable!(),
            };
            if shared_dirty_mode && reclaimed && pool.has_dirty() && !pool.scrub_in_flight {
                pool.scrub_in_flight = true;
                trigger_scrub = true;
            }
            if keep_upload && kind == Kind::Upload {
                if reclaimed {
                    let now = Instant::now();
                    for h in pool.heaps.iter_mut().flatten() {
                        if h.empty() && h.empty_since.is_none() {
                            h.empty_since = Some(now);
                        }
                    }
                }
                sync_upload_empty_state(pool);
            }
            req
        };
        let mut req = first_req;
        // Single-maker coalescing under `XIAOHU_HEAP_GROW_AHEAD`: when a
        // background refill of this kind is actively inside `CreateHeap`
        // (`refill_running`, not merely queued behind busy `alloc_bg` workers)
        // and its block size fits `len`, wait briefly for it rather than firing
        // a duplicate `CreateHeap` on the frame thread. Skip on `alloc_bg`
        // workers so a worker never blocks waiting on another refill.
        if grow_ahead_on
            && !crate::hitch::in_bg_alloc()
            && matches!(req, Some(HeapRequest::Grow(_)))
            && len <= block
            && p[kind as usize].refill_running
        {
            let wait_t0 = Instant::now();
            let deadline = wait_t0 + grow_ahead_coalesce_wait(kind);
            while p[kind as usize].refill_running {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if rem.is_zero() {
                    break;
                }
                let (guard, timeout) = REFILL_DONE
                    .wait_timeout(p, rem)
                    .unwrap_or_else(|e| e.into_inner());
                p = guard;
                if timeout.timed_out() {
                    break;
                }
            }
            let retry_req = {
                let pool = &mut p[kind as usize];
                if let Some(HeapRequest::Grow(attempt)) = &req {
                    pool.creation.handed_back(*attempt, Instant::now);
                }
                let (r, reclaimed) = match mode {
                    TakeMode::FreshOrGrow => (pool.request_fresh(len, Instant::now), false),
                    TakeMode::AnyOrGrow => pool.request_with_reclaim(len, shared_dirty_mode, Instant::now),
                    TakeMode::ExistingCleanNoWait => unreachable!(),
                };
                if shared_dirty_mode && reclaimed && pool.has_dirty() && !pool.scrub_in_flight {
                    pool.scrub_in_flight = true;
                    trigger_scrub = true;
                }
                if keep_upload && kind == Kind::Upload {
                    if reclaimed {
                        let now = Instant::now();
                        for h in pool.heaps.iter_mut().flatten() {
                            if h.empty() && h.empty_since.is_none() {
                                h.empty_since = Some(now);
                            }
                        }
                    }
                    sync_upload_empty_state(pool);
                }
                r
            };
            if matches!(retry_req, Some(HeapRequest::Existing(..))) {
                let waited_us = wait_t0.elapsed().as_micros().min(u64::MAX as u128) as u64;
                GROW_AHEAD_STATS[GA_COALESCED].fetch_add(1, Ordering::Relaxed);
                GROW_AHEAD_STATS[GA_COALESCED_US].fetch_add(waited_us, Ordering::Relaxed);
            }
            // Always adopt `retry_req`, including `None` when `refill_from_bg`
            // just transitioned `pool.creation` into OOM `Cooling` or `Refused`.
            req = retry_req;
        }
        let Some(req) = req else {
            drop(p);
            if trigger_scrub {
                dispatch_shared_scrub(device);
            }
            return None;
        };
        match req {
            HeapRequest::Existing(heap, number, at, fresh) => {
                let pool = &mut p[kind as usize];
                let target_spares = if grow_ahead_on {
                    pool.grow_ahead_target_spares(kind, Instant::now())
                } else {
                    1
                };
                let trigger = if refill_on
                    && !card_fast_pressure
                    && !upload_refill_backed_off(kind, keep_upload)
                    && pool.needs_refill_with_grow_ahead_cap(
                        kind,
                        block,
                        alloc_off_frame,
                        buf_commit_pool,
                        shared_buf_pool,
                        grow_ahead_pct,
                        target_spares,
                    ) {
                    pool.refill_in_flight = true;
                    true
                } else {
                    false
                };
                drop(p);
                if trigger_scrub {
                    dispatch_shared_scrub(device);
                }
                if trigger {
                    dispatch_refill(device, kind);
                }
                return Some((heap, number, at, fresh));
            }
            HeapRequest::Grow(attempt) => {
                drop(p);
                if trigger_scrub {
                    dispatch_shared_scrub(device);
                }
                attempt
            }
        }
    };
    // Before creating a new heap, reclaim any other kind's empty spare that
    // has been continuously idle for at least `SPARE_IDLE` and is disallowed
    // by `cardmem`. Lock order: `POOLS` is not held here; `cardmem::snapshot()`
    // and heap release happen strictly outside `POOLS`.
    handed_back_on_unwind(
        || {
            let skip_upload_idle = keep_upload && upload_keep_active_for(sampled_free_ram());
            sweep_idle_before_grow(
                &POOLS,
                Instant::now(),
                Some(kind),
                skip_upload_idle,
                current_spare_budget,
                release_idle_heap,
            );
            create_and_install(attempt)
        },
        || pools()[kind as usize].creation.handed_back(attempt, Instant::now),
    )
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: usize, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// Skips speculative background pre-allocation of card-side buffer heaps while
/// `XIAOHU_VRAM_WATERMARKS` `low_reserve` is active.
#[inline]
fn should_skip_card_refill(kind: Kind, low_reserve: bool) -> bool {
    kind.is_card_side() && low_reserve
}

#[allow(clippy::too_many_arguments)]
fn should_release_empty_spare_with_watermarks(
    kind: usize,
    idle: Option<Duration>,
    low_ram: bool,
    alloc_off_frame: bool,
    buf_commit_pool: bool,
    shared_buf_pool: bool,
    kept_one: bool,
    vram_headroom_ok: bool,
    ram_headroom_ok: bool,
    trim_pressure: bool,
) -> bool {
    if trim_pressure && kind_from_index(kind).is_some_and(Kind::is_card_side) {
        return true;
    }
    should_release_empty_spare(
        kind,
        idle,
        low_ram,
        alloc_off_frame,
        buf_commit_pool,
        shared_buf_pool,
        kept_one,
        vram_headroom_ok,
        ram_headroom_ok,
    )
}

#[allow(clippy::too_many_arguments)]
fn should_release_empty_spare(
    kind: usize,
    idle: Option<Duration>,
    low_ram: bool,
    alloc_off_frame: bool,
    buf_commit_pool: bool,
    shared_buf_pool: bool,
    kept_one: bool,
    vram_headroom_ok: bool,
    ram_headroom_ok: bool,
) -> bool {
    let parsed = kind_from_index(kind);
    let card_side = parsed.is_some_and(Kind::is_card_side);
    let pc_under_pressure = !card_side && low_ram;
    let managed = parsed.is_some_and(|k| {
        bg_refill_enabled_for(k, alloc_off_frame, buf_commit_pool, shared_buf_pool)
    });
    if !managed {
        let idle_limit = if parsed == Some(Kind::Brief) { BRIEF_IDLE } else { SPARE_IDLE };
        return pc_under_pressure || idle.is_some_and(|d| d >= idle_limit);
    }
    if kept_one {
        return true;
    }
    if card_side {
        !vram_headroom_ok
    } else {
        low_ram || !ram_headroom_ok
    }
}

/// Whether an empty heap beside the one its kind keeps goes in a sweep, whatever makes its
/// spares: on Intel cards alone. Elsewhere such a heap goes in `put_back`, with its last piece;
/// there that piece comes back later, once the card is done with it, and the heap stayed for
/// 15 s, or for good. Not one of the last seconds: the next burst would make it again, on a
/// frame's thread.
fn second_spare_rests(kept_one: bool, idle: Option<Duration>) -> bool {
    kept_one && idle.is_some_and(|d| d >= crate::upload_keep::HOLD)
}

/// Outcome of evaluating an idle empty spare heap under `XIAOHU_HEAP_GROW_AHEAD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GrowAheadRelease {
    Keep,
    ReleaseExcess,
    ReleaseBurst,
    ReleasePressure,
    ReleaseIdle,
}

/// Pure release rule for empty spare heaps under `XIAOHU_HEAP_GROW_AHEAD`:
/// - Spares go under card, RAM, shared-memory or commit pressure once idle for
///   [`crate::upload_keep::HOLD`] (`ReleasePressure`): one used a moment ago
///   would be made again by the next burst, on a frame thread.
/// - Any 2nd (burst) spare goes likewise if burst headroom tightens, and at
///   once when burst mode cools back to `target_spares == 1` (`ReleaseBurst`).
/// - Any spare above `target_spares` drops immediately (`ReleaseExcess`).
/// - Any spare idle for `SPARE_IDLE` (`15 s`) while active pool usage no longer
///   needs it (`spare_unneeded`) is released (`ReleaseIdle`).
///
/// `kept_count` and `target_spares` count whole heaps: the parts of one
/// (`XIAOHU_HEAP_PARTS`) are no burst's second.
#[allow(clippy::too_many_arguments)]
fn should_release_grow_ahead_spare_capped(
    kind: Kind,
    idle: Option<Duration>,
    kept_count: usize,
    target_spares: usize,
    card_grow_ok: bool,
    pc_headroom_ok: bool,
    burst_headroom_ok: bool,
    spare_unneeded: bool,
) -> GrowAheadRelease {
    let held = idle.is_none_or(|d| d < crate::upload_keep::HOLD);
    let room = if kind.is_card_side() { card_grow_ok } else { pc_headroom_ok };
    if !room && !held {
        return GrowAheadRelease::ReleasePressure;
    }
    if kept_count >= target_spares {
        if target_spares == 1 && kept_count == 1 {
            return GrowAheadRelease::ReleaseBurst;
        }
        return GrowAheadRelease::ReleaseExcess;
    }
    if kept_count >= 1 && !burst_headroom_ok && !held {
        return GrowAheadRelease::ReleasePressure;
    }
    if spare_unneeded && idle.is_some_and(|d| d >= SPARE_IDLE) {
        return GrowAheadRelease::ReleaseIdle;
    }
    GrowAheadRelease::Keep
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn should_release_grow_ahead_spare(
    kind: Kind,
    idle: Option<Duration>,
    kept_one: bool,
    card_grow_ok: bool,
    pc_headroom_ok: bool,
    spare_unneeded: bool,
) -> GrowAheadRelease {
    if kept_one {
        return GrowAheadRelease::ReleaseExcess;
    }
    should_release_grow_ahead_spare_capped(
        kind,
        idle,
        0,
        1,
        card_grow_ok,
        pc_headroom_ok,
        true,
        spare_unneeded,
    )
}

/// A piece free again: joined with the free pieces beside it (or routed into
/// the off-frame dirty-scrub queue for `Kind::Shared` under standalone
/// `XIAOHU_SHARED_BUF_POOL`). A heap it leaves empty is released unless it is
/// its kind's spare, and even an empty spare is released once idle for
/// [`SPARE_IDLE`] (15 s) or when available physical RAM drops below
/// [`LOW_AVAIL_RAM`] (2 GiB).
fn put_back(kind: usize, heap: usize, at: u64, len: u64) {
    let now = Instant::now();
    let free_ram = sampled_free_ram();
    let low_ram = free_ram.is_some_and(|avail| avail < LOW_AVAIL_RAM);
    let trim_pressure = crate::cardmem::trim_pressure() || crate::vram_stock::should_trim_spares();
    let alloc_off_frame = crate::perf_flags::alloc_off_frame();
    let buf_commit_pool = crate::perf_flags::buf_commit_pool();
    let shared_buf_pool = crate::perf_flags::shared_buf_pool();
    let grow_ahead_on = crate::perf_flags::heap_grow_ahead();
    let keep_upload = crate::perf_flags::upload_heap_keep();
    let keep_upload_active = keep_upload && upload_keep_active_for(free_ram);
    let mut late: Vec<Heap> = Vec::new();
    let shared_dirty_on = shared_buf_pool && !buf_commit_pool;
    let upload_ahead = crate::perf_flags::upload_heap_ahead();
    let entry_until = ENTRY_UNTIL_US.load(Ordering::Relaxed);
    let entry = entry_now();
    let stock = stock_now(free_ram);
    let any_managed =
        alloc_off_frame || buf_commit_pool || shared_buf_pool || grow_ahead_on || upload_ahead;
    let safe_retire = crate::intelgen::intel_heap_retire();
    let (started, finished) = if safe_retire {
        crate::host::submissions()
    } else {
        (0, 0)
    };
    let do_sweep = {
        static LAST_SWEEP_US: AtomicU64 = AtomicU64::new(0);
        let now_us = crate::host::now_us();
        let prev = LAST_SWEEP_US.load(Ordering::Relaxed);
        (prev == 0 || now_us.saturating_sub(prev) >= 2_000_000)
            && LAST_SWEEP_US
                .compare_exchange(prev, now_us.max(1), Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
    };
    let (vram_headroom_ok, ram_headroom_ok) = if do_sweep && any_managed {
        (
            crate::alloc_bg::vram_headroom_allows(0),
            !low_ram && crate::alloc_bg::ram_headroom_allows(0),
        )
    } else {
        (true, !low_ram)
    };
    let card_input = if grow_ahead_on && do_sweep {
        Some(CardPressureInput::sample_for(0))
    } else {
        None
    };
    let card_grow_ok = card_input.is_none_or(|inp| card_grow_ahead_allowed(inp, 0));
    let card_burst_ok = card_input
        .is_none_or(|inp| card_grow_ahead_burst_allowed(inp, room_ahead(Kind::Card)));
    let ga_tight = if grow_ahead_on {
        crate::cardmem::shared_or_commit_tight()
    } else {
        false
    };
    let ga_commit = if grow_ahead_on {
        crate::commit_pressure::current()
    } else {
        crate::commit_pressure::CommitPressure::Normal
    };
    let pc_grow_ok = if grow_ahead_on {
        pc_grow_ahead_allowed(free_ram, 0, ga_tight, ga_commit)
    } else {
        ram_headroom_ok
    };
    let pc_burst_ok = if grow_ahead_on {
        pc_grow_ahead_allowed(
            free_ram,
            room_ahead(Kind::Upload).saturating_mul(2),
            ga_tight,
            ga_commit,
        )
    } else {
        false
    };
    let (released, ga_released, trigger_scrub, ga_idle_rel, ga_burst_rel, ga_press_rel): (
        Vec<(usize, Heap)>,
        Vec<(Kind, Heap)>,
        bool,
        u64,
        u64,
        u64,
    ) = {
        let mut pools = pools();
        let mut out = Vec::new();
        let mut ga_out = Vec::new();
        let mut ga_idle = 0u64;
        let mut ga_burst = 0u64;
        let mut ga_press = 0u64;
        {
            let pool = &mut pools[kind];
            let to_dirty = kind == Kind::Shared as usize && shared_dirty_on;
            let (became_empty, has_unusable) = if let Some(Some(h)) = pool.heaps.get_mut(heap) {
                if safe_retire {
                    if to_dirty {
                        h.slots.retire_dirty(at, len, started, finished);
                    } else {
                        h.slots.retire(at, len, started, finished);
                    }
                } else if to_dirty {
                    h.slots.give_dirty(at, len);
                } else {
                    h.slots.give(at, len);
                }
                if h.empty() {
                    h.empty_since = Some(now);
                    (true, h.slots.has_unusable())
                } else {
                    (false, false)
                }
            } else {
                (false, false)
            };
            if became_empty && keep_upload_active && kind == Kind::Upload as usize {
                if has_unusable && let Some(h) = pool.heaps[heap].take() {
                    late.push(h);
                }
            } else if became_empty {
                let parsed_kind = kind_from_index(kind);
                let card_side = parsed_kind.is_some_and(Kind::is_card_side);
                let ga_kind = parsed_kind.filter(|&pk| grow_ahead_manages(pk));
                let ahead = ga_kind.map_or(1, |pk| pool.grow_ahead_target_spares(pk, now));
                let ga_target =
                    empties_kept_beside(ahead, parsed_kind, entry, stock) * parsed_kind.map_or(1, parts_of);
                let empty_total = pool.empty_heap_count();
                let over_empty_cap = empty_total > ga_target;
                let release_now = has_unusable
                    || over_empty_cap
                    || (!card_side && low_ram)
                    || (card_side && trim_pressure);
                if release_now && let Some(h) = pool.heaps[heap].take() {
                    if let Some(pk) = ga_kind {
                        ga_out.push((pk, h));
                    } else {
                        out.push((kind, h));
                    }
                }
            }
        }
        if do_sweep {
            for (k, pool) in pools.iter_mut().enumerate() {
                if keep_upload_active && k == Kind::Upload as usize {
                    continue;
                }
                let k_dirty = k == Kind::Shared as usize && shared_dirty_on;
                let parsed_k = kind_from_index(k);
                let ga_managed_k = parsed_k.is_some_and(grow_ahead_manages);
                let spare_unneeded = if ga_managed_k {
                    let block_k = parsed_k.map_or(HEAP, |pk| heap_size_for(pk, STEP));
                    pool.spare_unneeded_when_idle(block_k)
                } else {
                    false
                };
                let ga_target_k = if ga_managed_k {
                    let ahead = parsed_k.map_or(1, |pk| pool.grow_ahead_target_spares(pk, now));
                    empties_kept_beside(ahead, parsed_k, entry, stock) * parsed_k.map_or(1, parts_of)
                } else {
                    1
                };
                let ga_burst_ok_k = match parsed_k {
                    Some(Kind::Card) => card_burst_ok && !trim_pressure,
                    Some(Kind::Upload) => pc_burst_ok,
                    _ => false,
                };
                let mut kept_count = 0usize;
                for slot in &mut pool.heaps {
                    if safe_retire && let Some(h) = slot.as_mut() {
                        if h.slots.has_retired() {
                            let _ = h.slots.reclaim_to(finished, k_dirty);
                        }
                        if h.empty() && h.empty_since.is_none() {
                            h.empty_since = Some(now);
                        }
                    }
                    let should_release = slot.as_ref().is_some_and(|h| {
                        if !h.empty() {
                            return false;
                        }
                        if h.slots.has_unusable() {
                            return true;
                        }
                        let idle = h.empty_since.map(|t| now.saturating_duration_since(t));
                        let release = if let Some(pk) = parsed_k.filter(|_| ga_managed_k) {
                            match should_release_grow_ahead_spare_capped(
                                pk,
                                idle,
                                kept_count / parts_of(pk),
                                ga_target_k / parts_of(pk),
                                card_grow_ok && !trim_pressure,
                                pc_grow_ok,
                                ga_burst_ok_k,
                                spare_unneeded,
                            ) {
                                GrowAheadRelease::Keep => false,
                                GrowAheadRelease::ReleaseExcess => true,
                                GrowAheadRelease::ReleaseBurst => {
                                    ga_burst += 1;
                                    true
                                }
                                GrowAheadRelease::ReleasePressure => {
                                    ga_press += 1;
                                    true
                                }
                                GrowAheadRelease::ReleaseIdle => {
                                    ga_idle += 1;
                                    true
                                }
                            }
                        } else {
                            let kept_one =
                                kept_count >= empties_kept(parsed_k, entry, stock) * parsed_k.map_or(1, parts_of);
                            (safe_retire && second_spare_rests(kept_one, idle))
                                || should_release_empty_spare_with_watermarks(
                                    k,
                                    idle,
                                    low_ram,
                                    parsed_k.is_some_and(|pk| off_frame_with(pk, alloc_off_frame, upload_ahead || stock > 0)),
                                    buf_commit_pool,
                                    shared_buf_pool,
                                    kept_one,
                                    vram_headroom_ok,
                                    ram_headroom_ok,
                                    trim_pressure,
                                )
                        };
                        if !release {
                            kept_count += 1;
                        }
                        release
                    });
                    if should_release && let Some(h) = slot.take() {
                        if let Some(pk) = parsed_k.filter(|_| ga_managed_k) {
                            ga_out.push((pk, h));
                        } else {
                            out.push((k, h));
                        }
                    }
                }
            }
        }
        if keep_upload && (kind == Kind::Upload as usize || do_sweep) {
            sync_upload_empty_state(&pools[Kind::Upload as usize]);
        }
        let trigger_scrub = if shared_dirty_on {
            let shared_pool = &mut pools[Kind::Shared as usize];
            if shared_pool.has_dirty() && !shared_pool.scrub_in_flight {
                shared_pool.scrub_in_flight = true;
                true
            } else {
                false
            }
        } else {
            false
        };
        (out, ga_out, trigger_scrub, ga_idle, ga_burst, ga_press)
    };
    if ga_idle_rel > 0 {
        GROW_AHEAD_STATS[GA_RELEASED_IDLE].fetch_add(ga_idle_rel, Ordering::Relaxed);
    }
    if ga_burst_rel > 0 {
        GROW_AHEAD_STATS[GA_RELEASED_BURST].fetch_add(ga_burst_rel, Ordering::Relaxed);
    }
    if ga_press_rel > 0 {
        GROW_AHEAD_STATS[GA_RELEASED_PRESSURE].fetch_add(ga_press_rel, Ordering::Relaxed);
    }
    // Dropped outside the lock: the host's release of each heap.
    release_uploads_off_thread(late, false);
    let mut wm_card_bytes = 0u64;
    for (pk, h) in ga_released {
        if trim_pressure && pk.is_card_side() {
            wm_card_bytes = wm_card_bytes.saturating_add(h.slots.size);
        }
        release_grow_ahead_heap_off_thread(pk, h);
    }
    for (k, h) in released {
        let size = h.slots.size;
        let parsed = kind_from_index(k);
        if trim_pressure && parsed.is_some_and(Kind::is_card_side) {
            wm_card_bytes = wm_card_bytes.saturating_add(size);
        }
        if parsed == Some(Kind::Brief) {
            retire_brief_heap(h);
            continue;
        }
        if parsed == Some(Kind::Upload) && keep_upload {
            release_uploads_off_thread(vec![h], false);
            continue;
        }
        let place = parsed.map_or(crate::hostmem::Place::Pc, Kind::place);
        if safe_retire && let Some(kind) = parsed {
            // Never destroy the backing ID3D12Heap re-entrantly inside
            // Piece::release (~ID3D12Resource).
            let_go(ReleasedHeap { kind, size, _heap: h }, started > finished);
        } else if parsed == Some(Kind::Card) && (entry_until != 0 || parts_of(Kind::Card) > 1) {
            // One made for a world that did not need it goes a few seconds
            // into play, and this is a frame thread as often as not. Heaps of
            // 32 MiB fall empty many times as often as those of 128 MiB.
            crate::host::drop_later(ReleasedHeap { kind: Kind::Card, size, _heap: h });
        } else if let Some(kind) = parsed {
            release_empty_heap_now(kind, h);
        } else {
            crate::hostmem::heap_of_pieces_gone(place, size);
            COUNT[3].fetch_add(1, Ordering::Relaxed);
            drop(h);
        }
    }
    if wm_card_bytes > 0 {
        crate::cardmem::note_watermark_saved(
            crate::cardmem::WatermarkConsumer::Heaps,
            wm_card_bytes,
        );
    }
    if trigger_scrub {
        if let Some(host) = crate::host::host_if_initialized() {
            dispatch_shared_scrub(&host.device);
        } else {
            pools()[Kind::Shared as usize].scrub_in_flight = false;
        }
    }
}

// Keep the bytes charged until retirement, even after the slot has been reused.
struct ReleasedHeap {
    kind: Kind,
    size: u64,
    _heap: Heap,
}

impl Drop for ReleasedHeap {
    fn drop(&mut self) {
        crate::hostmem::heap_of_pieces_gone(self.kind.place(), self.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
    }
}

fn retire_brief_heap(heap: Heap) {
    retire_idle_heap(Kind::Brief, heap);
}

fn retire_idle_heap(kind: Kind, heap: Heap) {
    let size = heap.slots.size;
    // List holds protect individual pieces through completion. The idle
    // timer and budget only select spares. Every idle spare goes through
    // the submission gate outside POOLS, since retire can drop inline.
    crate::host::retire_release(size as usize, ReleasedHeap { kind, size, _heap: heap });
}

/// Called once a second during presentation. Under opt-in live commit pressure
/// (`XIAOHU_COMMIT_PRESSURE_LIVE=1`), expires continuously idle empty spares
/// across all kinds after [`pressure_idle_limit`]. Otherwise sweeps
/// `Kind::Brief` once `XIAOHU_CARD_SPLIT=1` is active and grow-ahead spares
/// when `XIAOHU_HEAP_GROW_AHEAD` is enabled.
pub(crate) fn second(now: Instant) {
    if crate::perf_flags::upload_heap_keep() {
        sweep_kept_uploads(now);
    }
    if crate::perf_flags::heap_grow_ahead() {
        sweep_grow_ahead_spares(now);
    }
    if crate::commit_pressure::live_enabled() {
        let pressure = crate::commit_pressure::current();
        if pressure_idle_limit(pressure).is_some() {
            sweep_pressure_spares(&POOLS, now, pressure, retire_idle_heap);
            return;
        }
    }
    if CARD_SPLIT.get() == Some(&true) {
        sweep_brief(&POOLS, now, retire_brief_heap);
    }
}

/// Upload heaps released by [`release_uploads_off_thread`] since the start.
static KEPT_RELEASED: AtomicU64 = AtomicU64::new(0);

/// On drop, forwards the owned value to `sink` instead of dropping it inline.
/// Used under `intel_heap_retire()` with `host::retire` so neither an inline
/// retirement nor `bury_within` on the submit/relay thread ever runs
/// `ID3D12Heap::Release()` synchronously or re-entrantly inside `Piece::release`.
struct DeferDrop<T, F: FnOnce(T)>(Option<(T, F)>);

impl<T, F: FnOnce(T)> DeferDrop<T, F> {
    fn new(value: T, sink: F) -> Self {
        Self(Some((value, sink)))
    }
}

impl<T, F: FnOnce(T)> Drop for DeferDrop<T, F> {
    fn drop(&mut self) {
        if let Some((value, sink)) = self.0.take() {
            sink(value);
        }
    }
}

/// Lets `gone` go on `xiaohu-drop`, behind the submissions that run now if any do
/// (`in_flight`). Its release never runs on the caller's thread, which may stand in the driver's
/// own release of a resource, nor on the one that submits: both `host::retire` and what drops
/// its queue only pass it on.
fn let_go<T: 'static>(gone: T, in_flight: bool) {
    let_go_with(gone, in_flight, crate::host::retire, crate::host::drop_later);
}

/// [`let_go`] with who retires and who drops given.
fn let_go_with<T, S: FnOnce(T)>(gone: T, in_flight: bool, retire: impl FnOnce(DeferDrop<T, S>), drop_later: S) {
    if in_flight {
        retire(DeferDrop::new(gone, drop_later));
    } else {
        drop_later(gone);
    }
}

/// Whether a creation failed for want of memory.
fn out_of_memory(error: Option<HRESULT>) -> bool {
    error == Some(HRESULT(crate::object::E_OUTOFMEMORY))
}

/// Takes every empty heap out of `pool`, the longest idle first: those the
/// thread that was refused `need` bytes frees itself, so that asking again
/// finds the memory free, and the rest.
fn take_for_refusal<T: Clone>(pool: &mut Pool<T>, need: u64, now: Instant) -> (Vec<Heap<T>>, Vec<Heap<T>>) {
    let mut empties = pool.empties(now);
    empties.sort_by_key(|e| (std::cmp::Reverse(e.idle), e.number));
    let mut sum = 0u64;
    let here = empties
        .iter()
        .take_while(|e| {
            let more = sum < need;
            sum = sum.saturating_add(e.size);
            more
        })
        .count();
    let numbers: Vec<usize> = empties.iter().map(|e| e.number).collect();
    let (here, later) = numbers.split_at(here);
    (pool.take_numbers(here), pool.take_numbers(later))
}

/// The system refused `need` bytes (0: not known): every empty upload heap
/// goes, whatever its age. As many as make up `need`, one at least, are freed
/// before this returns, on this thread, as it asks again next and the drop
/// thread may be behind; the rest go on `xiaohu-drop`. Whether any was freed
/// here. Called with `POOLS` released.
pub(crate) fn give_back_kept_uploads(need: u64) -> bool {
    if !crate::perf_flags::upload_heap_keep() {
        return false;
    }
    let (mut here, mut later) = {
        let mut pools = pools();
        let pool = &mut pools[Kind::Upload as usize];
        let taken = take_for_refusal(pool, need.max(1), Instant::now());
        sync_upload_empty_state(pool);
        taken
    };
    if here.is_empty() {
        return false;
    }
    let mb = |heaps: &[Heap]| heaps.iter().map(|h| h.slots.size).sum::<u64>() >> 20;
    if uploads_in_flight() {
        // They wait for the submissions running: nothing is free for a second try.
        later.append(&mut here);
    }
    tracing::info!(
        freed = here.len(),
        freed_mb = mb(&here),
        later = later.len(),
        later_mb = mb(&later),
        "out of memory: empty upload heaps given back"
    );
    let freed = !here.is_empty();
    for heap in here {
        KEPT_RELEASED.fetch_add(1, Ordering::Relaxed);
        drop(ReleasedHeap { kind: Kind::Upload, size: heap.slots.size, _heap: heap });
    }
    release_uploads_off_thread(later, true);
    freed
}

/// `make`, and once more where the system refused it for want of memory and
/// [`give_back_kept_uploads`] freed some. `need` (its bytes) is asked only then.
pub(crate) fn again_if_refused<R>(
    need: impl FnOnce() -> u64,
    make: impl FnMut() -> windows::core::Result<R>,
) -> windows::core::Result<R> {
    again_after(make, || give_back_kept_uploads(need()))
}

fn again_after<R>(
    mut make: impl FnMut() -> windows::core::Result<R>,
    give_back: impl FnOnce() -> bool,
) -> windows::core::Result<R> {
    match make() {
        Err(e) if out_of_memory(Some(e.code())) && give_back() => make(),
        made => made,
    }
}

/// Whether empty upload heaps must wait for submissions that still run.
fn uploads_in_flight() -> bool {
    crate::intelgen::intel_heap_retire() && {
        let (started, finished) = crate::host::submissions();
        started > finished
    }
}

/// Lets empty upload heaps go on `xiaohu-drop`, never synchronously on the
/// caller or submit/relay thread. Called with `POOLS` released.
fn release_uploads_off_thread(heaps: Vec<Heap>, count_late: bool) {
    if heaps.is_empty() {
        return;
    }
    let in_flight = uploads_in_flight();
    for heap in heaps {
        if count_late {
            KEPT_RELEASED.fetch_add(1, Ordering::Relaxed);
        }
        let_go(ReleasedHeap { kind: Kind::Upload, size: heap.slots.size, _heap: heap }, in_flight);
    }
}

/// Releases the upload heaps [`crate::upload_keep::due`] names, at most once a
/// second: driven both by [`second`] during play and by the pipelines'
/// progress thread so `< 1 GiB` eviction still advances during loading with no
/// presents. Does no memory query and takes no lock when no empty (or
/// retiring) upload heaps exist, or when free RAM is above the reserve.
pub(crate) fn sweep_kept_uploads(now: Instant) {
    if !crate::perf_flags::upload_heap_keep() {
        return;
    }
    if UPLOAD_EMPTY_COUNT.load(Ordering::Relaxed) == 0
        && !UPLOAD_HAS_RETIRED.load(Ordering::Relaxed)
    {
        return;
    }
    static LAST_US: AtomicU64 = AtomicU64::new(0);
    let now_us = crate::host::now_us().max(1);
    let prev = LAST_US.load(Ordering::Relaxed);
    if (prev != 0 && now_us.saturating_sub(prev) < 900_000)
        || LAST_US.compare_exchange(prev, now_us, Ordering::Relaxed, Ordering::Relaxed).is_err()
    {
        return;
    }
    let free_ram = refresh_free_ram();
    let memory = upload_keep_memory(free_ram);
    if crate::upload_keep::uses_legacy(memory) {
        return;
    }
    let ahead = upload_ahead_though_short(Kind::Upload, free_ram);
    let released = {
        let mut pools = pools();
        let pool = &mut pools[Kind::Upload as usize];
        if crate::intelgen::intel_heap_retire() {
            pool.reclaim_retired();
        }
        for h in pool.heaps.iter_mut().flatten() {
            if h.empty() && h.empty_since.is_none() {
                h.empty_since = Some(now);
            }
        }
        let due = crate::upload_keep::due_beside_one_ahead(
            &pool.empties(now),
            memory,
            parts_of(Kind::Upload),
            ahead,
        );
        let taken = pool.take_numbers(&due);
        sync_upload_empty_state(pool);
        taken
    };
    release_uploads_off_thread(released, true);
}

/// Heaps of placed buffers made by a thread that waited for them (any but the
/// allocation workers) since the last report: count by kind, bytes,
/// microseconds, the longest.
static WAITED: [AtomicU64; KIND_COUNT] = [const { AtomicU64::new(0) }; KIND_COUNT];
static WAITED_BYTES: AtomicU64 = AtomicU64::new(0);
static WAITED_US: AtomicU64 = AtomicU64::new(0);
static WAITED_MAX_US: AtomicU64 = AtomicU64::new(0);
/// Running total of microseconds spent creating heaps on frame threads since
/// the start (never reset by [`waited_creates_line`], read by [`crate::hitch_light`]).
static WAITED_US_TOTAL: AtomicU64 = AtomicU64::new(0);

fn note_waited_create(kind: Kind, bytes: u64, us: u64) {
    WAITED[kind as usize].fetch_add(1, Ordering::Relaxed);
    WAITED_BYTES.fetch_add(bytes, Ordering::Relaxed);
    WAITED_US.fetch_add(us, Ordering::Relaxed);
    WAITED_MAX_US.fetch_max(us, Ordering::Relaxed);
    WAITED_US_TOTAL.fetch_add(us, Ordering::Relaxed);
}

/// Threads that waited while another made a heap ([`heap_make_coalesce`]),
/// whether they took a part of it or made the next themselves, since the last
/// report: count, microseconds of the longest.
static WAITED_FOR_MAKER: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Counted with the time spent making heaps, so that a long frame names its
/// cause as before (`crate::hitch_light`, `crate::long_frames`).
fn note_waited_for_maker(took: Duration) {
    let us = took.as_micros().min(u64::MAX as u128) as u64;
    // (Less: a part came back or was there after all.)
    if us < 1_000 {
        return;
    }
    WAITED_FOR_MAKER[0].fetch_add(1, Ordering::Relaxed);
    WAITED_FOR_MAKER[1].fetch_max(us, Ordering::Relaxed);
    WAITED_US_TOTAL.fetch_add(us, Ordering::Relaxed);
}

fn format_waited_for_maker([threads, longest_us]: [u64; 2]) -> String {
    if threads == 0 {
        return String::new();
    }
    format!("; {threads} threads waited for one being made, the longest {:.1} ms", longest_us as f64 / 1000.0)
}

/// Microseconds spent creating buffer heaps on frame threads since the start
/// (when `XIAOHU_UPLOAD_HEAP_KEEP` is on, default on).
pub(crate) fn waited_creates_us_total() -> u64 {
    WAITED_US_TOTAL.load(Ordering::Relaxed)
}

/// Empty upload heaps released late since the start.
pub(crate) fn kept_released_so_far() -> u64 {
    KEPT_RELEASED.load(Ordering::Relaxed)
}

fn format_waited_creates_line(
    by_kind: [u64; KIND_COUNT],
    [bytes, us, max_us]: [u64; 3],
    free_ram: Option<u64>,
    [kept, kept_bytes, released]: [u64; 3],
) -> String {
    format!(
        "  heaps made on a frame thread: +{} ({} MB) in {:.1} ms, the longest {:.1} ms (card={} upload={} readback={} \
         shared={} gpu_upload={}); free memory {} MB; empty upload heaps kept {kept} ({} MB), {released} released late so far",
        by_kind.iter().sum::<u64>(),
        bytes >> 20,
        us as f64 / 1000.0,
        max_us as f64 / 1000.0,
        by_kind[Kind::Card as usize] + by_kind[Kind::Brief as usize],
        by_kind[Kind::Upload as usize],
        by_kind[Kind::ReadBack as usize],
        by_kind[Kind::Shared as usize],
        by_kind[Kind::GpuUpload as usize],
        free_ram.map_or_else(|| "?".into(), |b| (b >> 20).to_string()),
        kept_bytes >> 20,
    )
}

/// One line in the 5-second report, only when `XIAOHU_UPLOAD_HEAP_KEEP` is on
/// and such heaps were made since the last report. Lock-free.
pub(crate) fn waited_creates_line() {
    if !crate::perf_flags::upload_heap_keep() {
        return;
    }
    // (Those that waited may be told of a report later than the heap was.)
    if !WAITED.iter().chain(&WAITED_FOR_MAKER).any(|c| c.load(Ordering::Relaxed) != 0) {
        return;
    }
    let by_kind: [u64; KIND_COUNT] = std::array::from_fn(|k| WAITED[k].swap(0, Ordering::Relaxed));
    let waited = [0, 1].map(|n| WAITED_FOR_MAKER[n].swap(0, Ordering::Relaxed));
    if by_kind == [0; KIND_COUNT] && waited[0] == 0 {
        return;
    }
    let sums = [&WAITED_BYTES, &WAITED_US, &WAITED_MAX_US].map(|n| n.swap(0, Ordering::Relaxed));
    let kept = [
        UPLOAD_EMPTY_COUNT.load(Ordering::Relaxed) as u64,
        UPLOAD_EMPTY_BYTES.load(Ordering::Relaxed),
        KEPT_RELEASED.load(Ordering::Relaxed),
    ];
    tracing::info!(
        "{}{}",
        format_waited_creates_line(by_kind, sums, sampled_free_ram(), kept),
        format_waited_for_maker(waited)
    );
}

/// Releases an empty grow-ahead spare heap on `xiaohu-drop` so neither the
/// 1 Hz present-thread sweep nor `put_back` ever blocks a frame thread on
/// synchronous `ID3D12Heap::Release()`. Called strictly outside `POOLS`.
fn release_grow_ahead_heap_off_thread(kind: Kind, heap: Heap) {
    let size = heap.slots.size;
    let gone = ReleasedHeap { kind, size, _heap: heap };
    let in_flight = if crate::intelgen::intel_heap_retire() {
        let (started, finished) = crate::host::submissions();
        started > finished
    } else {
        false
    };
    let_go(gone, in_flight);
}

/// 1 Hz sweep under `XIAOHU_HEAP_GROW_AHEAD` that releases empty spares once
/// card/PC memory enters pressure, when a 2nd burst spare's hold expires, or
/// when idle past [`SPARE_IDLE`] and no longer needed, even if no recent
/// `put_back` ran. Samples `cardmem` and hands released heaps to `xiaohu-drop`
/// strictly outside `POOLS`.
fn sweep_grow_ahead_spares(now: Instant) {
    let free_ram = sampled_free_ram();
    let skip_upload_keep = crate::perf_flags::upload_heap_keep() && upload_keep_active_for(free_ram);
    let (entry, stock) = (entry_now(), stock_now(free_ram));
    let trim_pressure = crate::cardmem::trim_pressure();
    let card_input = CardPressureInput::sample_for(0);
    let card_grow_ok = card_grow_ahead_allowed(card_input, 0) && !trim_pressure;
    let card_burst_ok =
        card_grow_ahead_burst_allowed(card_input, room_ahead(Kind::Card)) && !trim_pressure;
    let tight = crate::cardmem::shared_or_commit_tight();
    let cp = crate::commit_pressure::current();
    let pc_grow_ok = pc_grow_ahead_allowed(free_ram, 0, tight, cp);
    let pc_burst_ok =
        pc_grow_ahead_allowed(free_ram, room_ahead(Kind::Upload).saturating_mul(2), tight, cp);
    let safe_retire = crate::intelgen::intel_heap_retire();
    let finished = if safe_retire {
        crate::host::submissions().1
    } else {
        0
    };
    let (released, ga_idle, ga_burst, ga_press): (Vec<(Kind, Heap)>, u64, u64, u64) = {
        let mut pools = pools();
        let mut out = Vec::new();
        let mut idle_n = 0u64;
        let mut burst_n = 0u64;
        let mut press_n = 0u64;
        for kind in [Kind::Card, Kind::Upload, Kind::ReadBack] {
            if (kind == Kind::Upload && skip_upload_keep) || !grow_ahead_manages(kind) {
                continue;
            }
            let pool = &mut pools[kind as usize];
            let block = heap_size_for(kind, STEP);
            let spare_unneeded = pool.spare_unneeded_when_idle(block);
            let target_spares =
                empties_kept_beside(pool.grow_ahead_target_spares(kind, now), Some(kind), entry, stock)
                    * parts_of(kind);
            let burst_ok_k = match kind {
                Kind::Card => card_burst_ok,
                Kind::Upload => pc_burst_ok,
                _ => false,
            };
            let mut kept_count = 0usize;
            for slot in &mut pool.heaps {
                if safe_retire
                    && let Some(h) = slot.as_mut()
                    && h.slots.has_retired()
                {
                    let _ = h.slots.reclaim_to(finished, false);
                    if h.empty() && h.empty_since.is_none() {
                        h.empty_since = Some(now);
                    }
                }
                let release = slot.as_ref().is_some_and(|h| {
                    if !h.empty() {
                        return false;
                    }
                    if h.slots.has_unusable() {
                        return true;
                    }
                    let idle = h.empty_since.map(|t| now.saturating_duration_since(t));
                    match should_release_grow_ahead_spare_capped(
                        kind,
                        idle,
                        kept_count / parts_of(kind),
                        target_spares / parts_of(kind),
                        card_grow_ok,
                        pc_grow_ok,
                        burst_ok_k,
                        spare_unneeded,
                    ) {
                        GrowAheadRelease::Keep => {
                            kept_count += 1;
                            false
                        }
                        GrowAheadRelease::ReleaseExcess => true,
                        GrowAheadRelease::ReleaseBurst => {
                            burst_n += 1;
                            true
                        }
                        GrowAheadRelease::ReleasePressure => {
                            press_n += 1;
                            true
                        }
                        GrowAheadRelease::ReleaseIdle => {
                            idle_n += 1;
                            true
                        }
                    }
                });
                if release && let Some(h) = slot.take() {
                    out.push((kind, h));
                }
            }
            if kind == Kind::Upload && crate::perf_flags::upload_heap_keep() {
                sync_upload_empty_state(pool);
            }
        }
        (out, idle_n, burst_n, press_n)
    };
    if ga_idle > 0 {
        GROW_AHEAD_STATS[GA_RELEASED_IDLE].fetch_add(ga_idle, Ordering::Relaxed);
    }
    if ga_burst > 0 {
        GROW_AHEAD_STATS[GA_RELEASED_BURST].fetch_add(ga_burst, Ordering::Relaxed);
    }
    if ga_press > 0 {
        GROW_AHEAD_STATS[GA_RELEASED_PRESSURE].fetch_add(ga_press, Ordering::Relaxed);
    }
    for (kind, h) in released {
        release_grow_ahead_heap_off_thread(kind, h);
    }
}

fn sweep_pressure_spares<T>(
    table: &Mutex<[Pool<T>; KIND_COUNT]>,
    now: Instant,
    pressure: crate::commit_pressure::CommitPressure,
    mut retire: impl FnMut(Kind, Heap<T>),
) {
    let Some(idle_limit) = pressure_idle_limit(pressure) else {
        return;
    };
    let expired: Vec<(Kind, Heap<T>)> = {
        let mut pools = table.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for kind in ALL_KINDS {
            let pool = &mut pools[kind as usize];
            for slot in &mut pool.heaps {
                let due = slot.as_ref().is_some_and(|h| {
                    h.empty()
                        && h.empty_since
                            .is_some_and(|since| now.saturating_duration_since(since) >= idle_limit)
                });
                if due && let Some(h) = slot.take() {
                    out.push((kind, h));
                }
            }
        }
        out
    };
    for (kind, h) in expired {
        retire(kind, h);
    }
}

fn sweep_brief<T>(table: &Mutex<[Pool<T>; KIND_COUNT]>, now: Instant, mut retire: impl FnMut(Heap<T>)) {
    let expired: Vec<Heap<T>> = {
        let mut pools = table.lock().unwrap_or_else(|e| e.into_inner());
        let pool = &mut pools[Kind::Brief as usize];
        let mut out = Vec::new();
        for slot in &mut pool.heaps {
            let due = slot.as_ref().is_some_and(|h| {
                h.empty() && h.empty_since.is_some_and(|since| now.saturating_duration_since(since) >= BRIEF_IDLE)
            });
            if due && let Some(h) = slot.take() {
                out.push(h);
            }
        }
        out
    };
    for h in expired {
        retire(h);
    }
}

/// Releases all completely empty card-side (`Card` / `GpuUpload` / `Brief`) spare heaps
/// under `XIAOHU_VRAM_WATERMARKS` `trim_pressure`, even if no recent `put_back`
/// ran. Never touches live or still-retiring pieces.
pub(crate) fn trim_idle_card_spares() -> (usize, u64) {
    let safe_retire = crate::intelgen::intel_heap_retire();
    let (started, finished) = if safe_retire {
        crate::host::submissions()
    } else {
        (0, 0)
    };
    let released: Vec<(usize, Heap)> = {
        let mut pools = pools();
        let mut out = Vec::new();
        for kind in [Kind::Card, Kind::GpuUpload, Kind::Brief] {
            let k = kind as usize;
            for h in pools[k].take_empty_heaps(safe_retire, finished, false) {
                out.push((k, h));
            }
        }
        out
    };
    let mut count = 0usize;
    let mut bytes = 0u64;
    for (k, h) in released {
        let size = h.slots.size;
        let parsed = kind_from_index(k);
        let place = parsed.map_or(crate::hostmem::Place::Pc, Kind::place);
        count += 1;
        bytes = bytes.saturating_add(size);
        if safe_retire && let Some(kind) = parsed {
            let_go(ReleasedHeap { kind, size, _heap: h }, started > finished);
        } else if let Some(kind) = parsed {
            release_empty_heap_now(kind, h);
        } else {
            crate::hostmem::heap_of_pieces_gone(place, size);
            COUNT[3].fetch_add(1, Ordering::Relaxed);
            drop(h);
        }
    }
    let ownedslab_bytes = crate::ownedslab::release_spare();
    if ownedslab_bytes > 0 {
        count += 1;
        bytes = bytes.saturating_add(ownedslab_bytes);
    }
    let default_spare_bytes = crate::alloc_bg::release_default_heap_spare();
    if default_spare_bytes > 0 {
        count += 1;
        bytes = bytes.saturating_add(default_spare_bytes);
    }
    let (cardmap_n, cardmap_bytes) = crate::cardmap_pool::release_all_spares();
    if cardmap_n > 0 {
        count += cardmap_n;
        bytes = bytes.saturating_add(cardmap_bytes);
    }
    if bytes > 0 {
        crate::cardmem::note_watermark_saved(crate::cardmem::WatermarkConsumer::Heaps, bytes);
    }
    (count, bytes)
}

/// Immediately releases all completely empty spare heaps across every placed-buffer
/// pool (called by `vram_governor` under memory pressure). Never touches heaps with
/// live or still-retiring pieces. Returns `(heaps_released, bytes_released)`.
pub(crate) fn release_empty_spares() -> (usize, u64) {
    let safe_retire = crate::intelgen::intel_heap_retire();
    let shared_dirty_on = shared_buf_pool_active();
    let (started, finished) = if safe_retire {
        crate::host::submissions()
    } else {
        (0, 0)
    };
    let released: Vec<(usize, Heap)> = {
        let mut pools = pools();
        let mut out = Vec::new();
        for (k, pool) in pools.iter_mut().enumerate() {
            if k == Kind::Upload as usize && crate::perf_flags::upload_heap_keep() {
                // The PC's memory, not the card's: only what no burst used lately.
                let old: Vec<usize> = pool
                    .empties(Instant::now())
                    .iter()
                    .filter(|e| e.idle >= crate::upload_keep::HOLD)
                    .map(|e| e.number)
                    .collect();
                out.extend(pool.take_numbers(&old).into_iter().map(|h| (k, h)));
                continue;
            }
            let to_dirty = k == Kind::Shared as usize && shared_dirty_on;
            for h in pool.take_empty_heaps(safe_retire, finished, to_dirty) {
                out.push((k, h));
            }
        }
        if crate::perf_flags::upload_heap_keep() {
            sync_upload_empty_state(&pools[Kind::Upload as usize]);
        }
        out
    };
    let mut count = 0usize;
    let mut bytes = 0u64;
    for (k, h) in released {
        let size = h.slots.size;
        let parsed = kind_from_index(k);
        let place = parsed.map_or(crate::hostmem::Place::Pc, Kind::place);
        count += 1;
        bytes = bytes.saturating_add(size);
        if safe_retire && let Some(kind) = parsed {
            let_go(ReleasedHeap { kind, size, _heap: h }, started > finished);
        } else if let Some(kind) = parsed {
            release_empty_heap_now(kind, h);
        } else {
            crate::hostmem::heap_of_pieces_gone(place, size);
            COUNT[3].fetch_add(1, Ordering::Relaxed);
            drop(h);
        }
    }
    let ownedslab_bytes = crate::ownedslab::release_spare();
    if ownedslab_bytes > 0 {
        count += 1;
        bytes = bytes.saturating_add(ownedslab_bytes);
    }
    let default_spare_bytes = crate::alloc_bg::release_default_heap_spare();
    if default_spare_bytes > 0 {
        count += 1;
        bytes = bytes.saturating_add(default_spare_bytes);
    }
    let (cardmap_n, cardmap_bytes) = crate::cardmap_pool::release_all_spares();
    if cardmap_n > 0 {
        count += cardmap_n;
        bytes = bytes.saturating_add(cardmap_bytes);
    }
    (count, bytes)
}

/// Re-applies `Priority::Critical` to every live `Kind::Card` heap after an
/// over-budget spike clears, asking WDDM VidMm to promote any heaps demoted to
/// system RAM back into local VRAM. Returns the number of heaps queued.
pub(crate) fn repromote_card_heaps(device: &ID3D12Device) -> usize {
    let live: Vec<ID3D12Heap> = {
        let pools = pools();
        pools[Kind::Card as usize]
            .heaps
            .iter()
            .flatten()
            .map(|h| h.heap.clone())
            .collect()
    };
    let count = live.len();
    for heap in live {
        crate::residency::set_heap(device, &heap, crate::residency::Priority::Critical);
    }
    count
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind as usize, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// Normalizes a placed buffer's `InitialState` for `CreatePlacedResource`.
///
/// Per D3D12 rules, buffers on `DEFAULT` (`Card`), `CUSTOM` (`Shared`), and
/// `GPU_UPLOAD` (`GpuUpload`) heaps always start in `D3D12_RESOURCE_STATE_COMMON`
/// (except `RAYTRACING_ACCELERATION_STRUCTURE` on `DEFAULT` heaps), while `UPLOAD`
/// starts in `GENERIC_READ` and `READBACK` in `COPY_DEST`.
pub(crate) fn placed_buffer_initial_state(
    kind: Kind,
    requested: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_STATES {
    match kind {
        Kind::Upload => D3D12_RESOURCE_STATE_GENERIC_READ,
        Kind::ReadBack => D3D12_RESOURCE_STATE_COPY_DEST,
        Kind::Card | Kind::Brief
            if requested == D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE =>
        {
            requested
        }
        Kind::Card | Kind::Brief | Kind::Shared | Kind::GpuUpload => D3D12_RESOURCE_STATE_COMMON,
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed unless the caller uses [`buffer_tracked`] and sees
/// `fresh == true`.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    buffer_tracked(device, kind, pool, size, state, flags).map(|(buffer, _)| buffer)
}

/// Like [`buffer`], also returning `fresh`: `true` iff the placed piece comes
/// from a never-previously-allocated region of its heap (so D3D12's initial
/// zeros still hold across the entire piece), `false` if the piece was reused
/// after a previous tenant and may contain non-zero bytes.
#[track_caller]
pub(crate) fn buffer_tracked(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<(ID3D12Resource, bool)> {
    buffer_placed(device, kind, pool, size, state, flags, TakeMode::AnyOrGrow)
}

/// Like [`buffer`], but only allocates from a never-previously-allocated
/// (guaranteed D3D12-zeroed) tail of a heap. Returns `None` if no fresh slice
/// is available and reused free space already exists, letting the caller fall
/// back without extra VRAM fragmentation.
#[track_caller]
pub(crate) fn buffer_fresh(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    buffer_placed(device, kind, pool, size, state, flags, TakeMode::FreshOrGrow).map(|(buffer, fresh)| {
        debug_assert!(fresh);
        buffer
    })
}

/// Non-blocking `Kind::Shared` placed buffer for standalone `XIAOHU_SHARED_BUF_POOL`:
/// takes only an already-zeroed slice from an existing heap (fresh D3D12 pages or
/// off-frame scrubbed slices), never creates a heap on the caller thread, and
/// returns `None` on miss or requests exceeding [`MOST`] (`32 MiB`) so the caller
/// falls back immediately to `CreateCommittedResource`.
#[track_caller]
pub(crate) fn shared_buffer_try(
    device: &ID3D12Device,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    if shared_pool_slice_len(size).is_none() {
        static OVERSIZED_LOGGED: std::sync::Once = std::sync::Once::new();
        OVERSIZED_LOGGED.call_once(|| {
            tracing::info!(
                size_kb = size.div_ceil(1024),
                max_mb = MOST >> 20,
                "shared buffer pool: request exceeds pool limit; falling back to committed (said once)"
            );
        });
        return None;
    }
    buffer_placed(
        device,
        Kind::Shared,
        pool,
        size,
        state,
        flags,
        TakeMode::ExistingCleanNoWait,
    )
    .map(|(buffer, _)| buffer)
}

/// Places an uninitialized buffer in an existing card heap, without waiting
/// for the pool lock or growing the pool. A miss leaves allocation to the caller.
#[track_caller]
pub(crate) fn card_buffer_if_available(
    device: &ID3D12Device,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    buffer_placed_with(device, Kind::Card, pool, size, state, flags, |len| {
        try_cut_card(&POOLS, len)
    })
    .map(|(buffer, _)| buffer)
}

#[track_caller]
fn buffer_placed(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
    mode: TakeMode,
) -> Option<(ID3D12Resource, bool)> {
    buffer_placed_with(device, kind, pool, size, state, flags, |len| {
        take_inner(device, kind, len, mode)
    })
}

#[track_caller]
fn buffer_placed_with(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
    reserve: impl FnOnce(u64) -> Option<(ID3D12Heap, usize, u64, bool)>,
) -> Option<(ID3D12Resource, bool)> {
    let len = shared_pool_slice_len(size)?;
    let (heap, number, at, fresh) = reserve(len)?;
    let initial_state = placed_buffer_initial_state(kind, state);
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::BufPlace);
    let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateResource);
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, initial_state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind as usize, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // Charge before attaching so `Piece::release` balances both counters on
    // rollback as well as on normal buffer destruction.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    attach_piece_or_rollback(
        buffer,
        unknown,
        |b, u| {
            // SAFETY: a plain call on a live buffer; the host takes a reference of
            // its own, and releases it when it destroys the buffer.
            unsafe { b.SetPrivateDataInterface(&KEY, u) }
        },
        |error| {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    %error,
                    ?kind,
                    size,
                    "placed buffer refused its heap piece; rolled back and falling back to committed buffer (said once)"
                );
            });
        },
    )
    .map(|buffer| (buffer, fresh))
}

/// Attaches `owner` to `buffer`; if attachment fails, destroys the unpublished
/// `buffer` before dropping `owner` so the heap range cannot be reused while
/// the buffer still exists.
fn attach_piece_or_rollback<B, O, E>(
    buffer: B,
    owner: O,
    attach: impl FnOnce(&B, &O) -> Result<(), E>,
    on_err: impl FnOnce(E),
) -> Option<B> {
    if let Err(error) = attach(&buffer, &owner) {
        drop(buffer);
        drop(owner);
        on_err(error);
        return None;
    }
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind as usize, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        return None;
    }
    let (heap, number, at, _) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const OOM: Option<HRESULT> = Some(HRESULT(crate::object::E_OUTOFMEMORY));

    fn unexpected_clock() -> Instant {
        panic!("this creation state should not need the clock");
    }

    #[test]
    fn reuse_only_card_cut_never_uses_another_kind_or_grows() {
        let pools: Mutex<[Pool<u8>; KIND_COUNT]> = Mutex::new([const { Pool::new() }; KIND_COUNT]);
        let card = Kind::Card as usize;
        let brief = Kind::Brief as usize;
        {
            let mut table = pools.lock().unwrap();
            table[brief].heaps.push(Some(Heap {
                heap: 7u8,
                slots: HeapSlots::new(HEAP),
                empty_since: None,
                pregrown: false,
            }));
        }
        assert_eq!(try_cut_card(&pools, STEP), None);
        {
            let mut table = pools.lock().unwrap();
            assert!(table[card].heaps.is_empty());
            let mut slots = HeapSlots::new(HEAP);
            let _ = slots.cut(0, HEAP, HEAP - STEP);
            table[card].heaps.push(Some(Heap {
                heap: 9u8,
                slots,
                empty_since: None,
                pregrown: false,
            }));
        }
        assert_eq!(try_cut_card(&pools, STEP), Some((9, 0, HEAP - STEP, true)));
        assert_eq!(try_cut_card(&pools, STEP), None);
        let table = pools.lock().unwrap();
        assert_eq!(table[card].heaps.len(), 1);
        assert!(table[brief].heaps[0].as_ref().unwrap().empty());
    }

    #[test]
    fn out_of_memory_allows_one_retry_per_cooldown_until_recovered() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(unexpected_clock).unwrap();
        assert_eq!(creation.begin(unexpected_clock), Some(attempt));
        assert_eq!(
            creation.failed(attempt, OOM, || start),
            Some(CreationNotice::OutOfMemory)
        );

        let due = start + HEAP_RETRY_DELAY;
        assert_eq!(creation.begin(|| due - Duration::from_millis(1)), None);
        let retry = creation.begin(|| due).unwrap();
        assert_eq!(creation.begin(unexpected_clock), None);

        let failed_at = due + HEAP_RETRY_DELAY;
        assert_eq!(creation.failed(retry, OOM, || failed_at), None);
        let next_due = failed_at + HEAP_RETRY_DELAY;
        assert_eq!(creation.begin(|| next_due - Duration::from_millis(1)), None);
        let retry = creation.begin(|| next_due).unwrap();
        assert_eq!(creation.begin(unexpected_clock), None);
        assert!(creation.succeeded(retry));

        let successful = creation.begin(unexpected_clock).unwrap();
        let attempt = creation.begin(unexpected_clock).unwrap();
        assert_eq!(successful, attempt);
        assert!(!creation.succeeded(successful));
        assert_eq!(
            creation.failed(attempt, OOM, || next_due),
            Some(CreationNotice::OutOfMemory)
        );
    }

    /// A retry opened after the cooldown, and handed back because its caller
    /// found room elsewhere, does not close the kind for the rest of the run.
    #[test]
    fn a_retry_handed_back_unmade_can_be_opened_again() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(unexpected_clock).unwrap();
        assert!(creation.failed(attempt, OOM, || start).is_some());
        let due = start + HEAP_RETRY_DELAY;
        let retry = creation.begin(|| due).unwrap();
        assert_eq!(creation.begin(|| due), None, "one retry at a time");
        creation.handed_back(attempt, unexpected_clock);
        assert_eq!(creation.begin(|| due), None, "an older attempt opens nothing");
        creation.handed_back(retry, || due);
        assert_eq!(creation.begin(|| due), Some(retry));
        assert!(creation.succeeded(retry));
        creation.handed_back(retry, unexpected_clock);
        assert_eq!(creation.begin(unexpected_clock), Some(retry), "with nothing refused it changes nothing");
    }

    #[test]
    fn outstanding_creations_cannot_change_a_newer_retry_epoch() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(unexpected_clock).unwrap();
        let early_oom = creation.begin(unexpected_clock).unwrap();
        let early_ok = creation.begin(unexpected_clock).unwrap();
        let late_ok = creation.begin(unexpected_clock).unwrap();
        let late_oom = creation.begin(unexpected_clock).unwrap();
        let after_recovery_oom = creation.begin(unexpected_clock).unwrap();
        assert_eq!(
            creation.failed(attempt, OOM, || start),
            Some(CreationNotice::OutOfMemory)
        );
        assert_eq!(creation.failed(early_oom, OOM, unexpected_clock), None);
        assert!(!creation.succeeded(early_ok));

        let retry = creation.begin(|| start + HEAP_RETRY_DELAY).unwrap();
        assert!(!creation.succeeded(late_ok));
        assert_eq!(creation.failed(late_oom, OOM, unexpected_clock), None);
        assert_eq!(creation.begin(unexpected_clock), None);
        assert!(creation.succeeded(retry));
        assert_eq!(creation.failed(after_recovery_oom, OOM, unexpected_clock), None);
        assert_eq!(creation.begin(unexpected_clock), Some(retry));
    }

    #[test]
    fn a_freed_range_bypasses_growth_during_cooldown_and_retry() {
        let start = Instant::now();
        let mut pool = Pool {
            heaps: vec![Some(Heap {
                heap: 17u8,
                slots: {
                    let mut slots = HeapSlots::new(HEAP);
                    slots.cut(0, HEAP, HEAP);
                    slots
                },
                empty_since: None,
                pregrown: false,
            })],
            creation: HeapCreation::Ready(0),
            ..Pool::new()
        };
        let growth = |pool: &mut Pool<u8>, now| match pool.request(STEP, || now) {
            Some(HeapRequest::Grow(epoch)) => epoch,
            _ => panic!("expected to begin a heap creation"),
        };
        let initial_oom = growth(&mut pool, start);
        let old_oom = growth(&mut pool, start);
        let old_success = growth(&mut pool, start);
        assert_eq!(pool.creation.failed(initial_oom, OOM, || start), Some(CreationNotice::OutOfMemory));

        let first_due = start + HEAP_RETRY_DELAY;
        let failed_retry = growth(&mut pool, first_due);
        assert_eq!(pool.creation.failed(failed_retry, OOM, || first_due), None);
        assert_eq!(pool.creation.failed(old_oom, OOM, unexpected_clock), None);

        let reuse = |pool: &mut Pool<u8>| {
            pool.heaps[0].as_mut().unwrap().slots.give(STEP, STEP);
            assert_eq!(pool.request(STEP, unexpected_clock), Some(HeapRequest::Existing(17, 0, STEP, false)));
        };
        reuse(&mut pool);
        let next_due = first_due + HEAP_RETRY_DELAY;
        assert_eq!(pool.request(STEP, || next_due - Duration::from_millis(1)), None);
        let active = growth(&mut pool, next_due);
        assert!(!pool.creation.succeeded(old_success));
        reuse(&mut pool);
        assert_eq!(pool.request(STEP, unexpected_clock), None);
        assert!(pool.creation.succeeded(active));
        assert_eq!(pool.request(STEP, unexpected_clock), Some(HeapRequest::Grow(active)));
    }

    #[test]
    fn a_permanent_failure_wins_over_an_outstanding_retry_for_its_kind() {
        let start = Instant::now();
        let invalid = Some(HRESULT(crate::object::E_INVALIDARG));
        for failure in [invalid, None] {
            let [mut creation, mut other_kind] = [HeapCreation::Ready(0), HeapCreation::Ready(0)];
            let attempt = creation.begin(unexpected_clock).unwrap();
            let will_refuse = creation.begin(unexpected_clock).unwrap();
            let second_refusal = creation.begin(unexpected_clock).unwrap();
            assert_eq!(
                creation.failed(attempt, OOM, || start),
                Some(CreationNotice::OutOfMemory)
            );
            let retry = creation.begin(|| start + HEAP_RETRY_DELAY).unwrap();
            assert_eq!(
                creation.failed(will_refuse, failure, unexpected_clock),
                Some(CreationNotice::Refused)
            );
            assert!(!creation.succeeded(retry));
            assert_eq!(creation.failed(second_refusal, failure, unexpected_clock), None);
            assert_eq!(creation.begin(unexpected_clock), None);
            assert_eq!(other_kind.begin(unexpected_clock), Some(0));
        }
    }

    /// A reused block reports `fresh == false`; applying the pooled-copy zero
    /// range guarantees every exposed byte past the uploaded length (and the
    /// whole block on staging OOM) reads as zero even when the previous tenant
    /// filled the entire block with non-zero bytes.
    #[test]
    fn reused_block_reads_zero_beyond_uploaded_len_and_on_oom() {
        let heap_size = 2 * STEP;
        let mut slots = HeapSlots::new(heap_size);
        // Simulate a newly created D3D12 heap (zero-initialized).
        let mut backing = vec![0u8; heap_size as usize];

        // First allocation is fresh (already zeroed by D3D12).
        let (at1, fresh1) = slots.take(STEP, 0).unwrap();
        assert_eq!(at1, 0);
        assert!(fresh1);
        assert!(backing[0..STEP as usize].iter().all(|&b| b == 0));

        // Previous tenant fills all 64 KiB with non-zero data and retires at submission 4.
        backing[0..STEP as usize].fill(0xA5);
        slots.retire(at1, STEP, 4, 4);

        // Second allocation gets the same block, marked not fresh (dirty).
        let (at2, fresh2) = slots.take(STEP, 4).unwrap();
        assert_eq!(at2, 0);
        assert!(!fresh2);

        // Normal first upload of 300 bytes + GPU tail zero from `first_zero_range_for`:
        let upload_len = 300usize;
        let payload: Vec<u8> = (0..upload_len).map(|i| (i as u8).wrapping_add(1)).collect();
        backing[at2 as usize..at2 as usize + upload_len].copy_from_slice(&payload);
        let (zero_at, zero_len) =
            crate::shadow::first_zero_range_for(upload_len as u64, !fresh2, true);
        assert_eq!((zero_at, zero_len), (upload_len as u64, STEP - upload_len as u64));
        backing[(at2 + zero_at) as usize..(at2 + zero_at + zero_len) as usize].fill(0);

        // Uploaded bytes match payload; every exposed byte past `upload_len` reads zero.
        assert_eq!(&backing[0..upload_len], payload.as_slice());
        assert!(backing[upload_len..STEP as usize].iter().all(|&b| b == 0));

        // Free and reuse again, simulating staging OOM (no upload): full exposed size is zeroed.
        backing[0..STEP as usize].fill(0x5A);
        slots.retire(at2, STEP, 5, 5);
        let (at3, fresh3) = slots.take(STEP, 5).unwrap();
        assert_eq!(at3, 0);
        assert!(!fresh3);
        let (oom_at, oom_len) = crate::shadow::first_zero_range_for(upload_len as u64, !fresh3, false);
        assert_eq!((oom_at, oom_len), (0, STEP));
        backing[(at3 + oom_at) as usize..(at3 + oom_at + oom_len) as usize].fill(0);
        assert!(backing[0..STEP as usize].iter().all(|&b| b == 0));

        // Allocating from the untouched upper half of the heap is still fresh.
        let (at4, fresh4) = slots.take(STEP, 5).unwrap();
        assert_eq!(at4, STEP);
        assert!(fresh4);
    }

    /// A retired block is never handed out (nor does its heap report empty)
    /// before `finished` reaches its retire submission point; once reached, it
    /// is reclaimed, coalesced, and available for reuse (marked not fresh).
    #[test]
    fn block_is_not_handed_out_before_its_retire_point() {
        let heap_size = 2 * STEP;
        let mut slots = HeapSlots::new(heap_size);

        let (a, fresh_a) = slots.take(STEP, 0).unwrap();
        let (b, fresh_b) = slots.take(STEP, 0).unwrap();
        assert_eq!((a, fresh_a), (0, true));
        assert_eq!((b, fresh_b), (STEP, true));
        assert_eq!(slots.take(STEP, 0), None);

        // Retire `a` at submission 10 and `b` at submission 15 while finished == 9.
        slots.retire(a, STEP, 10, 9);
        slots.retire(b, STEP, 15, 9);

        // Before submission 10 finishes: neither block may be handed out, heap not empty.
        assert_eq!(slots.take(STEP, 9), None);
        assert!(!slots.empty());

        // At submission 10: only `a` is reclaimed; a 2*STEP request still fails.
        assert_eq!(slots.take(2 * STEP, 10), None);
        assert_eq!(slots.take(STEP, 10), Some((0, false)));
        assert_eq!(slots.take(STEP, 14), None);

        // Retire `a` again at submission 15; once submission 15 finishes, both coalesce
        // so the full 2*STEP heap is empty and can satisfy a 2*STEP request (marked dirty).
        slots.retire(0, STEP, 15, 14);
        assert_eq!(slots.take(STEP, 14), None);
        slots.reclaim(15);
        assert!(slots.empty());
        assert_eq!(slots.take(2 * STEP, 15), Some((0, false)));
    }

    /// Coalescing a freed dirty block with the untouched fresh tail must NOT
    /// treat an allocation spanning the boundary as fresh.
    #[test]
    fn coalesced_dirty_and_fresh_boundary_is_marked_not_fresh() {
        let mut slots = HeapSlots::new(3 * STEP);
        let (a, fresh_a) = slots.take(STEP, 0).unwrap();
        assert_eq!((a, fresh_a), (0, true));
        // Free `a`; it coalesces with untouched `[STEP, 3*STEP)` into `[0, 3*STEP)`.
        slots.give(a, STEP);
        let (b, fresh_b) = slots.take(2 * STEP, 0).unwrap();
        assert_eq!(b, 0);
        assert!(!fresh_b);
        // The remaining `[2*STEP, 3*STEP)` has never been allocated, so it is fresh.
        let (c, fresh_c) = slots.take(STEP, 0).unwrap();
        assert_eq!((c, fresh_c), (2 * STEP, true));
    }

    /// Retiring the last live slice while submissions are still in flight keeps
    /// the heap non-empty until `reclaim` observes `finished >= until`, after
    /// which the sweep can observe `empty() == true` and coalesce the full heap.
    #[test]
    fn retired_last_slice_keeps_heap_non_empty_until_sweep_reclaim() {
        let mut slots = HeapSlots::new(2 * STEP);
        let (a, _) = slots.take(2 * STEP, 0).unwrap();
        assert_eq!(a, 0);
        assert!(!slots.empty());

        // Submission 42 is still in flight (finished == 40): slice stays retired.
        slots.retire(a, 2 * STEP, 42, 40);
        assert!(slots.has_retired());
        assert!(!slots.empty(), "heap must not become empty while retired slice is in flight");
        assert_eq!(slots.take(STEP, 41), None);

        // Once finished reaches 42, sweep reclaim makes the heap empty again.
        slots.reclaim(42);
        assert!(!slots.has_retired());
        assert!(slots.empty());
    }
}

#[cfg(test)]
mod card12_tests {
    use super::*;

    #[test]
    fn card12_uses_smaller_card_heap_block_and_respects_override() {
        assert_eq!(card_heap_size_for_profile(4 << 20, None, false), HEAP);
        assert_eq!(card_heap_size_for_profile(4 << 20, None, true), CARD_HEAP_CARD12);
        assert_eq!(card_heap_size_for_profile(64 << 20, None, true), 64 << 20);
        assert_eq!(card_heap_size_for_profile(4 << 20, Some(64 << 20), true), 64 << 20);
        assert_eq!(card_heap_size_for_profile(4 << 20, Some(64 << 20), false), 64 << 20);
    }

    #[test]
    fn pool_refill_triggers_when_free_drops_below_one_block_and_stops_once_spare_installed() {
        let now = Instant::now();
        let mut pool = Pool::<u8> {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            ..Pool::new()
        };
        assert!(pool.needs_refill(Kind::Card, HEAP, true, false, false));
        assert!(pool.needs_refill(Kind::Upload, HEAP, true, false, false));
        assert!(pool.needs_refill(Kind::ReadBack, READBACK_HEAP_OFF_FRAME, true, false, false));
        assert!(!pool.needs_refill(Kind::Shared, HEAP, true, false, false));
        assert!(!pool.needs_refill(Kind::GpuUpload, HEAP, true, false, false));

        pool.refill_in_flight = true;
        assert!(!pool.needs_refill(Kind::Card, HEAP, true, false, false));
        pool.refill_in_flight = false;

        let idx = pool.install_empty(1, HEAP, now);
        assert_eq!(idx, 0);
        assert_eq!(pool.total_free_bytes(), HEAP);
        assert!(!pool.needs_refill(Kind::Card, HEAP, true, false, false));

        // Cutting one 64 KiB piece leaves ~128 MiB contiguous free (well above 2 * 64 KiB) -> no extra heap yet.
        assert_eq!(pool.request(STEP, || now), Some(HeapRequest::Existing(1, 0, 0, true)));
        assert_eq!(pool.total_free_bytes(), HEAP - STEP);
        assert!(!pool.needs_refill(Kind::Card, HEAP, true, false, false));

        // Consuming down until max_free_run drops below 2 * largest_recent_request triggers refill.
        assert_eq!(pool.request(MOST, || now), Some(HeapRequest::Existing(1, 0, STEP, true)));
        assert_eq!(pool.request(MOST, || now), Some(HeapRequest::Existing(1, 0, STEP + MOST, true)));
        // Remaining contiguous run is HEAP - STEP - 2 * MOST = 64 MiB - STEP < 2 * MOST (64 MiB).
        assert!(pool.needs_refill(Kind::Card, HEAP, true, false, false));

        // Installing the background spare restores max_free_run == HEAP >= target.
        let spare = pool.install_empty(2, HEAP, now);
        assert_eq!(spare, 1);
        assert_eq!(pool.max_free_run(), HEAP);
        assert!(!pool.needs_refill(Kind::Card, HEAP, true, false, false));
    }

    /// What a replay cost.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Replayed {
        /// Heaps made by the thread that asked, and their bytes.
        waited: u64,
        waited_bytes: u64,
        /// Heaps made on a waiting thread while free RAM was below 4 GiB reserve (after startup).
        waited_under_reserve: u64,
        /// Heaps made on a waiting thread while free RAM was below 2 GiB (after startup).
        waited_under_2gb: u64,
        /// Heaps made on a waiting thread after the first second (steady state).
        waited_after_start: u64,
        /// Heaps made ahead by the allocation workers.
        ahead: u64,
        most_bytes: u64,
        /// Peak number of empty heaps held simultaneously across all steps.
        max_empty_heaps: usize,
        /// Summed over the steps, for the average.
        byte_steps: u64,
        steps: u64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct StepSnapshot {
        waited: u64,
        waited_bytes: u64,
        ahead: u64,
        total_bytes: u64,
        empty_heaps: usize,
    }

    /// Drives a pool of upload heaps, with the rules of the release before
    /// `XIAOHU_UPLOAD_HEAP_KEEP` (`keep` false) or with it, in steps of 28 ms (a
    /// frame of the two sessions). `demand` is how many 32 MiB arenas are in use
    /// and `free_mb` the free memory, both by milliseconds; `critical` is the
    /// commit pressure throughout.
    fn replay_with_trace(
        keep: bool,
        block: u64,
        seconds: u64,
        demand: impl Fn(u64) -> usize,
        free_mb: impl Fn(u64) -> u64,
        critical: bool,
        record_trace: bool,
    ) -> (Replayed, Vec<StepSnapshot>) {
        use crate::upload_keep;
        let start = Instant::now();
        let mut pool: Pool<u8> = Pool::new();
        let mut held: std::collections::VecDeque<(usize, u64)> = Default::default();
        let mut got = Replayed::default();
        let mut trace = Vec::new();
        let (mut swept_legacy, mut swept_keep, mut next) = (0u64, 0u64, 0u8);
        let mut was_low = false;
        for ms in (0..seconds * 1000).step_by(28) {
            let now = start + Duration::from_millis(ms);
            let free = free_mb(ms) << 20;
            let mem = upload_keep::memory_after(was_low, Some(free), critical);
            was_low = !upload_keep::uses_legacy(mem);
            let keep_active = keep && !upload_keep::uses_legacy(mem);
            while held.len() < demand(ms) {
                let (number, at) = match pool.request(MOST, || now) {
                    Some(HeapRequest::Existing(_, number, at, _)) => (number, at),
                    _ => {
                        let size = block;
                        got.waited += 1;
                        got.waited_bytes += size;
                        if ms >= 1000 {
                            got.waited_after_start += 1;
                            if free < crate::alloc_bg::RAM_PREALLOC_RESERVE {
                                got.waited_under_reserve += 1;
                            }
                            if free < LOW_AVAIL_RAM {
                                got.waited_under_2gb += 1;
                            }
                        }
                        next = next.wrapping_add(1);
                        let number = pool.install_empty(next, size, now);
                        let h = pool.heaps[number].as_mut().unwrap();
                        h.empty_since = None;
                        assert!(h.slots.cut(0, size, MOST));
                        (number, 0)
                    }
                };
                held.push_back((number, at));
                if pool.needs_refill(Kind::Upload, block, true, false, false)
                    && crate::alloc_bg::has_ram_headroom(free, block, crate::alloc_bg::RAM_PREALLOC_RESERVE)
                {
                    got.ahead += 1;
                    next = next.wrapping_add(1);
                    pool.install_empty(next, block, now);
                }
            }
            while held.len() > demand(ms) {
                let (number, at) = held.pop_front().unwrap();
                let h = pool.heaps[number].as_mut().unwrap();
                h.slots.give(at, MOST);
                if !h.empty() {
                    continue;
                }
                h.empty_since = Some(now);
                if !keep_active && (pool.empty_heap_count() > 1 || free < LOW_AVAIL_RAM) {
                    pool.take_numbers(&[number]);
                }
            }
            if ms - swept_legacy >= 2000 {
                swept_legacy = ms;
                if !keep_active {
                    let ram_ok = free >= crate::alloc_bg::RAM_PREALLOC_RESERVE;
                    let mut kept_one = false;
                    for e in pool.empties(now) {
                        let low = free < LOW_AVAIL_RAM;
                        if should_release_empty_spare(
                            Kind::Upload as usize, Some(e.idle), low, true, false, false, kept_one, true, ram_ok,
                        ) {
                            pool.take_numbers(&[e.number]);
                        } else {
                            kept_one = true;
                        }
                    }
                }
            }
            if keep && ms - swept_keep >= 1000 {
                swept_keep = ms;
                let due = upload_keep::due(&pool.empties(now), mem);
                pool.take_numbers(&due);
            }
            let bytes: u64 = pool.heaps.iter().flatten().map(|h| h.slots.size).sum();
            let empty_heaps = pool.empty_heap_count();
            got.most_bytes = got.most_bytes.max(bytes);
            got.max_empty_heaps = got.max_empty_heaps.max(empty_heaps);
            got.byte_steps += bytes >> 20;
            got.steps += 1;
            if record_trace {
                trace.push(StepSnapshot {
                    waited: got.waited,
                    waited_bytes: got.waited_bytes,
                    ahead: got.ahead,
                    total_bytes: bytes,
                    empty_heaps,
                });
            }
        }
        (got, trace)
    }

    fn replay(
        keep: bool,
        block: u64,
        seconds: u64,
        demand: impl Fn(u64) -> usize,
        free_mb: impl Fn(u64) -> u64,
    ) -> Replayed {
        replay_with_trace(keep, block, seconds, demand, free_mb, false, false).0
    }

    /// Arenas in use, chosen to give the log's figures (it does not say which
    /// were): 128 MiB always, and 128 MiB more for half of every 150 ms. With the
    /// earlier rules that is about 400 heaps a minute under 2 GB; the log's worst
    /// report had 35 in 5.5 s.
    fn bursts(ms: u64) -> usize {
        if ms % 150 < 75 { 8 } else { 4 }
    }

    /// Free memory falling from 6 GB through the reserve and 2 GB to 1.5 GB in 60 s.
    fn falling(ms: u64) -> u64 {
        6000u64.saturating_sub(ms * 75 / 1000).max(1500)
    }

    #[test]
    fn upload_keep_policy_pure_rules_match_reserve_cap_and_floor() {
        use crate::upload_keep::{self, Empty, Memory};
        const MIB: u64 = 1 << 20;
        let emp = |number, idle_ms| Empty { number, size: HEAP, idle: Duration::from_millis(idle_ms) };

        // Reserve (4096 MiB) and floor (1024 MiB) boundaries, plus critical commit below reserve.
        assert_eq!(upload_keep::memory(None, false), Memory::Plenty);
        assert_eq!(upload_keep::memory(Some(4096 * MIB), false), Memory::Plenty);
        assert_eq!(upload_keep::memory(Some(4096 * MIB), true), Memory::Plenty);
        assert_eq!(upload_keep::memory(Some(4095 * MIB), false), Memory::Short);
        assert_eq!(upload_keep::memory(Some(4095 * MIB), true), Memory::Critical);
        assert_eq!(upload_keep::memory(Some(1024 * MIB), false), Memory::Short);
        assert_eq!(upload_keep::memory(Some(1023 * MIB), false), Memory::Floor);

        // Plenty always delegates to legacy rules (due returns empty).
        assert!(upload_keep::uses_legacy(Memory::Plenty));
        assert!(upload_keep::due(&[emp(0, 60_000), emp(1, 60_000), emp(2, 60_000)], Memory::Plenty).is_empty());

        // Short: whatever their number none goes before 5 s; then all but 2, those at 15 s, 1 per sweep.
        assert!(upload_keep::due(&[emp(0, 100), emp(1, 200), emp(2, 300), emp(3, 50)], Memory::Short).is_empty());
        assert_eq!(upload_keep::due(&[emp(0, 5_000), emp(1, 5_001), emp(2, 5_002)], Memory::Short), vec![2]);
        assert!(upload_keep::due(&[emp(0, 14_999), emp(1, 10_000)], Memory::Short).is_empty());
        assert_eq!(upload_keep::due(&[emp(0, 15_000), emp(1, 20_000)], Memory::Short), vec![1]);
        assert_eq!(upload_keep::due(&[emp(0, 16_000)], Memory::Short), vec![0]);

        // Floor (< 1 GiB): the same with one kept.
        assert!(upload_keep::due(&[emp(0, 1_000), emp(1, 4_999), emp(2, 999)], Memory::Floor).is_empty());
        assert_eq!(upload_keep::due(&[emp(0, 1_000), emp(1, 5_000), emp(2, 999)], Memory::Floor), vec![1]);
        assert_eq!(upload_keep::due(&[emp(0, 15_000)], Memory::Floor), vec![0]);
    }

    #[test]
    fn upload_keep_plenty_matches_legacy_decisions_step_by_step() {
        for free_mb in [12_000u64, 4_096u64] {
            for block in [HEAP, PC_HEAP_SMALL_RAM] {
                let (before, before_trace) = replay_with_trace(false, block, 60, bursts, move |_| free_mb, false, true);
                let (after, after_trace) = replay_with_trace(true, block, 60, bursts, move |_| free_mb, false, true);
                assert_eq!(before, after, "free_mb={free_mb} block={block}");
                assert_eq!(before_trace, after_trace, "step-by-step divergence at free_mb={free_mb} block={block}");
            }
        }
    }

    #[test]
    fn replayed_shortage_makes_upload_heaps_over_and_over_only_without_the_keep_rule() {
        for block in [HEAP, PC_HEAP_SMALL_RAM] {
            let before = replay(false, block, 90, bursts, falling);
            let after = replay(true, block, 90, bursts, falling);
            // The storm: several a second once under 2 GB.
            assert!(before.waited_under_2gb > 200, "{before:?}");
            // Zero creates a minute below the 4 GiB reserve and below 2 GB once kept.
            assert_eq!(after.waited_under_reserve, 0, "{after:?}");
            assert_eq!(after.waited_under_2gb, 0, "{after:?}");
            assert!(after.max_empty_heaps <= crate::upload_keep::MAX_KEPT, "{after:?}");
            let average = |r: Replayed| r.byte_steps / r.steps;
            assert!(average(after) <= average(before) + (2 * block >> 20), "{before:?} {after:?}");
            assert!(after.most_bytes <= before.most_bytes + block, "{before:?} {after:?}");

            // Constant 1500 MiB (already below 2 GB from t=0): 0 creates after initial startup heaps.
            let steady_before = replay(false, block, 60, bursts, |_| 1500);
            let steady_after = replay(true, block, 60, bursts, |_| 1500);
            assert!(steady_before.waited_under_2gb > 300, "{steady_before:?}");
            assert_eq!(steady_after.waited_under_2gb, 0, "{steady_after:?}");
            assert_eq!(steady_after.waited_after_start, 0, "{steady_after:?}");
            assert!(steady_after.max_empty_heaps <= crate::upload_keep::MAX_KEPT, "{steady_after:?}");
        }
    }

    /// Twelve arenas of 32 MiB for the first half of every `period`, then none.
    fn wide(period: u64) -> impl Fn(u64) -> usize {
        move |ms| if ms % period < period / 2 { 12 } else { 0 }
    }

    #[test]
    fn upload_keep_never_makes_a_block_twice_within_the_hold_at_any_shortage() {
        let hold = crate::upload_keep::HOLD.as_millis() as u64;
        for block in [HEAP, PC_HEAP_SMALL_RAM] {
            let heaps = 12 * MOST / block;
            for free in [300u64, 900, 1500, 3000] {
                for period in [150u64, 700, 1500, 3000, 6000, 9000, 12_000, 20_000, 40_000] {
                    let r = replay(true, block, 120, wide(period), move |_| free);
                    let said = format!("block={block} free={free} period={period} {r:?}");
                    // Empty for less than the hold: made at the start and never again.
                    if period / 2 + 100 < hold {
                        assert_eq!(r.waited_after_start, 0, "{said}");
                    }
                    // Else at most once a period, which is then longer than the hold.
                    assert!(r.waited <= heaps * (120_000 / period + 1), "{said}");
                    // Never more held than was in use at once.
                    assert!(r.most_bytes <= heaps * block, "{said}");
                }
            }
        }
        // The rules before make them over and over in the same shortage.
        assert!(replay(false, HEAP, 120, wide(700), |_| 900).waited_after_start > 300);
    }

    #[test]
    fn replayed_floor_keeps_bursts_alive_and_gives_all_back_once_idle() {
        let before = replay(false, HEAP, 60, bursts, |_| 500);
        let after = replay(true, HEAP, 60, bursts, |_| 500);
        assert!(before.waited_after_start > 300, "{before:?}");
        assert_eq!(after.waited_after_start, 0, "{after:?}");

        // Ten arenas for 5 s, then none: MiB held in the second before `seconds`.
        let burst = |ms: u64| if ms < 5000 { 10 } else { 0 };
        let held = |seconds, free: u64| {
            let r = replay(true, HEAP, seconds, burst, move |_| free);
            let less = replay(true, HEAP, seconds - 1, burst, move |_| free);
            (r.byte_steps - less.byte_steps) / (r.steps - less.steps)
        };
        for free in [900, 1500] {
            assert_eq!(held(9, free), 3 * HEAP >> 20, "within the hold all stay");
        }
        assert_eq!(held(13, 900), HEAP >> 20);
        assert_eq!(held(13, 1500), 2 * HEAP >> 20);
        assert_eq!(held(25, 900), 0);
        assert_eq!(held(25, 1500), 0);
    }

    #[test]
    fn critical_commit_holds_two_heaps_for_a_second_and_still_makes_no_storm() {
        // Twenty arenas for 5 s, then none: MiB held in the second before `seconds`.
        let burst = |ms: u64| if ms < 5000 { 20 } else { 0 };
        for block in [HEAP, PC_HEAP_SMALL_RAM] {
            let block_mb = block >> 20;
            for free in [900u64, 1500, 3000] {
                let held = |seconds, critical| {
                    let run = |s| replay_with_trace(true, block, s, burst, move |_| free, critical, false).0;
                    let (r, less) = (run(seconds), run(seconds - 1));
                    (r.byte_steps - less.byte_steps) / (r.steps - less.steps)
                };
                let all = 20 * MOST >> 20;
                assert_eq!(held(6, false), all, "block={block_mb} free={free}: commit left, all stay");
                assert!(held(6, true) < 3 * block_mb, "block={block_mb} free={free}: {}", held(6, true));
                assert_eq!(held(8, true), 0, "block={block_mb} free={free}");
                // Bursts a few frames apart find their heaps even there.
                let r = replay_with_trace(true, block, 60, bursts, move |_| free, true, false).0;
                assert_eq!(r.waited_after_start, 0, "block={block_mb} free={free} {r:?}");
            }
        }
    }

    #[test]
    fn a_refusal_takes_every_empty_heap_and_frees_what_is_asked_for_first() {
        const MIB: u64 = 1 << 20;
        let t0 = Instant::now();
        let make = || {
            let mut pool: Pool<u8> = Pool::new();
            for i in 0..5u8 {
                pool.install_empty(i, 64 * MIB, t0 + Duration::from_millis(u64::from(i)));
            }
            // Heap 0 is in use; the others lay empty for a few milliseconds.
            let used = pool.heaps[0].as_mut().unwrap();
            used.empty_since = None;
            assert!(used.slots.cut(0, 64 * MIB, MOST));
            pool
        };
        let ids = |heaps: &[Heap<u8>]| heaps.iter().map(|h| h.heap).collect::<Vec<u8>>();
        let now = t0 + Duration::from_millis(10);
        for (need, first, rest) in [
            (1, vec![1], vec![2, 3, 4]),
            (64 * MIB, vec![1], vec![2, 3, 4]),
            (65 * MIB, vec![1, 2], vec![3, 4]),
            (u64::MAX, vec![1, 2, 3, 4], vec![]),
        ] {
            let mut pool = make();
            let (here, later) = take_for_refusal(&mut pool, need, now);
            assert_eq!((ids(&here), ids(&later)), (first, rest), "need={need}");
            assert_eq!(pool.empty_heap_count(), 0);
            assert!(pool.heaps[0].is_some(), "a heap in use stays");
        }
    }

    #[test]
    fn a_refusal_for_memory_is_asked_again_once_the_memory_is_free() {
        use std::cell::Cell;
        const OOM: Option<HRESULT> = Some(HRESULT(crate::object::E_OUTOFMEMORY));
        let refused = |code: i32| windows::core::Error::from(HRESULT(code));
        let run = |code: i32, kept: bool| {
            let (asked, free) = (Cell::new(0u32), Cell::new(false));
            let made = again_after(
                || {
                    asked.set(asked.get() + 1);
                    if free.get() { Ok(7) } else { Err(refused(code)) }
                },
                || {
                    free.set(kept);
                    kept
                },
            );
            (made.ok(), asked.get())
        };
        assert_eq!(run(crate::object::E_OUTOFMEMORY, true), (Some(7), 2));
        assert_eq!(run(crate::object::E_OUTOFMEMORY, false), (None, 1), "nothing to give back");
        assert_eq!(run(crate::object::E_INVALIDARG, true), (None, 1), "another error");

        // A later refusal of the same pool is not said, but it still counts as one.
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        assert_eq!(creation.failed(0, OOM, || start), Some(CreationNotice::OutOfMemory));
        let retry = creation.begin(|| start + HEAP_RETRY_DELAY).expect("one retry after the cooldown");
        assert_eq!(creation.failed(retry, OOM, || start), None);
        assert!(out_of_memory(OOM));
        assert!(!out_of_memory(None));
    }

    #[test]
    fn loading_without_presents_gives_upload_heaps_back_by_the_sweep_alone() {
        use crate::upload_keep;
        const MIB: u64 = 1 << 20;
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        // Heaps 0 to 3 empty at 0, 100, 200 and 300 ms.
        let make = || {
            let mut pool: Pool<u8> = Pool::new();
            for i in 0..4u8 {
                assert_eq!(pool.install_empty(i + 1, HEAP, at(u64::from(i) * 100)), usize::from(i));
            }
            pool
        };
        let sweep = |pool: &mut Pool<u8>, ms: u64, free: u64| {
            let mut due = upload_keep::due(&pool.empties(at(ms)), upload_keep::memory(Some(free * MIB), false));
            due.sort_unstable();
            pool.take_numbers(&due);
            due
        };

        let mut floor = make();
        assert!(sweep(&mut floor, 4_900, 900).is_empty());
        assert_eq!(sweep(&mut floor, 5_400, 900), [0, 1, 2]);
        assert!(sweep(&mut floor, 15_200, 900).is_empty());
        assert_eq!(sweep(&mut floor, 15_400, 900), [3]);
        assert_eq!(floor.empty_heap_count(), 0);

        let mut short = make();
        assert!(sweep(&mut short, 4_900, 1500).is_empty());
        assert_eq!(sweep(&mut short, 5_400, 1500), [0, 1]);
        for ms in (6_199..15_200).step_by(1000) {
            assert!(sweep(&mut short, ms, 1500).is_empty(), "released early at {ms} ms");
        }
        assert_eq!(sweep(&mut short, 15_200, 1500), [2]);
        assert_eq!(sweep(&mut short, 16_200, 1500), [3]);
        assert_eq!(short.empty_heap_count(), 0);
    }

    #[test]
    fn sweep_idle_before_grow_skips_upload_when_upload_keep_active_below_reserve() {
        const GIB: u64 = 1 << 30;
        let start = Instant::now();
        let make_table = || {
            let table: Mutex<[Pool<u8>; KIND_COUNT]> = Mutex::new([const { Pool::new() }; KIND_COUNT]);
            {
                let mut pools = table.lock().unwrap();
                for kind in [Kind::Upload, Kind::ReadBack] {
                    pools[kind as usize].heaps.push(Some(Heap {
                        heap: kind as u8,
                        slots: HeapSlots::new(HEAP),
                        empty_since: Some(start),
                        pregrown: false,
                    }));
                }
            }
            table
        };
        // Tight non-local budget (room 512 MiB < 5% of 16 GiB = 819.2 MiB) so host-visible spares are evictable.
        let tight_non_local = Some(SpareBudget {
            local: crate::cardmem::Figures { budget: 16 * GIB, system: 16 * GIB, used: 4 * GIB },
            card_spare_ceiling: 2 * GIB,
            non_local_budget: 16 * GIB,
            non_local_used: 15 * GIB + 512 * (1 << 20),
        });

        // Below reserve (skip_upload = true): ReadBack is trimmed, Upload is left for off-thread upload_keep.
        let table_short = make_table();
        let mut released_short = Vec::new();
        sweep_idle_before_grow(
            &table_short,
            start + SPARE_IDLE,
            Some(Kind::Card),
            true,
            || tight_non_local,
            |kind, _| released_short.push(kind),
        );
        assert_eq!(released_short, vec![Kind::ReadBack]);
        assert_eq!(table_short.lock().unwrap()[Kind::Upload as usize].empty_heap_count(), 1);

        // Above reserve / legacy (skip_upload = false): both Upload and ReadBack follow legacy trim.
        let table_plenty = make_table();
        let mut released_plenty = Vec::new();
        sweep_idle_before_grow(
            &table_plenty,
            start + SPARE_IDLE,
            Some(Kind::Card),
            false,
            || tight_non_local,
            |kind, _| released_plenty.push(kind),
        );
        assert_eq!(released_plenty, vec![Kind::Upload, Kind::ReadBack]);
        assert_eq!(table_plenty.lock().unwrap()[Kind::Upload as usize].empty_heap_count(), 0);
    }

    #[test]
    fn defer_drop_forwards_value_to_sink_instead_of_dropping_inline() {
        use std::sync::{Arc, Mutex};
        struct Tracked(Arc<Mutex<Vec<&'static str>>>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.0.lock().unwrap().push("inner_drop");
            }
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        let stash: Arc<Mutex<Option<Tracked>>> = Arc::new(Mutex::new(None));
        {
            let log_c = Arc::clone(&log);
            let stash_c = Arc::clone(&stash);
            let wrapper = DeferDrop::new(Tracked(Arc::clone(&log)), move |v| {
                log_c.lock().unwrap().push("forwarded_to_sink");
                *stash_c.lock().unwrap() = Some(v);
            });
            drop(wrapper);
        }
        // Dropping DeferDrop only moved Tracked into the sink; Tracked::drop has NOT run inline.
        assert_eq!(*log.lock().unwrap(), vec!["forwarded_to_sink"]);
        drop(stash.lock().unwrap().take());
        assert_eq!(*log.lock().unwrap(), vec!["forwarded_to_sink", "inner_drop"]);
    }

    /// The way a heap goes on an Intel card, with the two ends `host::retire` has: it drops what
    /// it is given at once, on the caller's thread, where the card came to rest meanwhile, or
    /// later on the thread that submits.
    #[test]
    fn a_heap_let_go_is_never_dropped_by_who_lets_it_go() {
        use std::cell::RefCell;
        use std::rc::Rc;
        struct Tracked(Rc<RefCell<Vec<&'static str>>>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.0.borrow_mut().push("dropped");
            }
        }
        let log = Rc::new(RefCell::new(Vec::new()));
        let later: Rc<RefCell<Vec<Tracked>>> = Rc::default();
        let sink = || {
            let later = Rc::clone(&later);
            move |t: Tracked| later.borrow_mut().push(t)
        };
        // Retired, and dropped inline by the idle gate.
        let_go_with(Tracked(Rc::clone(&log)), true, drop, sink());
        assert_eq!(later.borrow().len(), 1);
        // Retired, and dropped by the thread that buries what the card is done with.
        let mut retired = Vec::new();
        let_go_with(Tracked(Rc::clone(&log)), true, |t| retired.push(t), sink());
        assert_eq!(later.borrow().len(), 1, "waits for the submissions");
        retired.clear();
        assert_eq!(later.borrow().len(), 2);
        // Nothing runs on the card.
        let_go_with(Tracked(Rc::clone(&log)), false, |_| panic!("nothing to wait for"), sink());
        assert_eq!(later.borrow().len(), 3);
        assert!(log.borrow().is_empty(), "nothing was dropped on this thread's way");
        later.borrow_mut().clear();
        assert_eq!(log.borrow().len(), 3);
    }

    /// Two heaps, the last piece of the second still on the card. A request takes from the
    /// first one and finds the second empty: it says since when, so that a sweep lets it go.
    #[test]
    fn a_heap_a_request_finds_empty_can_be_swept() {
        let mut pool = Pool::<u8> { heaps: Vec::new(), creation: HeapCreation::Ready(0), ..Pool::new() };
        let long_ago = Instant::now();
        for heap in [1, 2] {
            pool.install_empty(heap, HEAP, long_ago);
        }
        // Heap 1 is the fuller one, heap 2 holds one piece.
        let cut = |h: &mut Heap<u8>, len| {
            let (at, n) = h.slots.find_fit(len).unwrap();
            h.slots.cut(at, n, len);
            h.empty_since = None;
            at
        };
        cut(pool.heaps[0].as_mut().unwrap(), 4 * STEP);
        let second = pool.heaps[1].as_mut().unwrap();
        let at = cut(second, STEP);
        // (No submission runs in a test: `host::finished()` is at or past 0.)
        second.slots.retired.push(RetiredPiece { at, len: STEP, until: 0 });
        assert!(!second.empty() && second.empty_since.is_none());

        let (got, reclaimed) = pool.request_with_reclaim(STEP, false, Instant::now);
        assert!(reclaimed);
        assert!(matches!(got, Some(HeapRequest::Existing(1, 0, _, _))), "the fuller heap serves it");
        let second = pool.heaps[1].as_ref().unwrap();
        assert!(second.empty() && second.empty_since.is_some());
    }

    #[test]
    fn a_second_spare_goes_once_it_rested() {
        let hold = crate::upload_keep::HOLD;
        assert!(second_spare_rests(true, Some(hold)));
        assert!(!second_spare_rests(true, Some(hold / 2)), "the next burst may want it");
        assert!(!second_spare_rests(false, Some(hold * 100)), "the one that is kept: by the rules for all cards");
        assert!(!second_spare_rests(true, None));
    }

    #[test]
    fn waited_creates_line_names_count_time_and_free_memory() {
        let mut by_kind = [0; KIND_COUNT];
        by_kind[Kind::Upload as usize] = 34;
        by_kind[Kind::Card as usize] = 1;
        let line = format_waited_creates_line(by_kind, [4480 << 20, 912_340, 61_250], Some(1812 << 20), [2, 160 << 20, 3]);
        assert!(line.contains("+35 (4480 MB) in 912.3 ms, the longest 61.2 ms (card=1 upload=34 "), "{line}");
        assert!(line.contains("free memory 1812 MB; empty upload heaps kept 2 (160 MB), 3 released late"), "{line}");
        assert!(format_waited_creates_line(by_kind, [0; 3], None, [0; 3]).contains("free memory ? MB"));
    }

    #[test]
    fn empty_spare_retention_respects_switch_headroom_and_single_spare_cap() {
        let long_idle = Some(SPARE_IDLE + Duration::from_secs(5));
        let fresh = Some(Duration::from_secs(1));

        // All switches OFF: exact old behavior (release after SPARE_IDLE or low RAM).
        assert!(should_release_empty_spare(Kind::Card as usize, long_idle, false, false, false, false, false, true, true));
        assert!(!should_release_empty_spare(Kind::Card as usize, fresh, false, false, false, false, false, true, true));

        // ALLOC_OFF_FRAME ON with ample headroom: keep 1 Card, 1 Upload, and 1 ReadBack spare past SPARE_IDLE.
        assert!(!should_release_empty_spare(Kind::Card as usize, long_idle, false, true, false, false, false, true, true));
        assert!(!should_release_empty_spare(Kind::Upload as usize, long_idle, false, true, false, false, false, true, true));
        assert!(!should_release_empty_spare(Kind::ReadBack as usize, long_idle, false, true, false, false, false, true, true));
        // Second empty spare is always released.
        assert!(should_release_empty_spare(Kind::Card as usize, fresh, false, true, false, false, true, true, true));
        assert!(should_release_empty_spare(Kind::Upload as usize, fresh, false, true, false, false, true, true, true));
        assert!(should_release_empty_spare(Kind::ReadBack as usize, fresh, false, true, false, false, true, true, true));
        // Tight VRAM or RAM immediately evicts the spare even before SPARE_IDLE.
        assert!(should_release_empty_spare(Kind::Card as usize, fresh, false, true, false, false, false, false, true));
        assert!(should_release_empty_spare(Kind::Upload as usize, fresh, false, true, false, false, false, true, false));
        assert!(should_release_empty_spare(Kind::Upload as usize, fresh, true, true, false, false, false, true, true));
        assert!(should_release_empty_spare(Kind::ReadBack as usize, fresh, false, true, false, false, false, true, false));
        assert!(should_release_empty_spare(Kind::ReadBack as usize, fresh, true, true, false, false, false, true, true));
        // Non-hot kinds keep old SPARE_IDLE rule when buf_commit_pool and shared_buf_pool are off.
        assert!(should_release_empty_spare(Kind::Shared as usize, long_idle, false, true, false, false, false, true, true));
        assert!(should_release_empty_spare(Kind::GpuUpload as usize, long_idle, false, true, false, false, false, true, true));
    }

    #[test]
    fn fragmented_pool_triggers_refill_by_largest_run_not_total_free() {
        let now = Instant::now();
        let mib = 1u64 << 20;
        let mut pool = Pool::<u8> {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            ..Pool::new()
        };
        // Install two 128 MiB heaps and checkerboard-fragment them so total_free_bytes
        // reaches 128 MiB (== HEAP) while no single contiguous run exceeds 4 MiB.
        let h0 = pool.install_empty(1, HEAP, now);
        let h1 = pool.install_empty(2, HEAP, now);
        for idx in [h0, h1] {
            let slots = &mut pool.heaps[idx].as_mut().unwrap().slots;
            // Cut whole heap into 4 MiB slices, then free 16 non-adjacent 4 MiB runs = 64 MiB free per heap.
            for k in 0..32u64 {
                slots.cut(k * 4 * mib, HEAP - k * 4 * mib, 4 * mib);
            }
            for k in 0..16u64 {
                slots.give((2 * k) * 4 * mib, 4 * mib);
            }
        }
        // Total free = 128 MiB (16 * 4 MiB * 2) == HEAP, max contiguous free run = 4 MiB.
        assert_eq!(pool.total_free_bytes(), HEAP);
        assert_eq!(pool.max_free_run(), 4 * mib);

        // Record a recent 8 MiB request: target run is 16 MiB > max_free_run (4 MiB).
        pool.note_request(8 * mib);
        assert_eq!(pool.largest_recent_request(), 8 * mib);
        assert_eq!(pool.refill_target_run(HEAP), 16 * mib);

        // Under XIAOHU_ALLOC_OFF_FRAME=1: fragmented Upload and Card pools trigger refill even though sum == HEAP.
        assert!(pool.needs_refill(Kind::Upload, HEAP, true, false, false));
        assert!(pool.needs_refill(Kind::Card, HEAP, true, false, false));

        // Installing one fresh empty heap restores max_free_run == HEAP >= 16 MiB -> refill stops.
        pool.install_empty(3, HEAP, now);
        assert_eq!(pool.max_free_run(), HEAP);
        assert!(!pool.needs_refill(Kind::Upload, HEAP, true, false, false));
        assert!(!pool.needs_refill(Kind::Card, HEAP, true, false, false));
    }

    #[test]
    fn readback_pool_gets_bg_refilled_32mb_spare_when_alloc_off_frame_on() {
        let now = Instant::now();
        let long_idle = Some(SPARE_IDLE + Duration::from_secs(10));
        let fresh = Some(Duration::from_secs(1));
        let mut pool = Pool::<u8> {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            ..Pool::new()
        };

        // Compact 32 MiB ReadBack block under XIAOHU_ALLOC_OFF_FRAME=1 (0 MiB VRAM).
        assert_eq!(Kind::ReadBack.place(), crate::hostmem::Place::Pc);
        assert_eq!(readback_heap_size_for(STEP, || HEAP, true), READBACK_HEAP_OFF_FRAME);
        assert_eq!(readback_heap_size_for(MOST, || HEAP, true), READBACK_HEAP_OFF_FRAME);
        assert!(pool.needs_refill(Kind::ReadBack, READBACK_HEAP_OFF_FRAME, true, false, false));

        // Prewarmed with one 32 MiB spare: idle spare retained past SPARE_IDLE while RAM headroom holds.
        pool.install_empty(1, READBACK_HEAP_OFF_FRAME, now);
        assert!(!pool.needs_refill(Kind::ReadBack, READBACK_HEAP_OFF_FRAME, true, false, false));
        assert!(!should_release_empty_spare(Kind::ReadBack as usize, long_idle, false, true, false, false, false, true, true));

        // Released immediately when RAM headroom drops below 4 GiB or low_ram triggers, or when a 2nd spare exists.
        assert!(should_release_empty_spare(Kind::ReadBack as usize, fresh, false, true, false, false, false, true, false));
        assert!(should_release_empty_spare(Kind::ReadBack as usize, fresh, true, true, false, false, false, true, true));
        assert!(should_release_empty_spare(Kind::ReadBack as usize, fresh, false, true, false, false, true, true, true));
    }

    #[test]
    fn upload_heaps_in_stock_stay_while_the_pc_has_memory_and_no_longer() {
        assert_eq!(empties_kept(Some(Kind::Upload), false, 3), 3);
        assert_eq!(empties_kept(Some(Kind::Upload), true, 3), 3);
        assert_eq!(empties_kept(Some(Kind::Card), false, 3), 1, "card memory is not kept in stock");
        // As the sweep asks it, on a card under 10 GB too (`off_frame` false).
        let goes = |kept: usize, off_frame: bool, stock: usize, low_ram: bool| {
            should_release_empty_spare_with_watermarks(
                Kind::Upload as usize,
                Some(SPARE_IDLE),
                low_ram,
                off_frame_with(Kind::Upload, off_frame, stock > 0),
                false,
                false,
                kept >= empties_kept(Some(Kind::Upload), false, stock),
                true,
                !low_ram,
                false,
            )
        };
        for off_frame in [false, true] {
            assert!(!goes(0, off_frame, 3, false) && !goes(2, off_frame, 3, false));
            assert!(goes(3, off_frame, 3, false));
            assert!(goes(0, off_frame, 3, true), "memory short: all go");
        }
        assert!(!goes(0, true, 0, false) && goes(1, true, 0, false), "without it, one");
    }

    #[test]
    fn a_heap_in_parts_is_as_many_bytes_and_holds_the_largest_buffer() {
        assert_eq!(in_parts(HEAP), (32 << 20, 4));
        assert_eq!(in_parts(PC_HEAP_SMALL_RAM), (32 << 20, 2));
        assert_eq!(in_parts(CARD_HEAP_CARD12), (32 << 20, 1), "nothing to cut");
        assert_eq!(in_parts(16 << 20), (16 << 20, 1), "XIAOHU_CARD_HEAP_MB=16");
        assert_eq!(in_parts(48 << 20), (32 << 20, 2), "never less than asked for");
        assert!(in_parts(HEAP).0 >= MOST);
        // Filled up again at half, never where a heap is whole.
        assert!(parts_short(0, 4) && parts_short(1, 4) && !parts_short(2, 4));
        assert!(!parts_short(0, 1));
        if !crate::perf_flags::heap_parts() {
            assert_eq!(parts_of(Kind::Card), 1, "off, or for uploads alone");
        }
        if !crate::perf_flags::heap_parts_uploads() {
            assert_eq!(parts_of(Kind::Upload), 1, "off");
        }
        assert_eq!(parts_of(Kind::ReadBack), 1);
        // Short of memory the same bytes are kept: eight of 32 MiB for two of 128.
        use crate::upload_keep::{Empty, Memory, due, due_in_parts};
        let empties: Vec<Empty> = (0..9)
            .map(|number| Empty { number, size: PART, idle: Duration::from_millis(6_000 + number as u64) })
            .collect();
        assert_eq!(due_in_parts(&empties, Memory::Short, 4), vec![8]);
        assert_eq!(due_in_parts(&empties, Memory::Short, 1), due(&empties, Memory::Short));
        assert_eq!(due(&empties, Memory::Short).len(), 7);
    }

    #[test]
    fn the_parts_of_one_heap_are_let_go_like_that_heap() {
        use crate::upload_keep::{Empty, HOLD, IDLE, Memory, due_in_parts};
        // Past the idle time a whole one's bytes go in a second, not a part's.
        let mut empties: Vec<Empty> = (0..8)
            .map(|number| Empty { number, size: PART, idle: IDLE + Duration::from_millis(number as u64) })
            .collect();
        assert_eq!(due_in_parts(&empties, Memory::Short, 4), [7, 6, 5, 4]);
        assert_eq!(due_in_parts(&empties[..1], Memory::Short, 1), [0]);
        // Only those of them that lay idle long enough.
        empties.truncate(3);
        empties[0].idle = Duration::from_secs(1);
        assert_eq!(due_in_parts(&empties, Memory::Short, 4), [2, 1]);
        // `XIAOHU_HEAP_GROW_AHEAD` without room for a burst's second heap: all
        // four parts of the first stay, and none of the second.
        let left = |parts: usize| {
            (0..3 * parts).fold(0usize, |kept, _| {
                let release = should_release_grow_ahead_spare_capped(
                    Kind::Card,
                    Some(HOLD),
                    kept / parts,
                    HEAP_GROW_AHEAD_MAX_BURST_SPARES,
                    true,
                    true,
                    false,
                    false,
                );
                kept + usize::from(release == GrowAheadRelease::Keep)
            })
        };
        assert_eq!((left(1), left(4)), (1, 4));
        // The room asked for is a whole heap's, with the switch or without.
        assert_eq!(room_ahead(Kind::Upload), pc_heap_block());
    }

    #[test]
    fn the_stock_is_begun_before_the_world_with_memory_to_spare() {
        for early in [false, true] {
            assert_eq!(entry_target(Kind::Upload, false, UPLOAD_STOCK_AMPLE, early), UPLOAD_STOCK_AT_ENTRY);
            assert_eq!(entry_target(Kind::Upload, true, UPLOAD_STOCK_AMPLE, early), UPLOAD_STOCK_AT_ENTRY);
            assert_eq!(entry_target(Kind::Upload, false, 0, early), 0);
            assert_eq!(entry_target(Kind::Upload, true, 0, early), ENTRY_SPARES);
            assert_eq!(entry_target(Kind::Card, false, UPLOAD_STOCK_AMPLE, early), 0, "no card memory for it");
            assert_eq!(entry_target(Kind::Card, true, UPLOAD_STOCK_AMPLE, early), ENTRY_SPARES);
        }
        assert_eq!(entry_target(Kind::Upload, false, UPLOAD_STOCK, false), 0, "less than 8 GB free");
        assert_eq!(entry_target(Kind::Upload, false, UPLOAD_STOCK, true), UPLOAD_STOCK, "4 GB free will do");
        assert!(UPLOAD_STOCK_AT_ENTRY <= UPLOAD_STOCK_AMPLE, "they are kept");
        // Short of memory (no stock), with XIAOHU_UPLOAD_AHEAD_SHORT.
        for early in [false, true] {
            assert_eq!(entry_target_with(Kind::Upload, false, 0, early, true), UPLOAD_SHORT_AT_ENTRY);
            assert_eq!(entry_target_with(Kind::Upload, false, 0, early, false), 0);
            assert_eq!(entry_target_with(Kind::Card, false, 0, early, true), 0);
        }
        assert_eq!(entry_target_with(Kind::Upload, false, UPLOAD_STOCK, false, true), 0, "4 GB free: as before");
        assert_eq!(entry_target_with(Kind::Upload, false, UPLOAD_STOCK_AMPLE, false, true), UPLOAD_STOCK_AT_ENTRY);
    }

    #[test]
    fn what_is_made_early_is_kept_until_it_is_used() {
        for stock in [UPLOAD_STOCK, UPLOAD_STOCK_AMPLE] {
            assert!(entry_target(Kind::Upload, false, stock, true) <= empties_kept(Some(Kind::Upload), false, stock));
        }
    }

    #[test]
    fn the_stock_of_upload_heaps_follows_the_free_memory() {
        const GIB: u64 = 1 << 30;
        assert_eq!(upload_stock_for(Some(10 * GIB), true), UPLOAD_STOCK_AMPLE);
        assert_eq!(upload_stock_for(Some(8 * GIB), true), UPLOAD_STOCK_AMPLE);
        assert_eq!(upload_stock_for(Some(8 * GIB - 1), true), UPLOAD_STOCK);
        assert_eq!(upload_stock_for(Some(4 * GIB), true), UPLOAD_STOCK);
        // There `XIAOHU_UPLOAD_HEAP_KEEP` decides alone.
        assert_eq!(upload_stock_for(Some(4 * GIB - 1), true), 0);
        assert_eq!(upload_stock_for(None, true), 0);
        assert_eq!(upload_stock_for(Some(10 * GIB), false), 0, "commit is short");
    }

    /// Upload heaps made in two minutes after the first four seconds, on
    /// whichever thread, for bursts of twelve arenas every two seconds.
    fn made_in_play(block: u64, stock: usize) -> (u64, usize) {
        let start = Instant::now();
        let demand = wide(2000);
        let mut pool: Pool<u8> = Pool::new();
        let mut held: std::collections::VecDeque<(usize, u64)> = Default::default();
        let (mut made, mut most) = (0u64, 0usize);
        for ms in (0..120_000u64).step_by(28) {
            let now = start + Duration::from_millis(ms);
            let in_play = u64::from(ms >= 4000);
            while held.len() < demand(ms) {
                let piece = match pool.request(MOST, || now) {
                    Some(HeapRequest::Existing(_, number, at, _)) => (number, at),
                    _ => {
                        made += in_play;
                        let number = pool.install_empty(0, block, now);
                        let h = pool.heaps[number].as_mut().unwrap();
                        h.empty_since = None;
                        assert!(h.slots.cut(0, block, MOST));
                        (number, 0)
                    }
                };
                held.push_back(piece);
                if pool.needs_refill(Kind::Upload, block, true, false, false) {
                    made += in_play;
                    pool.install_empty(0, block, now);
                }
            }
            while held.len() > demand(ms) {
                let (number, at) = held.pop_front().unwrap();
                let h = pool.heaps[number].as_mut().unwrap();
                h.slots.give(at, MOST);
                if !h.empty() {
                    continue;
                }
                h.empty_since = Some(now);
                if pool.empty_heap_count() > empties_kept(Some(Kind::Upload), false, stock) {
                    pool.take_numbers(&[number]);
                }
            }
            most = most.max(pool.heaps.iter().flatten().count());
        }
        (made, most)
    }

    #[test]
    fn with_memory_to_spare_bursts_of_uploads_make_no_heap_after_the_first_seconds() {
        for block in [HEAP, PC_HEAP_SMALL_RAM] {
            let (before, most_before) = made_in_play(block, 0);
            let (after, most_after) = made_in_play(block, UPLOAD_STOCK_AMPLE);
            assert!(before > 50, "block={block}: {before}");
            assert_eq!(after, 0, "block={block}");
            // What is kept was in use at once before, too.
            assert_eq!(most_after, most_before, "block={block}");
        }
    }

    #[test]
    fn a_world_about_to_appear_has_two_card_and_upload_heaps_kept_and_no_other_kind() {
        for kind in [Kind::Card, Kind::Upload] {
            assert_eq!(empties_kept(Some(kind), true, 0), 2, "{}", kind.name());
            assert_eq!(empties_kept(Some(kind), false, 0), 1, "{}", kind.name());
        }
        for kind in [Kind::ReadBack, Kind::Shared, Kind::GpuUpload, Kind::Brief] {
            assert_eq!(empties_kept(Some(kind), true, 0), 1, "{}", kind.name());
        }
        assert_eq!(empties_kept(None, true, 0), 1);
        // The sweep's rule as `put_back` asks it, with the room there: the
        // second goes once the entry is over, and at once under pressure.
        let goes = |kept: usize, entry: bool, trim: bool| {
            should_release_empty_spare_with_watermarks(
                Kind::Card as usize,
                Some(Duration::from_secs(1)),
                false,
                true,
                false,
                false,
                kept >= empties_kept(Some(Kind::Card), entry, 0),
                true,
                true,
                trim,
            )
        };
        assert!(!goes(0, true, false) && !goes(1, true, false) && goes(2, true, false));
        assert!(!goes(0, false, false) && goes(1, false, false));
        assert!(goes(0, true, true));
    }

    /// With `XIAOHU_HEAP_GROW_AHEAD` on as well: its sweeps leave what the
    /// entry and the stock keep, and the numbers do not add up.
    #[test]
    fn grow_ahead_sweeps_leave_the_heaps_of_the_entry_and_the_stock() {
        let fresh = Some(Duration::from_millis(500));
        // The empty heaps of `made` that the sweep leaves.
        let left = |made: usize, kind: Kind, ahead: usize, entry: bool, stock: usize| {
            let most = empties_kept_beside(ahead, Some(kind), entry, stock);
            (0..made).fold(0, |kept, _| {
                let release = should_release_grow_ahead_spare_capped(kind, fresh, kept, most, true, true, true, false);
                kept + usize::from(release == GrowAheadRelease::Keep)
            })
        };
        assert_eq!(left(6, Kind::Card, 1, true, 0), ENTRY_SPARES);
        assert_eq!(left(6, Kind::Upload, 1, false, UPLOAD_STOCK), UPLOAD_STOCK);
        // All at once: three upload heaps and two of the card's.
        assert_eq!(left(6, Kind::Upload, HEAP_GROW_AHEAD_MAX_BURST_SPARES, true, UPLOAD_STOCK), 3);
        assert_eq!(left(6, Kind::Card, HEAP_GROW_AHEAD_MAX_BURST_SPARES, true, UPLOAD_STOCK), 2);
        // Without the two, as before.
        assert_eq!(left(6, Kind::Card, 1, false, 0), 1);
        assert_eq!(left(6, Kind::ReadBack, 1, true, UPLOAD_STOCK), 1);
    }

    /// A card under 10 GB: no heap is held ahead in its memory, but the
    /// upload heap, which lies in the PC's.
    #[test]
    fn upload_ahead_makes_and_keeps_an_upload_heap_only() {
        let now = Instant::now();
        let long_idle = Some(BRIEF_IDLE + Duration::from_secs(10));
        let mut pool = Pool::<u8> {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            ..Pool::new()
        };
        let ahead = |kind| off_frame_with(kind, false, true);
        for kind in ALL_KINDS {
            let upload = kind == Kind::Upload;
            assert!(!off_frame_with(kind, false, false));
            assert!(off_frame_with(kind, true, false) && off_frame_with(kind, true, true));
            assert_eq!(ahead(kind), upload);
            assert_eq!(pool.needs_refill(kind, HEAP, ahead(kind), false, false), upload);
            // One used heap stays although it lay idle for long, with room in
            // the PC's memory; before the switch it went after `SPARE_IDLE`.
            let goes = |idle, kept, room| {
                should_release_empty_spare(kind as usize, idle, false, ahead(kind), false, false, kept, true, room)
            };
            assert_eq!(goes(long_idle, false, true), !upload);
            assert!(goes(long_idle, false, false));
            assert!(!upload || goes(Some(Duration::ZERO), true, true), "a second one goes");
        }
        // The one held is enough: no other is made beside it.
        pool.install_empty(1, HEAP, now);
        assert!(!pool.needs_refill(Kind::Upload, HEAP, ahead(Kind::Upload), false, false));
    }

    #[test]
    fn alloc_off_frame_off_leaves_refill_and_readback_decision_unchanged() {
        let now = Instant::now();
        let long_idle = Some(SPARE_IDLE + Duration::from_secs(10));
        let fresh = Some(Duration::from_secs(1));
        let mib = 1u64 << 20;
        let mut pool = Pool::<u8> {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            ..Pool::new()
        };

        // With all switches OFF: no kind triggers bg refill, ReadBack uses legacy pc_block, spares expire at SPARE_IDLE.
        for kind in [Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared, Kind::GpuUpload] {
            assert!(!bg_refill_enabled_for(kind, false, false, false));
            assert!(!pool.needs_refill(kind, HEAP, false, false, false));
        }
        assert_eq!(readback_heap_size_for(STEP, || HEAP, false), HEAP);
        assert!(should_release_empty_spare(Kind::ReadBack as usize, long_idle, false, false, false, false, false, true, true));
        assert!(!should_release_empty_spare(Kind::ReadBack as usize, fresh, false, false, false, false, false, true, true));

        // With alloc_off_frame=false and buf_commit_pool=true: fragmented Card pool with total_free == HEAP
        // keeps the legacy sum-based decision (false), proving the new largest-run rule is strictly gated on alloc_off_frame.
        let h0 = pool.install_empty(1, HEAP, now);
        let h1 = pool.install_empty(2, HEAP, now);
        for idx in [h0, h1] {
            let slots = &mut pool.heaps[idx].as_mut().unwrap().slots;
            for k in 0..32u64 {
                slots.cut(k * 4 * mib, HEAP - k * 4 * mib, 4 * mib);
            }
            for k in 0..16u64 {
                slots.give((2 * k) * 4 * mib, 4 * mib);
            }
        }
        pool.note_request(16 * mib);
        assert_eq!(pool.total_free_bytes(), HEAP);
        assert_eq!(pool.max_free_run(), 4 * mib);
        assert!(!pool.needs_refill(Kind::Card, HEAP, false, true, false));
        assert!(pool.needs_refill(Kind::Card, HEAP, true, true, false));
    }

    #[test]
    fn buf_commit_pool_enables_card_shared_and_gpu_upload_refill_and_spares() {
        let long_idle = Some(SPARE_IDLE + Duration::from_secs(5));
        let fresh = Some(Duration::from_secs(1));
        let pool = Pool::<u8> {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            ..Pool::new()
        };

        // When only BUF_COMMIT_POOL is ON: Card, Shared, GpuUpload refill; Upload and ReadBack do not.
        assert!(pool.needs_refill(Kind::Card, HEAP, false, true, false));
        assert!(!pool.needs_refill(Kind::Upload, HEAP, false, true, false));
        assert!(!pool.needs_refill(Kind::ReadBack, HEAP, false, true, false));
        assert!(pool.needs_refill(Kind::Shared, HEAP, false, true, false));
        assert!(pool.needs_refill(Kind::GpuUpload, GPU_UPLOAD_HEAP, false, true, false));

        // GpuUpload accounts on the card side and uses bounded 64 / 32 MiB blocks.
        assert_eq!(Kind::GpuUpload.place(), crate::hostmem::Place::Card);
        assert_eq!(gpu_upload_heap_size_for_profile(4 << 20, false), GPU_UPLOAD_HEAP);
        assert_eq!(gpu_upload_heap_size_for_profile(4 << 20, true), GPU_UPLOAD_HEAP_CARD12);
        assert_eq!(gpu_upload_heap_size_for_profile(96 << 20, true), 96 << 20);

        // BUF_COMMIT_POOL retains 1 spare each of Card, Shared, GpuUpload while headroom holds.
        assert!(!should_release_empty_spare(Kind::Card as usize, long_idle, false, false, true, false, false, true, true));
        assert!(!should_release_empty_spare(Kind::Shared as usize, long_idle, false, false, true, false, false, true, true));
        assert!(!should_release_empty_spare(Kind::GpuUpload as usize, long_idle, false, false, true, false, false, true, true));
        // Evicted immediately on pressure or second spare.
        assert!(should_release_empty_spare(Kind::GpuUpload as usize, fresh, false, false, true, false, false, false, true));
        assert!(should_release_empty_spare(Kind::Shared as usize, fresh, false, false, true, false, false, true, false));
        assert!(should_release_empty_spare(Kind::Shared as usize, fresh, true, false, true, false, false, true, true));
        assert!(should_release_empty_spare(Kind::GpuUpload as usize, fresh, false, false, true, false, true, true, true));
    }

    #[test]
    fn request_fresh_slices_coalesced_tail_without_wasting_reused_prefix() {
        let now = Instant::now();
        let mut pool = Pool::<u8> {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            ..Pool::new()
        };
        pool.install_empty(7, 3 * STEP, now);

        // Allocate first slice [0, STEP) and free it: it coalesces with untouched [STEP, 3*STEP).
        assert_eq!(pool.request(STEP, || now), Some(HeapRequest::Existing(7, 0, 0, true)));
        pool.heaps[0].as_mut().unwrap().slots.give(0, STEP);
        assert_eq!(pool.total_free_bytes(), 3 * STEP);

        // request_fresh must cut from fresh_from (STEP), NOT 0, preserving [0, STEP) as reusable free space.
        assert_eq!(pool.request_fresh(STEP, || now), Some(HeapRequest::Existing(7, 0, STEP, true)));
        assert_eq!(pool.request_fresh(STEP, || now), Some(HeapRequest::Existing(7, 0, 2 * STEP, true)));
        // Now only reused [0, STEP) remains: request_fresh returns None (does NOT force a heap grow).
        assert_eq!(pool.total_free_bytes(), STEP);
        assert_eq!(pool.request_fresh(STEP, || now), None);
        // Normal request still reuses [0, STEP) cleanly.
        assert_eq!(pool.request(STEP, || now), Some(HeapRequest::Existing(7, 0, 0, false)));
        // With 0 free bytes left, request_fresh can begin a Grow.
        assert_eq!(pool.request_fresh(STEP, || now), Some(HeapRequest::Grow(0)));
    }

    #[test]
    fn take_empty_heaps_releases_only_fully_empty_heaps_and_respects_retired_pieces() {
        let now = Instant::now();
        let mut pool = Pool::<u8> {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            ..Pool::new()
        };
        let empty_idx = pool.install_empty(1, 2 * STEP, now);
        let live_idx = pool.install_empty(2, 2 * STEP, now);
        let retiring_idx = pool.install_empty(3, 2 * STEP, now);

        // Take a live slice from heap 2 and a retiring slice from heap 3.
        pool.heaps[live_idx].as_mut().unwrap().slots.cut(0, 2 * STEP, STEP);
        {
            let slots = &mut pool.heaps[retiring_idx].as_mut().unwrap().slots;
            slots.cut(0, 2 * STEP, STEP);
            slots.retire(0, STEP, 10, 5);
        }

        // Before submission 10 finishes, only heap 1 is empty.
        let got = pool.take_empty_heaps(true, 5, false);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].heap, 1);
        assert!(pool.heaps[empty_idx].is_none());
        assert!(pool.heaps[live_idx].is_some());
        assert!(pool.heaps[retiring_idx].is_some());

        // Once submission 10 finishes, heap 3's retired piece is reclaimed and it releases too.
        let got2 = pool.take_empty_heaps(true, 10, false);
        assert_eq!(got2.len(), 1);
        assert_eq!(got2[0].heap, 3);
        assert!(pool.heaps[live_idx].is_some());
    }

    #[test]
    fn watermarks_release_empty_card_spares_and_pause_card_refill() {
        let fresh = Some(Duration::from_secs(1));
        // Without trim_pressure, fresh unmanaged card spare is kept.
        assert!(!should_release_empty_spare_with_watermarks(
            Kind::Card as usize, fresh, false, false, false, false, false, true, true, false
        ));
        // Under trim_pressure, even a fresh unmanaged card or GpuUpload spare releases immediately.
        assert!(should_release_empty_spare_with_watermarks(
            Kind::Card as usize, fresh, false, false, false, false, false, true, true, true
        ));
        assert!(should_release_empty_spare_with_watermarks(
            Kind::GpuUpload as usize, fresh, false, false, false, false, false, true, true, true
        ));
        // PC-side Upload/ReadBack/Shared spares are unaffected by card trim_pressure.
        assert!(!should_release_empty_spare_with_watermarks(
            Kind::Upload as usize, fresh, false, false, false, false, false, true, true, true
        ));
        assert!(!should_release_empty_spare_with_watermarks(
            Kind::Shared as usize, fresh, false, false, false, false, false, true, true, true
        ));

        // Low reserve skips speculative background pre-allocation only for card-side heaps.
        assert!(!should_skip_card_refill(Kind::Card, false));
        assert!(should_skip_card_refill(Kind::Card, true));
        assert!(should_skip_card_refill(Kind::GpuUpload, true));
        assert!(!should_skip_card_refill(Kind::Upload, true));
        assert!(!should_skip_card_refill(Kind::Shared, true));
    }
}

#[cfg(test)]
mod shared_buf_pool_tests {
    use super::*;

    fn empty_pool() -> Pool<u8> {
        Pool::new()
    }

    #[test]
    fn shared_buf_pool_size_classes_and_nonblocking_fallback() {
        // Placement rounding (64 KiB step) and >32 MiB ceiling -> fallback.
        assert_eq!(shared_pool_slice_len(0), Some(STEP));
        assert_eq!(shared_pool_slice_len(1), Some(STEP));
        assert_eq!(shared_pool_slice_len(256), Some(STEP));
        assert_eq!(shared_pool_slice_len(STEP), Some(STEP));
        assert_eq!(shared_pool_slice_len(STEP + 1), Some(2 * STEP));
        assert_eq!(shared_pool_slice_len(512 << 10), Some(512 << 10));
        assert_eq!(shared_pool_slice_len(1 << 20), Some(1 << 20));
        assert_eq!(shared_pool_slice_len(4 << 20), Some(4 << 20));
        assert_eq!(shared_pool_slice_len(MOST), Some(MOST));
        assert_eq!(shared_pool_slice_len(MOST + 1), None);
        assert_eq!(shared_pool_slice_len(64 << 20), None);
        assert_eq!(shared_pool_slice_len(u64::MAX), None);

        // Empty pool: never grows synchronously on caller; triggers background refill.
        let now = Instant::now();
        let mut pool: Pool<u8> = Pool::new();
        assert_eq!(pool.request_existing_only(STEP, true), (None, false));
        assert!(pool.needs_refill(Kind::Shared, SHARED_BUF_POOL_BLOCK, false, false, true));

        // Prewarmed with one 32 MiB heap: 32 MiB idle, no extra refill needed yet.
        pool.install_empty(1, SHARED_BUF_POOL_BLOCK, now);
        assert_eq!(pool.total_free_bytes(), SHARED_BUF_POOL_BLOCK);
        assert!(!pool.needs_refill(Kind::Shared, SHARED_BUF_POOL_BLOCK, false, false, true));

        // Allocate across size classes: 64 KiB, 128 KiB, 256 KiB, 1 MiB, 4 MiB.
        for sz in [STEP, 2 * STEP, 4 * STEP, 1 << 20, 4 << 20] {
            let (fit, _) = pool.request_existing_only(sz, true);
            assert!(fit.is_some(), "size {sz} must fit in prewarmed 32 MiB heap");
        }

        // Requesting 32 MiB when < 32 MiB remains falls back immediately (no sync grow).
        assert_eq!(pool.request_existing_only(MOST, true), (None, false));

        // Crossing below 16 MiB free triggers background refill while still serving fits.
        let (big, _) = pool.request_existing_only(12 << 20, true);
        assert!(big.is_some());
        assert!(pool.total_free_bytes() < SHARED_BUF_POOL_BLOCK / 2);
        assert!(pool.needs_refill(Kind::Shared, SHARED_BUF_POOL_BLOCK, false, false, true));

        // Exhausting remaining space returns None (fallback), never waits or grows.
        let rem = pool.total_free_bytes();
        assert!(pool.request_existing_only(rem, true).0.is_some());
        assert_eq!(pool.total_free_bytes(), 0);
        assert_eq!(pool.request_existing_only(STEP, true), (None, false));
    }

    #[test]
    fn shared_buf_pool_reused_slice_stays_dirty_until_bg_scrubbed_to_zero() {
        let now = Instant::now();
        let heap_size = 2 * STEP;
        let mut pool: Pool<u8> = Pool::new();
        pool.install_empty(9, heap_size, now);
        let mut backing = vec![0u8; heap_size as usize];

        // First slice [0, STEP) is fresh and D3D12-zeroed.
        let (fit1, _) = pool.request_existing_only(STEP, true);
        let (_, _, at1, fresh1) = fit1.unwrap();
        assert_eq!((at1, fresh1), (0, true));
        assert!(backing[0..STEP as usize].iter().all(|&b| b == 0));

        // Previous owner fills it with non-zero bytes and retires at submission 10 while finished == 9.
        backing[0..STEP as usize].fill(0xA5);
        pool.heaps[0].as_mut().unwrap().slots.retire_dirty(at1, STEP, 10, 9);

        // Before submission 10 finishes: cannot be allocated, cannot be scrubbed, heap not empty.
        assert!(!pool.heaps[0].as_ref().unwrap().empty());
        assert!(!pool.has_dirty());
        assert_eq!(pool.heaps[0].as_mut().unwrap().slots.take_dirty_range(SCRUB_CHUNK), None);

        // Take the untouched upper half [STEP, 2*STEP) so only the retiring slice remains.
        let (fit2, _) = pool.request_existing_only(STEP, true);
        assert_eq!(fit2, Some((9, 0, STEP, true)));

        // Submission 10 finishes -> moves to `dirty`, NOT `free`: caller must still fall back (never gets unzeroed slice).
        assert!(pool.heaps[0].as_mut().unwrap().slots.reclaim_to(10, true));
        assert!(pool.has_dirty());
        assert_eq!(pool.total_free_bytes(), 0);
        assert_eq!(pool.request_existing_only(STEP, true), (None, false));

        // Return upper half directly into dirty too -> adjacent dirty ranges coalesce into [0, 2*STEP).
        backing[STEP as usize..heap_size as usize].fill(0x5A);
        pool.heaps[0].as_mut().unwrap().slots.give_dirty(STEP, STEP);
        assert_eq!(pool.heaps[0].as_ref().unwrap().slots.dirty.len(), 1);
        assert_eq!(pool.heaps[0].as_ref().unwrap().slots.dirty_bytes, heap_size);

        // Background worker checks out coalesced dirty range: while scrubbing, heap cannot be released.
        let (scrub_at, scrub_len) = pool.heaps[0]
            .as_mut()
            .unwrap()
            .slots
            .take_dirty_range(SCRUB_CHUNK)
            .unwrap();
        assert_eq!((scrub_at, scrub_len), (0, heap_size));
        assert!(!pool.heaps[0].as_ref().unwrap().empty(), "heap must stay pinned while scrubbing");
        assert_eq!(pool.request_existing_only(STEP, true), (None, false));

        // Background worker zeroes backing and finishes scrub -> full heap returns to clean `free`.
        backing[scrub_at as usize..(scrub_at + scrub_len) as usize].fill(0);
        pool.heaps[0].as_mut().unwrap().slots.finish_scrub(scrub_at, scrub_len, true);
        assert!(pool.heaps[0].as_ref().unwrap().empty());
        assert_eq!(pool.total_free_bytes(), heap_size);

        // Caller now gets reused slice [0, STEP) already zeroed with zero caller memset.
        let (fit3, _) = pool.request_existing_only(STEP, true);
        assert_eq!(fit3, Some((9, 0, 0, false)));
        assert!(backing[0..STEP as usize].iter().all(|&b| b == 0));

        // If a background scrub fails (e.g. device removed), the slice is withheld permanently and never handed out unzeroed.
        backing[0..STEP as usize].fill(0xCC);
        pool.heaps[0].as_mut().unwrap().slots.give_dirty(0, STEP);
        let (fail_at, fail_len) = pool.heaps[0]
            .as_mut()
            .unwrap()
            .slots
            .take_dirty_range(SCRUB_CHUNK)
            .unwrap();
        pool.heaps[0].as_mut().unwrap().slots.finish_scrub(fail_at, fail_len, false);
        assert!(pool.heaps[0].as_ref().unwrap().slots.has_unusable());
        assert_eq!(pool.total_free_bytes(), STEP);
        // Only the still-clean [STEP, 2*STEP) can be allocated; [0, STEP) is never returned.
        assert_eq!(pool.request_existing_only(STEP, true), (Some((9, 0, STEP, false)), false));
        assert_eq!(pool.request_existing_only(STEP, true), (None, false));
    }

    #[test]
    fn shared_buf_pool_enables_only_shared_32mb_and_defers_to_buf_commit_pool() {
        let long_idle = Some(SPARE_IDLE + Duration::from_secs(5));
        let fresh = Some(Duration::from_secs(1));
        let pool = empty_pool();

        // Standalone XIAOHU_SHARED_BUF_POOL: ONLY Kind::Shared refills, 32 MiB block, 0 MiB VRAM.
        assert!(pool.needs_refill(Kind::Shared, SHARED_BUF_POOL_BLOCK, false, false, true));
        assert!(!pool.needs_refill(Kind::Card, HEAP, false, false, true));
        assert!(!pool.needs_refill(Kind::Upload, HEAP, false, false, true));
        assert!(!pool.needs_refill(Kind::ReadBack, HEAP, false, false, true));
        assert!(!pool.needs_refill(Kind::GpuUpload, GPU_UPLOAD_HEAP, false, false, true));
        assert_eq!(shared_heap_size_for(STEP, || HEAP, false, true), SHARED_BUF_POOL_BLOCK);
        assert_eq!(refill_low_water(Kind::Shared, SHARED_BUF_POOL_BLOCK, false, true), SHARED_BUF_POOL_BLOCK / 2);

        // Retains 1 Shared spare past SPARE_IDLE while RAM headroom holds; releases 2nd spare or under RAM pressure.
        assert!(!should_release_empty_spare(Kind::Shared as usize, long_idle, false, false, false, true, false, true, true));
        assert!(should_release_empty_spare(Kind::Shared as usize, fresh, false, false, false, true, true, true, true));
        assert!(should_release_empty_spare(Kind::Shared as usize, fresh, true, false, false, true, false, true, true));
        assert!(should_release_empty_spare(Kind::Shared as usize, fresh, false, false, false, true, false, true, false));
        // Card and GpuUpload stay unmanaged (released after SPARE_IDLE).
        assert!(should_release_empty_spare(Kind::Card as usize, long_idle, false, false, false, true, false, true, true));
        assert!(should_release_empty_spare(Kind::GpuUpload as usize, long_idle, false, false, false, true, false, true, true));

        // When BOTH BUF_COMMIT_POOL and SHARED_BUF_POOL are on, BUF_COMMIT_POOL wins unchanged.
        assert_eq!(shared_heap_size_for(STEP, || HEAP, true, true), HEAP);
        assert_eq!(refill_low_water(Kind::Shared, HEAP, true, true), HEAP);
        assert!(pool.needs_refill(Kind::Card, HEAP, false, true, true));
        assert!(pool.needs_refill(Kind::Shared, HEAP, false, true, true));
        assert!(pool.needs_refill(Kind::GpuUpload, GPU_UPLOAD_HEAP, false, true, true));
    }

    #[test]
    fn card_heaps_and_what_stands_in_for_them_leave_the_card_with_the_targets() {
        // Ray tracing structures lie in card heaps, or alone where those are
        // refused (`crate::rt` `committed_buffer`, which asks here).
        let target = crate::residency::for_texture_flags(1);
        assert_eq!([Kind::Card, Kind::Brief].map(|k| Some(k.residency_priority())), [target; 2]);
        assert_eq!(target, Some(crate::residency::Priority::Critical));
    }

    #[test]
    fn shared_buf_pool_hostmem_and_residency_match_committed_path() {
        let committed_props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        // Same hostmem place (Pc, 0 VRAM) and same residency priority (Low).
        assert_eq!(Kind::Shared.place(), crate::hostmem::place_of(&committed_props));
        assert_eq!(Kind::Shared.place(), crate::hostmem::Place::Pc);
        assert_eq!(Kind::Shared.residency_priority(), crate::residency::Priority::Low);

        // Every pooled size matches the committed buffer's 64 KiB rounded accounting.
        for size in [0u64, 1, 256, 65_536, 65_537, 256 << 10, 1 << 20, 16 << 20, MOST] {
            let committed_bytes = size.max(1).next_multiple_of(64 << 10);
            let pooled_bytes = shared_pool_slice_len(size).expect("within MOST");
            assert_eq!(pooled_bytes, committed_bytes, "size={size}");
        }

        // Verify live hostmem delta on Pool::Diagnostics (Pc only, Card untouched) and clean teardown.
        let before = crate::hostmem::now();
        let heap_bytes = SHARED_BUF_POOL_BLOCK;
        let slice_bytes = shared_pool_slice_len(300_000).unwrap();
        assert_eq!(slice_bytes, 300_000u64.next_multiple_of(64 << 10));

        crate::hostmem::heap_of_pieces(Kind::Shared.place(), heap_bytes);
        crate::hostmem::piece(crate::hostmem::Pool::Diagnostics, Kind::Shared.place(), slice_bytes);
        let during = crate::hostmem::now();
        assert_eq!(
            during.pools[crate::hostmem::Pool::Diagnostics as usize][crate::hostmem::Place::Pc as usize]
                - before.pools[crate::hostmem::Pool::Diagnostics as usize][crate::hostmem::Place::Pc as usize],
            slice_bytes
        );
        assert_eq!(
            during.pools[crate::hostmem::Pool::Diagnostics as usize][crate::hostmem::Place::Card as usize],
            before.pools[crate::hostmem::Pool::Diagnostics as usize][crate::hostmem::Place::Card as usize],
            "shared buffer pool must account 0 bytes on the card"
        );

        crate::hostmem::piece_back(crate::hostmem::Pool::Diagnostics, Kind::Shared.place(), slice_bytes);
        crate::hostmem::heap_of_pieces_gone(Kind::Shared.place(), heap_bytes);
        let after = crate::hostmem::now();
        assert_eq!(
            after.pools[crate::hostmem::Pool::Diagnostics as usize][crate::hostmem::Place::Pc as usize],
            before.pools[crate::hostmem::Pool::Diagnostics as usize][crate::hostmem::Place::Pc as usize]
        );
    }

    #[test]
    fn shared_buf_pool_status_line_formats_hits_fallbacks_and_largest_request() {
        let line = format_shared_buf_pool_line(
            18,
            1,
            SharedPoolStats {
                hits: 420,
                fallbacks: 3,
                largest_request: 16 << 20,
                scrubbed: 95,
            },
        );
        assert_eq!(
            line,
            "  shared buffer pool (XIAOHU_SHARED_BUF_POOL): +18 hits (+1 fallbacks) since last line; total 420 hits, 3 fallbacks, 95 scrubbed, largest request 16384 KiB"
        );
    }
    #[test]
    fn placed_buffer_initial_state_normalizes_buffers_to_d3d12_rules() {
        assert_eq!(
            placed_buffer_initial_state(Kind::Card, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON
        );
        assert_eq!(
            placed_buffer_initial_state(Kind::Brief, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON
        );
        assert_eq!(
            placed_buffer_initial_state(
                Kind::Card,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            ),
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE
        );
        assert_eq!(
            placed_buffer_initial_state(
                Kind::Brief,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            ),
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE
        );
        assert_eq!(
            placed_buffer_initial_state(
                Kind::Shared,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            ),
            D3D12_RESOURCE_STATE_COMMON
        );
        assert_eq!(
            placed_buffer_initial_state(Kind::Shared, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON
        );
        assert_eq!(
            placed_buffer_initial_state(Kind::GpuUpload, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON
        );
        assert_eq!(
            placed_buffer_initial_state(Kind::Upload, D3D12_RESOURCE_STATE_COMMON),
            D3D12_RESOURCE_STATE_GENERIC_READ
        );
        assert_eq!(
            placed_buffer_initial_state(Kind::ReadBack, D3D12_RESOURCE_STATE_COMMON),
            D3D12_RESOURCE_STATE_COPY_DEST
        );
    }

    #[test]
    fn spare_budget_gates_device_local_and_host_visible_kinds_independently() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        let regular_kinds = [Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared, Kind::GpuUpload];
        let make = |budget, used, nl_budget, nl_used, spill| {
            let local = crate::cardmem::Figures { budget, system: budget, used };
            let card_spare_ceiling = if spill {
                crate::cardmem::SPARE_LEAST
            } else {
                (local.target().saturating_sub(used) / 2)
                    .clamp(crate::cardmem::SPARE_LEAST, crate::cardmem::SPARE_MOST)
            };
            Some(SpareBudget {
                local,
                card_spare_ceiling,
                non_local_budget: nl_budget,
                non_local_used: nl_used,
            })
        };

        // `Brief` always expires once idle regardless of budget.
        assert!(!should_retain_spare_under_budget(Kind::Brief, None));

        // No DXGI figures: keep all regular spares.
        for kind in regular_kinds {
            assert!(should_retain_spare_under_budget(kind, None));
        }

        // >= 10 GiB VRAM + ample headroom + ample non-local: keep all regular spares, still drop Brief.
        let ample = make(15200 * MIB, 10000 * MIB, 16 * GIB, 2 * GIB, false);
        assert!(!should_retain_spare_under_budget(Kind::Brief, ample));
        for kind in regular_kinds {
            assert!(should_retain_spare_under_budget(kind, ample));
        }

        // 8 GiB VRAM (< 10 GiB) + ample non-local: drop Card/GpuUpload/Brief, keep Upload/ReadBack/Shared.
        let small_vram = make(8 * GIB, 4 * GIB, 16 * GIB, GIB, false);
        assert!(!should_retain_spare_under_budget(Kind::Card, small_vram));
        assert!(!should_retain_spare_under_budget(Kind::GpuUpload, small_vram));
        assert!(!should_retain_spare_under_budget(Kind::Brief, small_vram));
        assert!(should_retain_spare_under_budget(Kind::Upload, small_vram));
        assert!(should_retain_spare_under_budget(Kind::ReadBack, small_vram));
        assert!(should_retain_spare_under_budget(Kind::Shared, small_vram));

        // Spill pressure drops Card/GpuUpload/Brief; tight non-local drops Upload/ReadBack/Shared.
        let spill = make(16 * GIB, 12 * GIB, 8 * GIB, 7800 * MIB, true);
        for kind in ALL_KINDS {
            assert!(!should_retain_spare_under_budget(kind, spill));
        }
    }

    #[test]
    fn sweep_idle_before_grow_samples_outside_lock_and_respects_skip_kind_and_idle_age() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;
        let table: Mutex<[Pool<u8>; KIND_COUNT]> = Mutex::new([const { Pool::new() }; KIND_COUNT]);
        let start = Instant::now();
        {
            let mut pools = table.lock().unwrap();
            for (idx, kind) in ALL_KINDS.into_iter().enumerate() {
                pools[kind as usize].heaps.push(Some(Heap {
                    heap: idx as u8,
                    slots: HeapSlots::new(HEAP),
                    empty_since: Some(start),
                    pregrown: false,
                }));
            }
        }
        let tight = Some(SpareBudget {
            local: crate::cardmem::Figures { budget: 8 * GIB, system: 8 * GIB, used: 4 * GIB },
            card_spare_ceiling: crate::cardmem::SPARE_LEAST,
            non_local_budget: 16 * GIB,
            non_local_used: GIB,
        });
        // Before SPARE_IDLE: never samples cardmem and releases nothing.
        sweep_idle_before_grow(
            &table,
            start + SPARE_IDLE - Duration::from_millis(1),
            Some(Kind::Upload),
            false,
            || panic!("must not sample cardmem before SPARE_IDLE"),
            |_, _| panic!("must not release before SPARE_IDLE"),
        );
        // At SPARE_IDLE skipping GpuUpload: samples outside lock, releases only Card (Brief needs BRIEF_IDLE, host-visible retained).
        let mut released = Vec::new();
        sweep_idle_before_grow(
            &table,
            start + SPARE_IDLE,
            Some(Kind::GpuUpload),
            false,
            || {
                assert!(table.try_lock().is_ok(), "cardmem sampled under POOLS");
                tight
            },
            |kind, h| {
                assert!(table.try_lock().is_ok(), "heap dropped under POOLS");
                released.push((kind as usize, h.heap));
            },
        );
        assert_eq!(released, vec![(Kind::Card as usize, 0)]);
        assert_eq!(
            table.lock().unwrap().iter().map(|p| p.heaps.iter().flatten().count()).sum::<usize>(),
            5
        );
        // At BRIEF_IDLE skipping GpuUpload: Brief is also released outside POOLS.
        released.clear();
        sweep_idle_before_grow(
            &table,
            start + BRIEF_IDLE,
            Some(Kind::GpuUpload),
            false,
            || {
                assert!(table.try_lock().is_ok(), "cardmem sampled under POOLS");
                tight
            },
            |kind, h| {
                assert!(table.try_lock().is_ok(), "heap dropped under POOLS");
                released.push((kind as usize, h.heap));
            },
        );
        assert_eq!(released, vec![(Kind::Brief as usize, Kind::Brief as u8)]);
        assert_eq!(
            table.lock().unwrap().iter().map(|p| p.heaps.iter().flatten().count()).sum::<usize>(),
            4
        );
        let _ = MIB;
    }

    #[test]
    fn card_split_requires_an_explicit_one() {
        assert!(!card_split_in(None));
        for value in ["", "0 ", "on", "2"] {
            assert!(!card_split_in(Some(value.as_ref())), "{value}");
        }
        assert!(card_split_in(Some("1 ".as_ref())));
        assert_eq!(Kind::Brief.place(), crate::hostmem::Place::Card);
    }

    #[test]
    fn card_split_brief_spare_expires_after_30s_outside_pool_lock() {
        use std::sync::{Arc, Weak};
        struct Probe(Weak<Mutex<[Pool<Probe>; KIND_COUNT]>>);
        impl Drop for Probe {
            fn drop(&mut self) {
                let Some(pools) = self.0.upgrade() else { return };
                assert!(pools.try_lock().is_ok(), "heap dropped under the pool lock");
            }
        }
        let pools = Arc::new(Mutex::new([const { Pool::new() }; KIND_COUNT]));
        let start = Instant::now();
        {
            let mut table = pools.lock().unwrap();
            table[Kind::Brief as usize].heaps.push(Some(Heap {
                heap: Probe(Arc::downgrade(&pools)),
                slots: HeapSlots::new(HEAP),
                empty_since: Some(start),
                pregrown: false,
            }));
        }
        let mut retired = 0usize;
        sweep_brief(&pools, start + Duration::from_secs(29), |heap| {
            drop(heap);
            retired += 1;
        });
        assert_eq!(retired, 0, "brief spare must not expire before 30 s");
        sweep_brief(&pools, start + Duration::from_secs(30), |heap| {
            drop(heap);
            retired += 1;
        });
        assert_eq!(retired, 1, "brief spare must expire at 30 s outside the pool lock");
        assert!(pools.lock().unwrap()[Kind::Brief as usize].heaps[0].is_none());
    }

    #[test]
    fn commit_pressure_expires_only_continuously_idle_spares() {
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};
        let start = Instant::now();
        for (pressure, seconds) in [(Tight, 30), (Critical, 5)] {
            let due = start + Duration::from_secs(seconds);
            let pools = Mutex::new([const { Pool::new() }; KIND_COUNT]);
            {
                let mut table = pools.lock().unwrap();
                table[Kind::Card as usize].heaps.push(Some(Heap {
                    heap: 1u8,
                    slots: HeapSlots::new(HEAP),
                    empty_since: Some(start),
                    pregrown: false,
                }));
                let mut busy = HeapSlots::new(HEAP);
                assert!(busy.take(STEP, 0).is_some());
                table[Kind::Upload as usize].heaps.push(Some(Heap {
                    heap: 2u8,
                    slots: busy,
                    empty_since: None,
                    pregrown: false,
                }));
            }
            let sweep = |at, level| {
                let mut released = Vec::new();
                sweep_pressure_spares(&pools, at, level, |kind, _| released.push(kind));
                released
            };
            assert!(sweep(due - Duration::from_millis(1), pressure).is_empty());
            assert!(sweep(due, Normal).is_empty());
            assert_eq!(sweep(due, pressure), vec![Kind::Card]);
            assert!(pools.lock().unwrap()[Kind::Upload as usize].heaps[0].is_some());
        }
    }

    #[test]
    fn grow_ahead_watermark_triggers_at_threshold_and_caps_at_one_spare() {
        const MIB: u64 = 1 << 20;
        let now = Instant::now();
        let mut pool: Pool<u8> = Pool::new();

        // Unused pool: never triggers speculative grow-ahead.
        assert!(!pool.below_grow_ahead_water(HEAP, 75));
        assert!(pool.spare_unneeded_when_idle(HEAP));

        // Install one 128 MiB heap and allocate 50% (2 x 32 MiB = 64 MiB): below 75% watermark
        // and max_free_run (64 MiB) >= 2 * largest_recent_request (64 MiB).
        let idx0 = pool.install_empty(1, HEAP, now);
        assert!(pool.heaps[idx0].as_ref().unwrap().pregrown);
        assert!(matches!(
            pool.request(32 * MIB, || now),
            Some(HeapRequest::Existing(1, 0, 0, true))
        ));
        assert!(!pool.heaps[idx0].as_ref().unwrap().pregrown);
        assert!(matches!(
            pool.request(32 * MIB, || now),
            Some(HeapRequest::Existing(1, 0, _, true))
        ));
        assert!(!pool.below_grow_ahead_water(HEAP, 75));
        assert!(pool.needs_refill_with_grow_ahead(Kind::Card, HEAP, false, false, false, 75) == false);

        // Push usage to 75% (96 MiB / 128 MiB): crosses watermark -> triggers 1 spare.
        assert!(matches!(
            pool.request(32 * MIB, || now),
            Some(HeapRequest::Existing(1, 0, _, true))
        ));
        assert!(pool.usage_above_watermark(75));
        assert!(pool.below_grow_ahead_water(HEAP, 75));
        assert!(pool.needs_refill_with_grow_ahead(Kind::Card, HEAP, false, false, false, 75));
        assert!(pool.needs_refill_with_grow_ahead(Kind::Upload, HEAP, false, false, false, 75));
        assert!(!pool.needs_refill_with_grow_ahead(Kind::Brief, HEAP, false, false, false, 75));

        // Install 1 empty spare heap -> strictly capped at 1 extra heap even at 95% active usage.
        let _idx1 = pool.install_empty(2, HEAP, now);
        assert_eq!(pool.empty_heap_count(), 1);
        assert!(!pool.below_grow_ahead_water(HEAP, 75));
        assert!(matches!(
            pool.request(24 * MIB, || now),
            Some(HeapRequest::Existing(1, 0, _, true))
        ));
        assert!(!pool.below_grow_ahead_water(HEAP, 75));

        // While active usage stays >= 50%, idle spare is still needed and retained.
        assert!(!pool.spare_unneeded_when_idle(HEAP));
        assert_eq!(
            should_release_grow_ahead_spare(Kind::Card, Some(SPARE_IDLE), false, true, true, false),
            GrowAheadRelease::Keep
        );
        // Any 2nd empty spare is dropped immediately regardless of idle age.
        assert_eq!(
            should_release_grow_ahead_spare(Kind::Card, Some(Duration::ZERO), true, true, true, false),
            GrowAheadRelease::ReleaseExcess
        );

        // Free back below 50% active usage: once idle >= SPARE_IDLE, spare is released.
        pool.heaps[0].as_mut().unwrap().slots.give(0, 32 * MIB);
        pool.heaps[0].as_mut().unwrap().slots.give(32 * MIB, 32 * MIB);
        pool.heaps[0].as_mut().unwrap().slots.give(64 * MIB, 32 * MIB);
        // Remaining used is 24 MiB / 128 MiB (~18.75% < 50%) and max_free_run is 96 MiB >= 2*32 MiB.
        assert!(pool.spare_unneeded_when_idle(HEAP));
        assert_eq!(
            should_release_grow_ahead_spare(
                Kind::Card,
                Some(SPARE_IDLE - Duration::from_secs(1)),
                false,
                true,
                true,
                true
            ),
            GrowAheadRelease::Keep
        );
        assert_eq!(
            should_release_grow_ahead_spare(Kind::Card, Some(SPARE_IDLE), false, true, true, true),
            GrowAheadRelease::ReleaseIdle
        );
    }

    #[test]
    fn grow_ahead_respects_cardmem_pressure_and_simulated_8gb() {
        use crate::commit_pressure::CommitPressure;
        const MIB: u64 = 1 << 20;
        // Comfortable 12 GB card (~11,242 MiB budget, 7,375 MiB used): allowed.
        let card12_snap = crate::cardmem::Snapshot::from_video_memory(
            [11_242 * MIB, 7_375 * MIB, 16_000 * MIB, 2_000 * MIB],
            0,
            Some(false),
        );
        let healthy12 = CardPressureInput {
            snapshot: Some(card12_snap),
            dedicated_vram_mb: Some(12_010),
            commit_pressure: CommitPressure::Normal,
            low_reserve_raw: false,
            trim_pressure_raw: false,
            pressure_level: 0,
            shared_or_commit_tight: false,
            may_grow_ok: true,
        };
        assert!(card_grow_ahead_allowed(healthy12, HEAP));
        assert!(card_grow_ahead_burst_allowed(healthy12, HEAP));

        // 6 GB and 8 GB cards: NEVER pre-grow card-side heaps (0 MiB extra VRAM),
        // even with ample unused VRAM (honours `XIAOHU_SIMULATE_VRAM_MB`).
        let empty6_snap = crate::cardmem::Snapshot::from_video_memory(
            [5_200 * MIB, 1_500 * MIB, 16_000 * MIB, 1_000 * MIB],
            0,
            Some(false),
        );
        assert!(!card_grow_ahead_allowed(
            CardPressureInput {
                snapshot: Some(empty6_snap),
                dedicated_vram_mb: Some(6_144),
                ..healthy12
            },
            HEAP
        ));
        let empty8_snap = crate::cardmem::Snapshot::from_video_memory(
            [6_881 * MIB, 2_000 * MIB, 16_000 * MIB, 1_000 * MIB],
            0,
            Some(false),
        );
        assert!(!card_grow_ahead_allowed(
            CardPressureInput {
                snapshot: Some(empty8_snap),
                dedicated_vram_mb: Some(8_192),
                ..healthy12
            },
            HEAP
        ));
        // Even if dedicated_vram_mb is unknown, an 8 GB DXGI budget (< 8.5 GiB) is blocked.
        assert!(!card_grow_ahead_allowed(
            CardPressureInput {
                snapshot: Some(empty8_snap),
                dedicated_vram_mb: None,
                ..healthy12
            },
            HEAP
        ));

        // Simulated 8 GB card (`XIAOHU_SIMULATE_VRAM_MB=8192` -> ~6,881 MiB DXGI budget).
        // Under typical city-drive usage (6,200 MiB used): over/near small-card target -> NEVER pre-grow.
        let sim8_tight_snap = crate::cardmem::Snapshot::from_video_memory(
            [6_881 * MIB, 6_200 * MIB, 16_000 * MIB, 2_000 * MIB],
            0,
            Some(false),
        );
        let sim8_tight = CardPressureInput {
            snapshot: Some(sim8_tight_snap),
            dedicated_vram_mb: Some(8_192),
            commit_pressure: CommitPressure::Normal,
            low_reserve_raw: false,
            trim_pressure_raw: false,
            pressure_level: 0,
            shared_or_commit_tight: false,
            may_grow_ok: true,
        };
        assert!(!card_grow_ahead_allowed(sim8_tight, HEAP));

        // Even with ample raw numbers, any single pressure or commit flag blocks pre-grow.
        assert!(!card_grow_ahead_allowed(
            CardPressureInput { low_reserve_raw: true, ..healthy12 },
            HEAP
        ));
        assert!(!card_grow_ahead_allowed(
            CardPressureInput { trim_pressure_raw: true, ..healthy12 },
            HEAP
        ));
        assert!(!card_grow_ahead_allowed(
            CardPressureInput { pressure_level: 1, ..healthy12 },
            HEAP
        ));
        assert!(!card_grow_ahead_allowed(
            CardPressureInput { shared_or_commit_tight: true, ..healthy12 },
            HEAP
        ));
        assert!(!card_grow_ahead_allowed(
            CardPressureInput { commit_pressure: CommitPressure::Tight, ..healthy12 },
            HEAP
        ));
        assert!(!card_grow_ahead_allowed(
            CardPressureInput { may_grow_ok: false, ..healthy12 },
            HEAP
        ));

        // 12 GB card with ~800 MiB free below budget: allows 1 steady spare (512 MiB reserve)
        // when under target-reserve, but blocks 2nd burst spare (requires >= 1 GiB free).
        let mid12_snap = crate::cardmem::Snapshot::from_video_memory(
            [11_242 * MIB, 10_200 * MIB, 16_000 * MIB, 2_000 * MIB],
            0,
            Some(false),
        );
        assert!(!card_grow_ahead_burst_allowed(
            CardPressureInput { snapshot: Some(mid12_snap), ..healthy12 },
            HEAP
        ));

        // Spill pressure (discrete non-local tight + local >= 75%) blocks pre-grow.
        let spill_snap = crate::cardmem::Snapshot::from_video_memory(
            [11_242 * MIB, 9_000 * MIB, 8_000 * MIB, 7_700 * MIB],
            0,
            Some(false),
        );
        assert!(!card_grow_ahead_allowed(
            CardPressureInput { snapshot: Some(spill_snap), ..healthy12 },
            HEAP
        ));

        // PC-side gate: requires >= 4 GiB + extra free RAM and Normal commit pressure.
        assert!(pc_grow_ahead_allowed(Some(6_000 * MIB), HEAP, false, CommitPressure::Normal));
        assert!(!pc_grow_ahead_allowed(Some(4_150 * MIB), 2 * HEAP, false, CommitPressure::Normal));
        assert!(!pc_grow_ahead_allowed(Some(3_900 * MIB), HEAP, false, CommitPressure::Normal));
        assert!(!pc_grow_ahead_allowed(Some(6_000 * MIB), HEAP, true, CommitPressure::Normal));
        assert!(!pc_grow_ahead_allowed(Some(6_000 * MIB), HEAP, false, CommitPressure::Tight));
        assert!(!pc_grow_ahead_allowed(Some(6_000 * MIB), HEAP, false, CommitPressure::Critical));

        // Under pressure a card spare goes once idle for the hold, not one used a moment ago.
        let hold = crate::upload_keep::HOLD;
        for idle in [None, Some(Duration::ZERO), Some(hold - Duration::from_millis(1))] {
            assert_eq!(
                should_release_grow_ahead_spare(Kind::Card, idle, false, false, true, false),
                GrowAheadRelease::Keep
            );
        }
        assert_eq!(
            should_release_grow_ahead_spare(Kind::Card, Some(hold), false, false, true, false),
            GrowAheadRelease::ReleasePressure
        );
        // PC-side spare is unaffected by card pressure, but released likewise on PC pressure.
        assert_eq!(
            should_release_grow_ahead_spare(Kind::Upload, Some(hold), false, false, true, false),
            GrowAheadRelease::Keep
        );
        assert_eq!(
            should_release_grow_ahead_spare(Kind::Upload, Some(Duration::ZERO), false, true, false, false),
            GrowAheadRelease::Keep
        );
        assert_eq!(
            should_release_grow_ahead_spare(Kind::Upload, Some(hold), false, true, false, false),
            GrowAheadRelease::ReleasePressure
        );
    }

    #[test]
    fn grow_ahead_leaves_the_card_spare_of_a_small_card_to_the_usual_rules() {
        // `card_ok` false: a card under 10 GB, where nothing is made ahead on the card.
        assert!(!grow_ahead_manages_for(Kind::Card, true, false));
        assert!(grow_ahead_manages_for(Kind::Card, true, true));
        for kind in [Kind::Upload, Kind::ReadBack] {
            assert!(grow_ahead_manages_for(kind, true, false));
            assert!(!grow_ahead_manages_for(kind, false, true));
        }
        for kind in [Kind::Shared, Kind::GpuUpload, Kind::Brief] {
            assert!(!grow_ahead_manages_for(kind, true, true));
        }
        // The usual rules (8 GB: `XIAOHU_ALLOC_OFF_FRAME` off) keep that spare until it is long idle.
        let usual = |idle| {
            should_release_empty_spare_with_watermarks(
                Kind::Card as usize, Some(idle), false, false, false, false, false, true, true, false,
            )
        };
        assert!(!usual(Duration::from_secs(1)));
        assert!(usual(SPARE_IDLE));
    }

    #[test]
    fn grow_ahead_burst_raises_cap_to_two_and_decays_when_quiet() {
        const MIB: u64 = 1 << 20;
        let t0 = Instant::now();
        let mut pool: Pool<u8> = Pool::new();

        // Install one active heap at 75% usage (96 MiB / 128 MiB).
        pool.install_empty(1, HEAP, t0);
        for _ in 0..3 {
            assert!(pool.request(32 * MIB, || t0).is_some());
        }
        assert_eq!(pool.grow_ahead_target_spares(Kind::Upload, t0), 1);
        assert_eq!(pool.grow_ahead_target_spares(Kind::Card, t0), 1);
        assert_eq!(pool.grow_ahead_target_spares(Kind::ReadBack, t0), 1);

        // First activity alone does not enter burst mode.
        pool.note_grow_ahead_activity(t0);
        assert!(!pool.in_grow_ahead_burst(t0));
        assert_eq!(pool.grow_ahead_target_spares(Kind::Upload, t0), 1);

        // Second activity within 3 s activates burst mode (target_spares = 2 for Card/Upload, still 1 for ReadBack).
        let t1 = t0 + Duration::from_secs(1);
        pool.note_grow_ahead_activity(t1);
        assert!(pool.in_grow_ahead_burst(t1));
        assert_eq!(pool.grow_ahead_target_spares(Kind::Upload, t1), 2);
        assert_eq!(pool.grow_ahead_target_spares(Kind::Card, t1), 2);
        assert_eq!(pool.grow_ahead_target_spares(Kind::ReadBack, t1), 1);

        // With 1 empty spare already installed, burst mode still triggers a 2nd spare while active pool is >= 75%.
        pool.install_empty(2, HEAP, t1);
        assert_eq!(pool.empty_heap_count(), 1);
        assert!(!pool.below_grow_ahead_water_for(HEAP, 75, 1));
        assert!(pool.below_grow_ahead_water_for(HEAP, 75, 2));

        // With 2 empty spares installed, capped at 2.
        pool.install_empty(3, HEAP, t1);
        assert_eq!(pool.empty_heap_count(), 2);
        assert!(!pool.below_grow_ahead_water_for(HEAP, 75, 2));

        // While burst holds and burst headroom is ok, the 2nd spare is retained; if burst headroom drops, 2nd spare releases.
        assert_eq!(
            should_release_grow_ahead_spare_capped(Kind::Upload, Some(Duration::ZERO), 1, 2, true, true, true, false),
            GrowAheadRelease::Keep
        );
        assert_eq!(
            should_release_grow_ahead_spare_capped(
                Kind::Upload, Some(crate::upload_keep::HOLD), 1, 2, true, true, false, false,
            ),
            GrowAheadRelease::ReleasePressure
        );

        // After 5 s of quiet, burst expires -> target_spares returns to 1 and 2nd spare is released as ReleaseBurst.
        let t_quiet = t1 + HEAP_GROW_AHEAD_BURST_HOLD;
        assert!(!pool.in_grow_ahead_burst(t_quiet));
        assert_eq!(pool.grow_ahead_target_spares(Kind::Upload, t_quiet), 1);
        assert_eq!(
            should_release_grow_ahead_spare_capped(Kind::Upload, Some(Duration::ZERO), 1, 1, true, true, true, false),
            GrowAheadRelease::ReleaseBurst
        );

        // Coalesce wait is tighter for Card (15 ms) than Upload/ReadBack (50 ms).
        assert_eq!(grow_ahead_coalesce_wait(Kind::Card), HEAP_GROW_AHEAD_COALESCE_WAIT_CARD);
        assert_eq!(grow_ahead_coalesce_wait(Kind::Upload), HEAP_GROW_AHEAD_COALESCE_WAIT_PC);
        assert_eq!(grow_ahead_coalesce_wait(Kind::ReadBack), HEAP_GROW_AHEAD_COALESCE_WAIT_PC);
    }

    #[test]
    fn grow_ahead_status_line_formats_counts_and_ms() {
        let line = format_grow_ahead_status_line(
            75,
            GrowAheadStats {
                bg_pregrown: 4,
                bg_pregrown_us: 32_500,
                spare_hits: 3,
                fg_fallback: 1,
                fg_fallback_us: 12_400,
                coalesced: 2,
                coalesced_us: 1_500,
                pressure_skips: 5,
                released_idle: 1,
                released_pressure: 2,
                burst_spares: 2,
                released_burst: 1,
                peak_spares: 2,
            },
        );
        assert!(line.contains("XIAOHU_HEAP_GROW_AHEAD, watermark=75%"));
        assert!(line.contains("bg_pregrown=4 (32.5 ms, burst_spares=2, peak_spares=2)"));
        assert!(line.contains("spare_hits=3"));
        assert!(line.contains("fg_fallback=1 (12.4 ms)"));
        assert!(line.contains("coalesced=2 (1.5 ms)"));
        assert!(line.contains("pressure_skips=5"));
        assert!(line.contains("released_idle=1"));
        assert!(line.contains("released_burst=1"));
        assert!(line.contains("released_pressure=2"));
    }

    #[test]
    fn refused_piece_attachment_drops_buffer_before_owner_and_returns_none() {
        let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        struct DropTag {
            tag: &'static str,
            log: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>,
        }
        impl Drop for DropTag {
            fn drop(&mut self) {
                self.log.borrow_mut().push(self.tag);
            }
        }
        let buf = DropTag { tag: "buffer", log: log.clone() };
        let owner = DropTag { tag: "owner", log: log.clone() };
        let mut saw_err = false;
        let out = attach_piece_or_rollback(
            buf,
            owner,
            |_, _| Err("E_FAIL"),
            |e| {
                assert_eq!(e, "E_FAIL");
                saw_err = true;
            },
        );
        assert!(out.is_none());
        assert!(saw_err);
        assert_eq!(*log.borrow(), vec!["buffer", "owner"]);
    }

    // `unsafe impl Send for Pool<ID3D12Heap>` suppresses auto-Send for other `T`;
    // `Pool<u32>` holds only `Send` fields (`u32`, `HeapSlots`, `Instant`, etc.).
    unsafe impl Send for Pool<u32> {}

    /// What [`take_from_pool_maker`] gave, without the time waited.
    fn take_part<T: Clone, Guard: std::ops::DerefMut<Target = Pool<T>>>(
        len: u64,
        to_dirty: bool,
        lock_pool: impl FnMut() -> Guard,
        gate: &MakerGate,
        on_pool_check: impl FnMut(&mut Pool<T>, bool, bool),
        make_and_install: impl FnOnce(u64) -> Option<(T, usize, u64, bool)>,
    ) -> Option<MakerTaken<T>> {
        take_from_pool_maker(len, to_dirty, lock_pool, gate, Some(HEAP - len), on_pool_check, make_and_install).0
    }

    fn assert_gate_unlocked(gate: &std::sync::Arc<MakerGate>, context: &str) {
        let gate = std::sync::Arc::clone(gate);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(gate.state.lock().unwrap_or_else(|e| e.into_inner()));
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "maker gate state was held during {context}"
        );
    }

    fn install_test_heap(pool: &Mutex<Pool<u32>>, id: u32, len: u64, attempt: u64) -> (u32, usize, u64, bool) {
        let mut slots = HeapSlots::new(HEAP);
        let fresh = slots.cut(0, HEAP, len);
        let made = Heap {
            heap: id,
            slots,
            empty_since: None,
            pregrown: false,
        };
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        let number = match p.heaps.iter().position(Option::is_none) {
            Some(i) => {
                p.heaps[i] = Some(made);
                i
            }
            None => {
                p.heaps.push(Some(made));
                p.heaps.len() - 1
            }
        };
        let _ = p.creation.succeeded(attempt);
        (id, number, 0, fresh)
    }

    #[test]
    fn maker_gate_coalesces_concurrent_misses_with_gate_unlocked() {
        use std::sync::{Arc, mpsc};

        let pool = Arc::new(Mutex::new(Pool::<u32>::new()));
        let gate = Arc::new(MakerGate::new());
        let attempts = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let p1 = Arc::clone(&pool);
        let g1 = Arc::clone(&gate);
        let a1 = Arc::clone(&attempts);
        let t1 = std::thread::spawn(move || {
            take_part(
                STEP,
                false,
                || p1.lock().unwrap_or_else(|e| e.into_inner()),
                &g1,
                |_, _, _| {},
                |attempt| {
                    let id = a1.fetch_add(1, Ordering::Relaxed) as u32 + 1;
                    assert_gate_unlocked(&g1, "heap creation");
                    let _ = started_tx.send(());
                    release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    Some(install_test_heap(&p1, id, STEP, attempt))
                },
            )
        });

        started_rx.recv_timeout(Duration::from_secs(5)).expect("maker started");

        let p2 = Arc::clone(&pool);
        let g2 = Arc::clone(&gate);
        let a2 = Arc::clone(&attempts);
        let t2 = std::thread::spawn(move || {
            take_part(
                STEP,
                false,
                || p2.lock().unwrap_or_else(|e| e.into_inner()),
                &g2,
                |_, _, _| {},
                |attempt| {
                    let id = a2.fetch_add(1, Ordering::Relaxed) as u32 + 1;
                    Some(install_test_heap(&p2, id, STEP, attempt))
                },
            )
        });

        assert!(gate.wait_until_waiting(1, Duration::from_secs(5)));
        release_tx.send(()).unwrap();

        let r1 = t1.join().unwrap().expect("maker succeeds");
        let r2 = t2.join().unwrap().expect("waiter succeeds");
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
        let (h1, o1) = match r1 {
            MakerTaken::Created(h, _, o, _) | MakerTaken::Existing(h, _, o, _) => (h, o),
        };
        let (h2, o2) = match r2 {
            MakerTaken::Created(h, _, o, _) | MakerTaken::Existing(h, _, o, _) => (h, o),
        };
        assert_eq!(h1, h2);
        assert_ne!(o1, o2);
    }

    const LONG: Duration = Duration::from_secs(10);

    /// The first frames of a world as the logs have them: twelve recording
    /// threads want an upload arena each before the first heap is there.
    #[test]
    fn a_burst_makes_the_heaps_it_needs_and_not_one_a_thread() {
        const THREADS: usize = 12;
        let pool = Mutex::new(Pool::<u32>::new());
        let gate = MakerGate::new();
        let made = AtomicUsize::new(0);
        let all_there = AtomicBool::new(false);
        let parts: Vec<(u32, u64)> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        let taken = take_part(
                            MOST,
                            false,
                            || pool.lock().unwrap_or_else(|e| e.into_inner()),
                            &gate,
                            |_, _, _| {},
                            |attempt| {
                                // No heap comes before every thread makes one or waits.
                                let since = Instant::now();
                                while !all_there.load(Ordering::Relaxed) {
                                    let state = gate.state.lock().unwrap_or_else(|e| e.into_inner());
                                    if state.waiters + state.running.len() == THREADS {
                                        all_there.store(true, Ordering::Relaxed);
                                    }
                                    drop(state);
                                    assert!(since.elapsed() < LONG, "the threads did not all come");
                                    std::thread::yield_now();
                                }
                                let id = made.fetch_add(1, Ordering::Relaxed) as u32;
                                Some(install_test_heap(&pool, id, MOST, attempt))
                            },
                        );
                        match taken.expect("a part for every thread") {
                            MakerTaken::Existing(heap, _, at, _) | MakerTaken::Created(heap, _, at, _) => (heap, at),
                        }
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let distinct: std::collections::BTreeSet<_> = parts.iter().collect();
        assert_eq!(distinct.len(), THREADS, "no part twice: {parts:?}");
        assert_eq!(made.load(Ordering::Relaxed), 3, "a heap holds four");
        assert!(gate.state.lock().unwrap().running.is_empty());
    }

    /// Two makings run and the part a thread waited for is gone: it makes its
    /// own at once and waits for neither the second nor a turn.
    #[test]
    fn a_thread_waits_for_one_making_only() {
        use std::sync::mpsc;
        let pool = Mutex::new(Pool::<u32>::new());
        let gate = MakerGate::new();
        let (began_tx, began_rx) = mpsc::channel();
        let (end_first_tx, end_first_rx) = mpsc::channel::<()>();
        let (end_other_tx, end_other_rx) = mpsc::channel::<()>();
        let (told_tx, told_rx) = mpsc::channel();
        std::thread::scope(|s| {
            let (pool, gate) = (&pool, &gate);
            let began = began_tx.clone();
            s.spawn(move || {
                take_part(HEAP / 2, false, || pool.lock().unwrap(), gate, |_, _, _| {}, |attempt| {
                    began.send(1).unwrap();
                    let _ = end_first_rx.recv_timeout(LONG);
                    // (Another thread was faster: nothing of it is left.)
                    Some(install_test_heap(pool, 1, HEAP, attempt))
                });
            });
            assert_eq!(began_rx.recv_timeout(LONG), Ok(1));
            s.spawn(move || {
                let taken = take_part(HEAP / 2, false, || pool.lock().unwrap(), gate, |_, _, _| {}, |attempt| {
                    Some(install_test_heap(pool, 2, HEAP / 2, attempt))
                });
                told_tx.send(matches!(taken, Some(MakerTaken::Created(2, ..)))).unwrap();
            });
            assert!(gate.wait_until_waiting(1, LONG));
            // All the first one leaves is spoken for: a third makes beside it.
            s.spawn(move || {
                take_part(HEAP / 2, false, || pool.lock().unwrap(), gate, |_, _, _| {}, |attempt| {
                    began_tx.send(3).unwrap();
                    let _ = end_other_rx.recv_timeout(LONG);
                    Some(install_test_heap(pool, 3, HEAP / 2, attempt))
                });
            });
            let beside = began_rx.recv_timeout(LONG);
            end_first_tx.send(()).unwrap();
            let own = told_rx.recv_timeout(LONG / 2);
            let _ = end_other_tx.send(());
            assert_eq!(beside, Ok(3), "did not wait where there was no room for it");
            assert_eq!(own, Ok(true), "made its own while the other making ran");
        });
    }

    #[test]
    fn nobody_waits_for_a_thread_of_low_priority_nor_behind_a_shortage() {
        use std::sync::mpsc;
        for (creation, room) in [
            (HeapCreation::Ready(0), None),
            (HeapCreation::Cooling(3, Instant::now()), Some(HEAP - STEP)),
        ] {
            let short = room.is_some();
            let pool = Mutex::new(Pool::<u32>::new());
            pool.lock().unwrap().creation = creation;
            let gate = MakerGate::new();
            let (began_tx, began_rx) = mpsc::channel();
            let (end_tx, end_rx) = mpsc::channel::<()>();
            let (told_tx, told_rx) = mpsc::channel();
            std::thread::scope(|s| {
                let (pool, gate) = (&pool, &gate);
                let first = s.spawn(move || {
                    take_from_pool_maker(STEP, false, || pool.lock().unwrap(), gate, room, |_, _, _| {}, |attempt| {
                        began_tx.send(()).unwrap();
                        let _ = end_rx.recv_timeout(LONG);
                        Some(install_test_heap(pool, 1, STEP, attempt))
                    })
                    .0
                    .is_some()
                });
                began_rx.recv_timeout(LONG).unwrap();
                s.spawn(move || {
                    let taken = take_part(STEP, false, || pool.lock().unwrap(), gate, |_, _, _| {}, |attempt| {
                        Some(install_test_heap(pool, 2, STEP, attempt))
                    });
                    told_tx
                        .send(taken.map(|t| match t {
                            MakerTaken::Created(heap, ..) | MakerTaken::Existing(heap, ..) => heap,
                        }))
                        .unwrap();
                });
                let told = told_rx.recv_timeout(LONG / 2);
                let _ = end_tx.send(());
                assert!(first.join().unwrap());
                // One retries behind a shortage; the other's buffer is one alone.
                assert_eq!(told, Ok(if short { None } else { Some(2) }));
            });
        }
    }

    #[test]
    fn a_thread_below_normal_priority_is_not_waited_for() {
        std::thread::spawn(|| {
            assert!(may_be_waited_for());
            crate::work_queue::set_below_normal_priority();
            assert!(!may_be_waited_for());
            // One that makes an upload heap (`take_inner`).
            let raised = crate::ceiling::raise_to_be_waited_for();
            assert!(may_be_waited_for());
            drop(raised);
            assert!(!may_be_waited_for());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_retry_that_unwinds_can_be_opened_again() {
        let unwinds = |f: &mut dyn FnMut()| std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err();
        let pool = Mutex::new(Pool::<u32>::new());
        let lock = || pool.lock().unwrap_or_else(|e| e.into_inner());
        // With XIAOHU_HEAP_MAKE_COALESCE, through the gate.
        let gate = MakerGate::new();
        lock().creation = HeapCreation::Cooling(3, Instant::now());
        assert!(unwinds(&mut || {
            take_part(STEP, false, lock, &gate, |_, _, _| {}, |_| panic!("making a heap"));
        }));
        assert!(gate.state.lock().unwrap().running.is_empty());
        let next = take_part(STEP, false, lock, &gate, |_, _, _| {}, |attempt| {
            Some(install_test_heap(&pool, 5, STEP, attempt))
        });
        assert!(matches!(next, Some(MakerTaken::Created(5, ..))));
        // Without it, as `take_inner` goes.
        let mut pool = Pool::<u32>::new();
        pool.creation = HeapCreation::Cooling(3, Instant::now());
        let Some(HeapRequest::Grow(attempt)) = pool.request(STEP, Instant::now) else { panic!("a retry is due") };
        let pool = Mutex::new(pool);
        let lock = || pool.lock().unwrap_or_else(|e| e.into_inner());
        assert!(unwinds(&mut || {
            handed_back_on_unwind(|| -> u32 { panic!("making a heap") }, || lock().creation.handed_back(attempt, Instant::now));
        }));
        assert!(matches!(lock().request(STEP, Instant::now), Some(HeapRequest::Grow(_))));
        // One that comes back hands nothing back.
        assert_eq!(handed_back_on_unwind(|| 7, || panic!("handed back")), 7);
    }

    #[test]
    fn the_wait_of_one_that_then_makes_is_told_without_its_making() {
        use std::sync::mpsc;
        const HELD: Duration = Duration::from_millis(30);
        const MAKING: Duration = Duration::from_millis(60);
        let pool = Mutex::new(Pool::<u32>::new());
        let gate = MakerGate::new();
        let (began_tx, began_rx) = mpsc::channel();
        let (end_tx, end_rx) = mpsc::channel::<()>();
        std::thread::scope(|s| {
            let (pool, gate) = (&pool, &gate);
            s.spawn(move || {
                take_part(HEAP / 2, false, || pool.lock().unwrap(), gate, |_, _, _| {}, |attempt| {
                    began_tx.send(()).unwrap();
                    let _ = end_rx.recv_timeout(LONG);
                    Some(install_test_heap(pool, 1, HEAP, attempt))
                });
            });
            began_rx.recv_timeout(LONG).unwrap();
            let second = s.spawn(move || {
                let asked = Instant::now();
                let room = Some(HEAP / 2);
                let lock = || pool.lock().unwrap();
                let (taken, waited) = take_from_pool_maker(HEAP / 2, false, lock, gate, room, |_, _, _| {}, |attempt| {
                    std::thread::sleep(MAKING);
                    Some(install_test_heap(pool, 2, HEAP / 2, attempt))
                });
                (matches!(taken, Some(MakerTaken::Created(2, ..))), waited, asked.elapsed())
            });
            assert!(gate.wait_until_waiting(1, LONG));
            std::thread::sleep(HELD);
            end_tx.send(()).unwrap();
            let (made, waited, whole) = second.join().unwrap();
            assert!(made, "a heap of its own");
            assert!(waited >= HELD, "{waited:?}");
            assert!(waited + MAKING <= whole, "{waited:?} of {whole:?}");
        });
    }

    #[test]
    fn threads_make_their_own_heaps_unless_asked_otherwise() {
        let asked = ["XIAOHU_HEAP_MAKE_COALESCE", "VICTORY_HEAP_MAKE_COALESCE"].iter().any(|n| std::env::var_os(n).is_some());
        assert!(asked || !heap_make_coalesce());
    }

    #[test]
    fn the_wait_for_a_maker_is_told_behind_the_heaps_made() {
        assert_eq!(format_waited_for_maker([0, 0]), "");
        assert_eq!(
            format_waited_for_maker([9, 81_200]),
            "; 9 threads waited for one being made, the longest 81.2 ms"
        );
    }

    #[test]
    fn maker_gate_wakes_waiter_promptly_when_maker_panics() {
        use std::sync::{Arc, mpsc};

        let pool = Arc::new(Mutex::new(Pool::<u32>::new()));
        let gate = Arc::new(MakerGate::new());
        let (started_tx, started_rx) = mpsc::channel();
        let (panic_tx, panic_rx) = mpsc::channel::<()>();

        let p1 = Arc::clone(&pool);
        let g1 = Arc::clone(&gate);
        let first = std::thread::spawn(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                take_part(
                    STEP,
                    false,
                    || p1.lock().unwrap_or_else(|e| e.into_inner()),
                    &g1,
                    |_, _, _| {},
                    |_attempt| -> Option<(u32, usize, u64, bool)> {
                        started_tx.send(()).unwrap();
                        let _ = panic_rx.recv_timeout(Duration::from_secs(5));
                        panic!("the maker panics");
                    },
                )
                .is_some()
            }))
        });
        started_rx.recv_timeout(Duration::from_secs(2)).expect("maker started");

        let p2 = Arc::clone(&pool);
        let g2 = Arc::clone(&gate);
        let (res_tx, res_rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let out = take_part(
                STEP,
                false,
                || p2.lock().unwrap_or_else(|e| e.into_inner()),
                &g2,
                |_, _, _| {},
                |attempt| Some(install_test_heap(&p2, 7, STEP, attempt)),
            )
            .map(|t| match t {
                MakerTaken::Created(h, ..) | MakerTaken::Existing(h, ..) => h,
            });
            res_tx.send(out).unwrap();
        });
        assert!(gate.wait_until_waiting(1, Duration::from_secs(2)));

        panic_tx.send(()).unwrap();
        assert!(first.join().unwrap().is_err(), "maker panicked");
        assert_eq!(res_rx.recv_timeout(Duration::from_secs(2)).unwrap(), Some(7));
        waiter.join().unwrap();
        let state = gate.state.lock().unwrap_or_else(|e| e.into_inner());
        assert!(state.running.is_empty());
    }
}
