//! Buffers whose card memory follows their use: ray tracing's structure memory and positions'
//! pool (`crate::rt`) and the buffers of streamed geometry's pieces (`crate::pieces`), named by
//! addresses that must not change but used in a part of their size.
//!
//! A [`Sparse`] is a D3D12 reserved buffer (`CreateReservedResource`): its address range is its
//! whole size, and card memory is mapped into it chunk by chunk, a chunk a whole number of
//! 64 KiB tiles (`ID3D12CommandQueue::UpdateTileMappings`, whose ranges count "in tiles (not
//! bytes)"; a reserved resource may "have tiles from multiple heaps"). The memory of a chunk is
//! a piece of a heap of `crate::heaps` (kind `Card`, [`crate::heaps::Tiles`]), counted in the
//! memory account (`crate::hostmem`, the pool of the buffer's [`Class`]) while the chunk holds
//! it and back in the heaps when it does not. A buffer's layout is row-major, reserved or not, so its bytes
//! are where a whole buffer's are.
//!
//! Reserved resources need tiled resources tier 1 (`D3D12_FEATURE_D3D12_OPTIONS`); below it
//! they "cannot be used, not even for buffers". There, or where the creation fails,
//! [`Sparse::new`] makes nothing and the caller makes the buffer whole.
//!
//! "Mappings start off all NULL when a resource is initially created", and on tier 1 "GPU
//! reads or writes to NULL mappings are undefined": nothing may touch a chunk that is not
//! mapped. So what uses bytes of a buffer holds a [`Span`] of them ([`Sparse::span`]): each
//! chunk it touches counts one more user, and a chunk with no memory takes its piece then, at
//! the call, so that a want of heap memory is known where the work can still be refused. The
//! span's drop counts the users down. A chunk is unmapped (no memory), taken (its piece, the
//! mapping not yet on a queue) or mapped. A taken chunk whose users go to none gives its piece
//! back at once: nothing on a queue maps it. A mapped chunk with no user for [`idle_us`] is
//! unmapped: a structure freed and another built in its place a frame later costs no queue
//! operation.
//!
//! Acceleration structures (the ray-tracing specification, "Acceleration structure memory
//! restrictions"): "if a tile is ever mapped into an ASB and a non-ASB simultaneously ... this
//! is an error", so a piece is in one buffer at a time: it goes back to the heaps only after
//! its mapping to NULL has run ([`send`]), and a buffer that ends maps its chunks to NULL
//! before its pieces go. "Mapping a tile into or out of an acceleration structure invalidates
//! that tile's contents": a chunk is mapped before the first build into it, and unmapped only
//! with no user, so with no structure that lies in it.
//!
//! The queue operations ([`send`], from `Host::submit` beside the layer's other sends, ahead of
//! the submission's lists and under the submission lock): every taken chunk is mapped, on the
//! graphics queue, the send marked so that every compute submission from here on goes behind
//! it; every chunk to be unmapped is mapped to NULL there, behind every compute flight in the
//! air, and its piece goes back once the submission has finished (`crate::host::retire`). All
//! of a buffer's mappings go to the one queue, so they run in the order they were decided. A
//! span taken while a list is recorded has its chunks mapped at the start of the next
//! submission, whichever it is, ahead of that submission's lists; the list is submitted then or
//! later, behind the mapping in the graphics queue's order or by the compute queue's wait for
//! the sends.
//!
//! The pieces' buffers ([`Class::Geometry`]) are written from the copy queue (a piece's bytes
//! going up, `Host::pieces_send`), and their tile mappings/unmappings are also routed onto
//! `copy_queue` (`Host::geometry_tiles_send`) so `UpdateTileMappings` and `CopyBufferRegion`
//! execute on the same queue timeline without cross-queue write hazards (`ID 1047`). Geometry
//! unmaps wait behind any in-flight `GRAPHICS` / `COMPUTE` work before clearing mappings, and
//! `COPIES_UNSIGNALLED` ensures subsequent `GRAPHICS` / `COMPUTE` submits wait behind the copy
//! queue via `signal_copies` / `behind_copies`. A copy queued for a piece released since
//! may run with its chunk unmapped, and is dropped there: such a buffer is reserved only from
//! tier 2, where "writes to NULL mappings are discarded" and reads of them give zeros (a read
//! rounded up past a piece's end may reach a chunk with no memory).
//!
//! Lock order: [`SPARSE`] is taken under any of `crate::rt`'s locks (a span dropped with a
//! structure's record, a range of the positions' pool, what a top level holds or what a heap
//! slot shows, under the lock of what held it) and under `crate::pieces`' state (a piece's
//! span taken and dropped), never before one; under it only the heaps'
//! lock is taken (a chunk's piece taken or given back), and under that the list of what was
//! made (`crate::made`, a new heap). The submission lock is held around
//! [`send`] and never taken under [`SPARSE`]; nothing is retired under it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// D3D12's tile.
const TILE: u64 = D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES as u64;

/// Resolves the idle timeout (in microseconds) before unmapping unused sparse
/// tiles, honoring `VICTORY_SPARSE_IDLE_MS` / `XIAOHU_SPARSE_IDLE_MS` when set
/// and otherwise scaling with dedicated VRAM (and live DXGI VRAM pressure on
/// `<= 10 GiB` cards) so GPUs avoid unnecessary `UpdateTileMappings` churn.
fn resolve_idle_us(
    env_raw: Option<&str>,
    vram_mb: Option<u64>,
    usage_and_budget: Option<(u64, u64)>,
) -> u64 {
    if let Some(ms) = env_raw.and_then(|s| s.trim().parse::<u64>().ok()) {
        return ms.min(3_600_000) * 1_000;
    }
    let gib = vram_mb.map_or(0, |mb| (mb + 512) / 1024);
    match gib {
        0..=10 => match usage_and_budget {
            Some((used, budget)) if budget > 0 => {
                if u128::from(used) * 10 < u128::from(budget) * 9 {
                    6_000_000
                } else {
                    2_000_000
                }
            }
            _ => 5_000_000,
        },
        11..=14 => 15_000_000,
        15..=20 => 60_000_000,
        _ => 300_000_000,
    }
}

/// Maximum idle chunks unmapped in a single [`send`] submission, scaled by
/// GPU VRAM so long idle windows never expire in one large `UpdateTileMappings`
/// + `SEND_TILES` compute-barrier spike.
fn resolve_max_unmaps_per_submit(vram_mb: Option<u64>) -> usize {
    let gib = vram_mb.map_or(0, |mb| (mb + 512) / 1024);
    match gib {
        0..=10 => 4,
        11..=14 => 6,
        _ => 8,
    }
}

fn resolve_idle_us_for_profile(
    env_raw: Option<&str>,
    vram_mb: Option<u64>,
    usage_and_budget: Option<(u64, u64)>,
    card12: bool,
) -> u64 {
    if let Some(ms) = env_raw.and_then(|s| s.trim().parse::<u64>().ok()) {
        return ms.min(3_600_000) * 1_000;
    }
    if card12 {
        return match usage_and_budget {
            Some((used, budget)) if budget > 0 => {
                if u128::from(used) * 10 < u128::from(budget) * 9 {
                    6_000_000
                } else {
                    2_000_000
                }
            }
            _ => 5_000_000,
        };
    }
    resolve_idle_us(None, vram_mb, usage_and_budget)
}

struct IdleConfig {
    env_override_us: Option<u64>,
    vram_mb: Option<u64>,
    max_unmaps: usize,
    card12: bool,
}

fn idle_config(host: &crate::host::Host) -> &'static IdleConfig {
    static CONFIG: OnceLock<IdleConfig> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let env = std::env::var("XIAOHU_SPARSE_IDLE_MS")
            .or_else(|_| std::env::var("VICTORY_SPARSE_IDLE_MS"))
            .ok();
        let env_override_us = env
            .as_deref()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|ms| ms.min(3_600_000) * 1_000);
        let dedicated = host.dedicated_vram_mb();
        let figures = crate::cardmem::figures();
        let card12 = crate::cardmem::card12_profile();
        let vram_mb = match (dedicated, figures) {
            (Some(d), Some(f)) if f.budget < f.system => Some(d.min(f.budget >> 20)),
            (Some(d), _) => Some(d),
            (None, Some(f)) if f.budget > 0 => Some(f.budget >> 20),
            _ => None,
        };
        let max_unmaps = resolve_max_unmaps_per_submit(vram_mb);
        let initial_us = resolve_idle_us_for_profile(
            env.as_deref(),
            vram_mb,
            figures.map(|f| (f.used, f.budget)),
            card12,
        );
        tracing::info!(
            idle_s = format_args!("{:.1}", initial_us as f64 / 1_000_000.0),
            max_unmaps,
            vram_mb = vram_mb.unwrap_or(0),
            card12,
            override_env = env_override_us.is_some(),
            "sparse buffers: idle tile-unmap timeout and per-submit unmap cap configured (VICTORY_SPARSE_IDLE_MS / XIAOHU_SPARSE_IDLE_MS)"
        );
        IdleConfig {
            env_override_us,
            vram_mb,
            max_unmaps,
            card12,
        }
    })
}

/// Sparse idle timeout under `XIAOHU_VRAM_WATERMARKS` `trim_pressure` (250 ms).
const WATERMARK_TRIM_IDLE_US: u64 = 250_000;
/// Sparse idle timeout under `XIAOHU_VRAM_WATERMARKS` `low_reserve` (1 s).
const WATERMARK_LOW_IDLE_US: u64 = 1_000_000;

/// Pure decision applying lock-free VRAM watermarks to the sparse idle timeout:
/// explicit `XIAOHU_SPARSE_IDLE_MS` always wins; otherwise `trim_pressure`
/// tightens to `250 ms` and `low_reserve` tightens to `1 s`.
#[inline]
fn resolve_watermark_idle_us(
    env_override_us: Option<u64>,
    base_us: u64,
    trim_pressure: bool,
    low_reserve: bool,
) -> u64 {
    if let Some(us) = env_override_us {
        return us;
    }
    if trim_pressure {
        base_us.min(WATERMARK_TRIM_IDLE_US)
    } else if low_reserve {
        base_us.min(WATERMARK_LOW_IDLE_US)
    } else {
        base_us
    }
}

/// How long a mapped chunk stands with no user before it is unmapped, in
/// microseconds. Overridable via `VICTORY_SPARSE_IDLE_MS` /
/// `XIAOHU_SPARSE_IDLE_MS`; adapts to live DXGI VRAM headroom on `<= 10 GiB`
/// GPUs and under the 12 GB Series X profile, and tightens lock-free under
/// `XIAOHU_VRAM_WATERMARKS`.
fn idle_us(host: &crate::host::Host) -> u64 {
    let cfg = idle_config(host);
    if let Some(us) = cfg.env_override_us {
        return us;
    }
    let trim_pressure = crate::cardmem::trim_pressure();
    let low_reserve = crate::cardmem::low_reserve();
    if trim_pressure || low_reserve {
        // Lock-free fast path under XIAOHU_VRAM_WATERMARKS: skip cardmem::figures() lock.
        return resolve_watermark_idle_us(None, u64::MAX, trim_pressure, low_reserve);
    }
    let gib = cfg.vram_mb.map_or(0, |mb| (mb + 512) / 1024);
    let usage_and_budget = if gib <= 10 || cfg.card12 {
        crate::cardmem::figures().map(|f| (f.used, f.budget))
    } else {
        None
    };
    resolve_idle_us_for_profile(None, cfg.vram_mb, usage_and_budget, cfg.card12)
}

/// Maximum number of idle chunks unmapped per [`send`] submission.
fn max_unmaps_per_submit(host: &crate::host::Host) -> usize {
    idle_config(host).max_unmaps
}

/// What a buffer is for, for the counts.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// The positions' pool.
    Positions = 0,
    /// The title's structure memory.
    Structures = 1,
    /// The buffers of streamed geometry's pieces.
    Geometry = 2,
}

/// How many [`Class`]es there are.
const CLASSES: usize = 3;

impl Class {
    /// The pool of the memory account its chunks' memory is counted in.
    fn pool(self) -> crate::hostmem::Pool {
        match self {
            Class::Positions | Class::Structures => crate::hostmem::Pool::RayTracing,
            Class::Geometry => crate::hostmem::Pool::Geometry,
        }
    }

    /// The least tiled resources tier a buffer of it is reserved at: where nothing touches a
    /// chunk that is not mapped, the first; where a read or a late write may (module comment,
    /// the pieces' buffers), the second.
    fn tier(self) -> i32 {
        match self {
            Class::Positions | Class::Structures => D3D12_TILED_RESOURCES_TIER_1.0,
            Class::Geometry => D3D12_TILED_RESOURCES_TIER_2.0,
        }
    }
}

/// A reserved buffer, mapped where it is used. Its memory is let go when the last holder drops
/// it: the owner and every [`Span`] of it.
pub(crate) struct Sparse {
    id: u64,
    resource: ID3D12Resource,
    width: u64,
    /// A chunk's bytes: whole tiles.
    chunk: u64,
    class: Class,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Sparse {}
// SAFETY: as above.
unsafe impl Sync for Sparse {}

/// Chunks `first` to `last` of a [`Sparse`] in use: mapped from the next submission on, and not
/// unmapped while the span is held.
pub(crate) struct Span {
    sparse: Arc<Sparse>,
    first: u32,
    last: u32,
}

/// A chunk with memory: its users, its piece, whether its mapping was sent, and since when it
/// has had no user (the time its last user went, in [`crate::host::now_us`]'s microseconds).
struct Chunk {
    users: u32,
    tiles: crate::heaps::Tiles,
    mapped: bool,
    idle_at: Option<u64>,
}

/// A buffer alive, by its id: its chunks with memory, by index. `dead`: its owner and spans are
/// gone; its mapped chunks are mapped to NULL at the next [`send`], then it goes.
struct Entry {
    resource: ID3D12Resource,
    chunk: u64,
    width: u64,
    class: Class,
    chunks: BTreeMap<u32, Chunk>,
    dead: bool,
}

/// The buffers alive and the work for the next [`send`]: chunks taken (to be mapped), chunks
/// whose last user went (by that time, oldest first; one used again since is passed over), and
/// buffers ended with chunks mapped.
struct Registry {
    buffers: BTreeMap<u64, Entry>,
    next: u64,
    to_map: BTreeSet<(u64, u32)>,
    idle: VecDeque<(u64, u64, u32)>,
    dead: Vec<u64>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Registry {}

static SPARSE: Mutex<Registry> =
    Mutex::new(Registry { buffers: BTreeMap::new(), next: 0, to_map: BTreeSet::new(), idle: VecDeque::new(), dead: Vec::new() });

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    SPARSE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether [`send`] has work: set under [`SPARSE`]'s lock, read without it.
static PENDING: AtomicBool = AtomicBool::new(false);

/// The device's tiled resources tier, asked once (-1: not yet).
static TIER: AtomicI32 = AtomicI32::new(-1);

/// Per [`Class`]: reserved buffers alive, their bytes, bytes of chunks with memory, chunks
/// mapped; buffers made whole in place of reserved ones and spans refused for want of heap
/// memory, since the start; chunks mapped and unmapped since the last report.
static BUFFERS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static RESERVED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static HELD: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPPED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static WHOLE: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static REFUSED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static UNMAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];

/// The device's tiled resources tier (0 where it is not known).
fn tier(device: &ID3D12Device) -> i32 {
    let known = TIER.load(Ordering::Relaxed);
    if known >= 0 {
        return known;
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32)
    };
    let mut tier = if asked.is_ok() { options.TiledResourcesTier.0 } else { 0 };
    // `XIAOHU_RT_WHOLE`: the buffers are made whole whatever the device has, for a frame
    // capture: a replay builds the structures again in buffers it maps itself, and one of a
    // capture with reserved buffers stopped the card in a structure build (NVIDIA Nsight
    // Graphics 2026.4 under Proton; whether the mappings are why is not shown).
    // Read `XIAOHU_RT_WHOLE` before the tier test: behind it it was never read
    // (and never warned on an unknown word) when the tier was below 1.0.
    let rt_whole = xiaohu_core::switch::on("XIAOHU_RT_WHOLE");
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && rt_whole {
        tracing::info!(
            tier,
            "XIAOHU_RT_WHOLE: ray tracing's structure memory and positions' pool are made whole although the host \
             device has tiled resources"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    TIER.store(tier, Ordering::Relaxed);
    if tier < D3D12_TILED_RESOURCES_TIER_1.0 {
        tracing::warn!(
            tier,
            "no tiled resources on the host device: ray tracing's structure memory and positions' pool and the buffers of \
             streamed geometry are made whole"
        );
    } else {
        tracing::info!(
            tier,
            "tiled resources on the host device: ray tracing's structure memory and positions' pool are reserved buffers, \
             mapped where they are used; the buffers of streamed geometry too from tier 2"
        );
    }
    tier
}

/// A buffer of `class` was made whole where a reserved one was asked for (counted).
pub(crate) fn whole(class: Class) {
    WHOLE[class as usize].fetch_add(1, Ordering::Relaxed);
}

/// Round a non-empty byte width up to whole chunks without overflowing.
fn round_up_to_chunk(size: u64, chunk: u64) -> Option<u64> {
    if chunk == 0 {
        return None;
    }
    let size = size.max(1);
    let remainder = size % chunk;
    if remainder == 0 {
        Some(size)
    } else {
        size.checked_add(chunk - remainder)
    }
}

/// The inclusive chunk range touched by a byte span, clamped to the buffer.
fn span_chunks(width: u64, chunk: u64, at: u64, len: u64) -> Option<(u32, u32)> {
    if chunk == 0 || at >= width {
        return None;
    }
    // A zero-length use still holds the byte at `at`. Saturation makes an
    // oversized range cover the remaining buffer instead of wrapping back
    // to an earlier chunk.
    let end = at.saturating_add(len.max(1)).min(width);
    Some(((at / chunk) as u32, ((end - 1) / chunk) as u32))
}

/// Dedicated VRAM threshold for committing streamed geometry buffers whole:
/// 14 GiB.
///
/// Using 14 GiB instead of an exact `16 << 30` includes 16 GB GPUs whose
/// driver/OS reserves a few dozen MiB (for example, cards reporting ~16,064 to
/// 16,338 MiB instead of 16,384 MiB), while keeping 8–12 GB GPUs on sparse
/// tile-mapped buffers.
const GEOMETRY_WHOLE_VRAM: u64 = 14 << 30;

/// Physical system RAM threshold for committing streamed geometry buffers
/// whole: 20 GiB.
///
/// Under WDDM a committed `D3D12_HEAP_TYPE_DEFAULT` buffer is charged 1:1 to
/// Windows commit (so it can be paged out on eviction), even while it is
/// resident in VRAM: `Evict` does not lower the charge, only releasing the
/// resource does. A whole buffer therefore charges every byte of its width,
/// where a tile-mapped one charges only the chunks that hold live pieces.
/// 20 GiB includes 24 GB and larger systems (firmware and integrated GPU
/// reserve keep the reported size below 24 GiB, as `GEOMETRY_WHOLE_VRAM` sits
/// below 16 GiB) and keeps 16 GB systems, and an unknown size (0), on
/// tile-mapped buffers.
const GEOMETRY_WHOLE_RAM: u64 = 20 << 30;

/// Bytes of physical system memory Windows reports (a little under the
/// installed size: firmware keeps some back), 0 where it cannot be read.
#[cfg(windows)]
fn ram_bytes() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a zeroed MEMORYSTATUSEX with its length set, as the call asks.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `m` is initialized with `dwLength`.
    if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 { m.ullTotalPhys } else { 0 }
}

/// Bytes of physical system memory: not known off Windows (0).
#[cfg(not(windows))]
fn ram_bytes() -> u64 {
    0
}

/// Whether a host with `dedicated_vram` bytes of dedicated VRAM and
/// `physical_ram` bytes of physical system RAM commits streamed geometry
/// buffers whole instead of tile-mapping them.
#[inline]
fn geometry_whole_fits(dedicated_vram: u64, physical_ram: u64) -> bool {
    dedicated_vram >= GEOMETRY_WHOLE_VRAM && physical_ram >= GEOMETRY_WHOLE_RAM
}

/// Profile-aware wrapper around [`geometry_whole_fits`] that honors explicit
/// `--card-budget` caps and the 12 GB Series X VRAM profile so simulating or
/// enforcing a smaller VRAM budget stays on sparse tile-mapped buffers.
#[inline]
fn geometry_whole_fits_for_profile(
    dedicated_vram: u64,
    physical_ram: u64,
    asked_budget_mb: Option<u64>,
    card12_profile: bool,
) -> bool {
    if card12_profile {
        return false;
    }
    let effective = match asked_budget_mb {
        Some(mb) => dedicated_vram.min(mb << 20),
        None => dedicated_vram,
    };
    geometry_whole_fits(effective, physical_ram)
}

impl Sparse {
    /// A reserved buffer of `size` bytes (on `chunk`, whole tiles) starting in `state`, with
    /// unordered access, nothing mapped. `None` below the tiled resources tier its class needs
    /// ([`Class::tier`]), for streamed geometry on hosts with at least 14 GiB dedicated VRAM and
    /// 20 GiB physical RAM, or where it cannot be made (said once): the caller makes the buffer
    /// whole.
    pub(crate) fn new(size: u64, chunk: u64, state: D3D12_RESOURCE_STATES, class: Class) -> Option<Arc<Sparse>> {
        let host = crate::host::host()?;
        // Streamed geometry on a host with >= 14 GiB dedicated VRAM and >= 20 GiB
        // physical RAM: commit whole instead of tile-mapping so the large
        // geometry buffers avoid per-chunk tile-map overhead. `pieces` commits
        // a DEFAULT buffer whole when `None` is returned, and WDDM still
        // charges a committed DEFAULT buffer 1:1 to Windows commit, so systems
        // with < 20 GiB physical RAM stay tile-mapped to avoid exhausting commit.
        let (vram, ram, asked, card12) = if class == Class::Geometry {
            (
                host.adapter_memory(),
                ram_bytes(),
                crate::cardmem::asked_budget_mb(),
                crate::cardmem::card12_profile(),
            )
        } else {
            (0, 0, None, false)
        };
        if class == Class::Geometry && geometry_whole_fits_for_profile(vram, ram, asked, card12) {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::info!(
                    vram_mb = vram >> 20,
                    ram_mb = ram >> 20,
                    "streamed geometry: buffers committed whole, not tile-mapped \
                     (dedicated VRAM >= 14 GiB and physical RAM >= 20 GiB)"
                );
            });
            return None;
        }
        if tier(&host.device) < class.tier() || chunk == 0 || !chunk.is_multiple_of(TILE) {
            return None;
        }
        let width = round_up_to_chunk(size, chunk)?;
        if width / chunk > u64::from(u32::MAX) {
            return None;
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        let r = unsafe { host.device.CreateReservedResource(&desc, state, None, &mut made) };
        let Some(resource) = r.as_ref().ok().and(made) else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = ?r.err(), size, "a reserved buffer could not be made: made whole instead (said once)");
            });
            return None;
        };
        // Said only once a reserved buffer exists, so it never contradicts a
        // whole buffer made for another reason (tier, `XIAOHU_RT_WHOLE`,
        // `--card-budget`, 12 GB profile, or a failed creation).
        if class == Class::Geometry && geometry_whole_fits_for_profile(vram, GEOMETRY_WHOLE_RAM, asked, card12) {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::info!(
                    vram_mb = vram >> 20,
                    ram_mb = ram >> 20,
                    "streamed geometry: buffers tile-mapped, not committed whole \
                     (dedicated VRAM >= 14 GiB but physical RAM < 20 GiB)"
                );
            });
        }
        let id = {
            let mut r = registry();
            let id = r.next;
            r.next += 1;
            r.buffers.insert(
                id,
                Entry { resource: resource.clone(), chunk, width, class, chunks: BTreeMap::new(), dead: false },
            );
            id
        };
        BUFFERS[class as usize].fetch_add(1, Ordering::Relaxed);
        RESERVED[class as usize].fetch_add(width, Ordering::Relaxed);
        Some(Arc::new(Sparse { id, resource, width, chunk, class }))
    }

    /// The buffer (its width the size asked for, on its chunk).
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }

    /// A span of the `len` bytes at `at` (from its start): every chunk they touch counts a user
    /// more, and one with no memory takes a piece of a heap now. `None` (counted, said once)
    /// where a piece cannot be had: nothing is taken. `None` too for bytes past its end (not
    /// reached: its users' ranges lie in it).
    pub(crate) fn span(self: &Arc<Self>, at: u64, len: u64) -> Option<Span> {
        let (first, last) = span_chunks(self.width, self.chunk, at, len)?;
        let host = crate::host::host()?;
        let mut r = registry();
        let Registry { buffers, to_map, .. } = &mut *r;
        let entry = buffers.get_mut(&self.id)?;
        for c in first..=last {
            if let Some(k) = entry.chunks.get_mut(&c) {
                k.users += 1;
                k.idle_at = None;
                continue;
            }
            match crate::heaps::tiles(&host.device, crate::heaps::Kind::Card, self.class.pool(), self.chunk) {
                Some(tiles) => {
                    entry.chunks.insert(c, Chunk { users: 1, tiles, mapped: false, idle_at: None });
                    to_map.insert((self.id, c));
                    HELD[self.class as usize].fetch_add(self.chunk, Ordering::Relaxed);
                }
                None => {
                    if c > first {
                        release(&mut r, self.id, first, c - 1);
                    }
                    REFUSED[self.class as usize].fetch_add(1, Ordering::Relaxed);
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        tracing::warn!(
                            bytes = self.chunk,
                            "no heap memory for a chunk of a reserved buffer: what would use it is refused (said once, \
                             counted)"
                        );
                    });
                    return None;
                }
            }
        }
        if !r.to_map.is_empty() {
            PENDING.store(true, Ordering::Release);
        }
        Some(Span { sparse: self.clone(), first, last })
    }
}

impl Drop for Sparse {
    /// Its chunks that are not mapped give their pieces back now; those mapped are mapped to
    /// NULL at the next [`send`], and the buffer goes then. (No span of it is left: each holds
    /// it.)
    fn drop(&mut self) {
        let ended = {
            let mut r = registry();
            let Some(entry) = r.buffers.get_mut(&self.id) else { return };
            let before = entry.chunks.len() as u64;
            entry.chunks.retain(|_, k| k.mapped);
            let freed = before - entry.chunks.len() as u64;
            HELD[self.class as usize].fetch_sub(freed * self.chunk, Ordering::Relaxed);
            if entry.chunks.is_empty() {
                RESERVED[self.class as usize].fetch_sub(self.width, Ordering::Relaxed);
                BUFFERS[self.class as usize].fetch_sub(1, Ordering::Relaxed);
                r.buffers.remove(&self.id).map(|e| e.resource)
            } else {
                entry.dead = true;
                r.dead.push(self.id);
                PENDING.store(true, Ordering::Release);
                None
            }
        };
        // (a submission running now may have used it)
        if let Some(resource) = ended {
            crate::host::retire(resource);
        }
    }
}

impl Span {
    /// Its chunks: the buffer's id, the first and the last.
    pub(crate) fn chunks(&self) -> (u64, u32, u32) {
        (self.sparse.id, self.first, self.last)
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        release(&mut registry(), self.sparse.id, self.first, self.last);
    }
}

/// Chunks `first` to `last` of buffer `id` count a user less (under [`SPARSE`]'s lock). One
/// left with none gives its piece back if it is not mapped (nothing on a queue maps it), else
/// stands idle from now.
fn release(r: &mut Registry, id: u64, first: u32, last: u32) {
    let Registry { buffers, to_map, idle, .. } = r;
    let Some(entry) = buffers.get_mut(&id) else { return };
    let now = crate::host::now_us();
    for c in first..=last {
        let Some(k) = entry.chunks.get_mut(&c) else { continue };
        k.users = k.users.saturating_sub(1);
        if k.users > 0 {
            continue;
        }
        if k.mapped {
            k.idle_at = Some(now);
            idle.push_back((now, id, c));
            PENDING.store(true, Ordering::Release);
        } else {
            entry.chunks.remove(&c);
            to_map.remove(&(id, c));
            HELD[entry.class as usize].fetch_sub(entry.chunk, Ordering::Relaxed);
        }
    }
}

/// A mapping to send: tiles of `resource` from `tile`, `tiles` of them, to a heap's tiles from
/// the second of `heap`, or to NULL.
struct Op {
    resource: ID3D12Resource,
    tile: u32,
    tiles: u32,
    heap: Option<(ID3D12Heap, u32)>,
}

/// Defers idle tile unmaps (`SEND_TILES` + `UpdateTileMappings(NULL)`) off a
/// submission that is already mapping new tiles, provided VRAM is under target.
const fn should_defer_idle_unmaps(async_paging: bool, has_maps: bool, card_over: bool) -> bool {
    async_paging && has_maps && !card_over
}

/// The buffers' queue operations, ahead of the lists of the submission being prepared
/// (`Host::submit`, under the submission lock): every taken chunk mapped; every chunk idle for
/// [`idle_us`], and every mapped chunk of a buffer that ended, mapped to NULL, its piece going
/// back once this submission has finished (and an ended buffer with it).
pub(crate) fn send(host: &crate::host::Host) {
    if !PENDING.load(Ordering::Acquire) {
        return;
    }
    let now = crate::host::now_us();
    let idle_timeout = idle_us(host);
    let max_unmaps = max_unmaps_per_submit(host);
    let (mut maps, mut unmaps, mut geom_maps, mut geom_unmaps) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut back: Vec<crate::heaps::Tiles> = Vec::new();
    let mut ended: Vec<ID3D12Resource> = Vec::new();
    {
        let mut r = registry();
        let Registry { buffers, to_map, idle, dead, .. } = &mut *r;
        for (id, c) in std::mem::take(to_map) {
            let Some(e) = buffers.get_mut(&id) else { continue };
            let Some(k) = e.chunks.get_mut(&c) else { continue };
            if k.mapped {
                continue;
            }
            k.mapped = true;
            let tiles = (e.chunk / TILE) as u32;
            let op = Op {
                resource: e.resource.clone(),
                tile: c * tiles,
                tiles,
                heap: Some((k.tiles.heap().clone(), (k.tiles.at() / TILE) as u32)),
            };
            if uses_copy_queue(e.class) {
                geom_maps.push(op);
            } else {
                maps.push(op);
            }
            MAPPED[e.class as usize].fetch_add(1, Ordering::Relaxed);
            MAPS[e.class as usize].fetch_add(1, Ordering::Relaxed);
        }
        let wm_trim = crate::cardmem::trim_pressure();
        let wm_low = crate::cardmem::low_reserve();
        let mut idle_unmapped = 0usize;
        let mut idle_unmapped_bytes = 0u64;
        let defer_idle = should_defer_idle_unmaps(
            crate::perf_flags::async_paging(),
            !maps.is_empty(),
            crate::cardmem::is_over_target_cached() || wm_trim,
        );
        while !defer_idle && idle_unmapped < max_unmaps {
            let Some(&(at, id, c)) = idle.front() else {
                break;
            };
            if at.saturating_add(idle_timeout) > now {
                break;
            }
            idle.pop_front();
            let Some(e) = buffers.get_mut(&id).filter(|e| !e.dead) else { continue };
            if !e.chunks.get(&c).is_some_and(|k| k.mapped && k.users == 0 && k.idle_at == Some(at)) {
                continue;
            }
            let Some(k) = e.chunks.remove(&c) else { continue };
            let tiles = (e.chunk / TILE) as u32;
            let op = Op { resource: e.resource.clone(), tile: c * tiles, tiles, heap: None };
            if uses_copy_queue(e.class) {
                geom_unmaps.push(op);
            } else {
                unmaps.push(op);
            }
            back.push(k.tiles);
            let class = e.class as usize;
            MAPPED[class].fetch_sub(1, Ordering::Relaxed);
            UNMAPS[class].fetch_add(1, Ordering::Relaxed);
            crate::texevents::note_sparse_unmap();
            HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
            idle_unmapped += 1;
            idle_unmapped_bytes = idle_unmapped_bytes.saturating_add(e.chunk);
        }
        if (wm_trim || wm_low) && idle_unmapped_bytes > 0 {
            crate::cardmem::note_watermark_saved(
                crate::cardmem::WatermarkConsumer::Sparse,
                idle_unmapped_bytes,
            );
        }
        for id in std::mem::take(dead) {
            let Some(e) = buffers.remove(&id) else { continue };
            let (tiles, class) = ((e.chunk / TILE) as u32, e.class as usize);
            let to_copy = uses_copy_queue(e.class);
            for (c, k) in e.chunks {
                let op = Op { resource: e.resource.clone(), tile: c * tiles, tiles, heap: None };
                if to_copy {
                    geom_unmaps.push(op);
                } else {
                    unmaps.push(op);
                }
                back.push(k.tiles);
                MAPPED[class].fetch_sub(1, Ordering::Relaxed);
                UNMAPS[class].fetch_add(1, Ordering::Relaxed);
                HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
            }
            RESERVED[class].fetch_sub(e.width, Ordering::Relaxed);
            BUFFERS[class].fetch_sub(1, Ordering::Relaxed);
            ended.push(e.resource);
        }
        PENDING.store(!to_map.is_empty() || !idle.is_empty() || !dead.is_empty(), Ordering::Release);
    }
    if !unmaps.is_empty() {
        host.tiles_send(true, |queue| update(queue, &mut unmaps));
    }
    if !maps.is_empty() {
        host.tiles_send(false, |queue| update(queue, &mut maps));
    }
    if !geom_unmaps.is_empty() {
        host.geometry_tiles_send(true, |queue| update(queue, &mut geom_unmaps));
    }
    if !geom_maps.is_empty() {
        host.geometry_tiles_send(false, |queue| update(queue, &mut geom_maps));
    }
    // The buffers before their pieces: no buffer left maps a piece given back.
    if !back.is_empty() || !ended.is_empty() {
        crate::host::retire((ended, back));
    }
}

#[inline]
fn uses_copy_queue(class: Class) -> bool {
    class == Class::Geometry
}

/// `ops` on `queue`: one `UpdateTileMappings` a buffer and heap (to NULL: a buffer).
fn update(queue: &ID3D12CommandQueue, ops: &mut [Op]) {
    let key = |o: &Op| (o.resource.as_raw() as usize, o.heap.as_ref().map_or(0, |h| h.0.as_raw() as usize));
    ops.sort_by_key(key);
    for group in ops.chunk_by(|a, b| key(a) == key(b)) {
        let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
            group.iter().map(|o| D3D12_TILED_RESOURCE_COORDINATE { X: o.tile, Y: 0, Z: 0, Subresource: 0 }).collect();
        let sizes: Vec<D3D12_TILE_REGION_SIZE> =
            group.iter().map(|o| D3D12_TILE_REGION_SIZE { NumTiles: o.tiles, UseBox: false.into(), ..Default::default() }).collect();
        let flags: Vec<D3D12_TILE_RANGE_FLAGS> = group
            .iter()
            .map(|o| if o.heap.is_some() { D3D12_TILE_RANGE_FLAG_NONE } else { D3D12_TILE_RANGE_FLAG_NULL })
            .collect();
        let offsets: Vec<u32> = group.iter().map(|o| o.heap.as_ref().map_or(0, |h| h.1)).collect();
        let counts: Vec<u32> = group.iter().map(|o| o.tiles).collect();
        let n = group.len() as u32;
        // SAFETY: our queue, a live reserved buffer and heap; arrays of `n` each; the regions lie
        // in the buffer and the heap ranges in the heap (pieces of it).
        unsafe {
            let _hitch = crate::hitch::PagingSub::Tiles.enter();
            queue.UpdateTileMappings(
                &group[0].resource,
                n,
                Some(coords.as_ptr()),
                Some(sizes.as_ptr()),
                group[0].heap.as_ref().map(|h| &h.0),
                n,
                Some(flags.as_ptr()),
                Some(offsets.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
}

/// A class's counts for the ray-tracing report.
#[cfg(feature = "diagnostics")]
pub(crate) struct Counts {
    /// The device's tiled resources tier (0: none, or not asked yet).
    pub(crate) tier: i32,
    /// Reserved buffers alive, their bytes, bytes with memory (chunks taken or mapped), chunks
    /// mapped.
    pub(crate) buffers: u64,
    pub(crate) reserved: u64,
    pub(crate) held: u64,
    pub(crate) mapped: u64,
    /// Since the start: buffers made whole in place of reserved ones, spans refused for want
    /// of heap memory.
    pub(crate) whole: u64,
    pub(crate) refused: u64,
    /// Since the last report: chunks mapped, unmapped.
    pub(crate) maps: u64,
    pub(crate) unmaps: u64,
}

/// [`Counts`] of `class` (the report takes those since the last).
#[cfg(feature = "diagnostics")]
pub(crate) fn counts(class: Class) -> Counts {
    let i = class as usize;
    let get = |a: &[AtomicU64; CLASSES]| a[i].load(Ordering::Relaxed);
    Counts {
        tier: TIER.load(Ordering::Relaxed).max(0),
        buffers: get(&BUFFERS),
        reserved: get(&RESERVED),
        held: get(&HELD),
        mapped: get(&MAPPED),
        whole: get(&WHOLE),
        refused: get(&REFUSED),
        maps: MAPS[i].swap(0, Ordering::Relaxed),
        unmaps: UNMAPS[i].swap(0, Ordering::Relaxed),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_idle_timeout_scales_by_vram_and_honors_override() {
        let gib = 1u64 << 30;
        // <= 10 GiB VRAM adapts to live DXGI usage (< 90% => 6 s, >= 90% => 2 s, unknown => 5 s).
        assert_eq!(resolve_idle_us(None, None, None), 5_000_000);
        assert_eq!(resolve_idle_us(None, Some(8_192), None), 5_000_000);
        assert_eq!(resolve_idle_us(None, Some(8_192), Some((6 * gib, 8 * gib))), 6_000_000);
        assert_eq!(resolve_idle_us(None, Some(8_192), Some((7_100 << 20, 8_000 << 20))), 6_000_000);
        assert_eq!(resolve_idle_us(None, Some(8_192), Some((7_200 << 20, 8_000 << 20))), 2_000_000);
        assert_eq!(resolve_idle_us(None, Some(10_240), Some((8 * gib, 10 * gib))), 6_000_000);
        assert_eq!(resolve_idle_us(None, Some(10_067), Some((9_500 << 20, 10_000 << 20))), 2_000_000);
        assert_eq!(resolve_idle_us(None, Some(11_264), None), 15_000_000);
        assert_eq!(resolve_idle_us(None, Some(12_000), None), 15_000_000);
        assert_eq!(resolve_idle_us(None, Some(14_336), None), 15_000_000);
        assert_eq!(resolve_idle_us(None, Some(15_360), None), 60_000_000);
        assert_eq!(resolve_idle_us(None, Some(16_050), None), 60_000_000);
        assert_eq!(resolve_idle_us(None, Some(20_480), None), 60_000_000);
        assert_eq!(resolve_idle_us(None, Some(21_504), None), 300_000_000);
        assert_eq!(resolve_idle_us(None, Some(24_142), None), 300_000_000);
        assert_eq!(resolve_idle_us(None, Some(32_200), None), 300_000_000);
        assert_eq!(resolve_idle_us(Some("5000"), Some(32_768), None), 5_000_000);
        assert_eq!(resolve_idle_us(Some("0"), Some(24_576), None), 0);
        assert_eq!(resolve_idle_us(Some("99999999"), Some(8_192), None), 3_600_000_000);

        assert_eq!(resolve_max_unmaps_per_submit(None), 4);
        assert_eq!(resolve_max_unmaps_per_submit(Some(8_192)), 4);
        assert_eq!(resolve_max_unmaps_per_submit(Some(10_240)), 4);
        assert_eq!(resolve_max_unmaps_per_submit(Some(12_288)), 6);
        assert_eq!(resolve_max_unmaps_per_submit(Some(14_336)), 6);
        assert_eq!(resolve_max_unmaps_per_submit(Some(16_384)), 8);
        assert_eq!(resolve_max_unmaps_per_submit(Some(24_576)), 8);

        // 12 GB Series X profile uses pressure-adaptive 6s / 2s idle unmap instead of 15s; env override wins.
        assert_eq!(resolve_idle_us_for_profile(None, Some(12_010), Some((8_000, 10_400)), false), 15_000_000);
        assert_eq!(resolve_idle_us_for_profile(None, Some(12_010), Some((8_000, 10_400)), true), 6_000_000);
        assert_eq!(resolve_idle_us_for_profile(None, Some(12_010), Some((9_500, 10_400)), true), 2_000_000);
        assert_eq!(resolve_idle_us_for_profile(Some("9000"), Some(12_010), Some((9_500, 10_400)), true), 9_000_000);
    }
}

#[cfg(test)]
mod span_tests {
    use super::{
        geometry_whole_fits, geometry_whole_fits_for_profile, round_up_to_chunk, should_defer_idle_unmaps, span_chunks,
    };

    /// Ample system RAM, so only the VRAM side decides.
    const RAM_32GB: u64 = 32 << 30;

    #[test]
    fn geometry_whole_threshold_includes_16gb_cards_with_os_reserve_and_excludes_12gb() {
        // Unknown (0), 8 GB, and 12 GB cards stay sparse/tiled.
        assert!(!geometry_whole_fits(0, RAM_32GB));
        assert!(!geometry_whole_fits(8 << 30, RAM_32GB));
        assert!(!geometry_whole_fits(12 << 30, RAM_32GB));
        assert!(!geometry_whole_fits((14 << 30) - 1, RAM_32GB));
        // 14 GiB boundary and 16 GB cards with slightly < 16,384 MiB reported VRAM.
        assert!(geometry_whole_fits(14 << 30, RAM_32GB));
        assert!(geometry_whole_fits(16_064 << 20, RAM_32GB));
        assert!(geometry_whole_fits(16_338 << 20, RAM_32GB));
        assert!(geometry_whole_fits(24 << 30, RAM_32GB));

        // Explicit --card-budget caps below 14 GiB and the 12 GB profile keep sparse tiling.
        assert!(geometry_whole_fits_for_profile(16_064 << 20, RAM_32GB, None, false));
        assert!(geometry_whole_fits_for_profile(24 << 30, RAM_32GB, Some(16_384), false));
        assert!(!geometry_whole_fits_for_profile(16_064 << 20, RAM_32GB, Some(12_288), false));
        assert!(!geometry_whole_fits_for_profile(16_064 << 20, RAM_32GB, None, true));
        assert!(!geometry_whole_fits_for_profile(12 << 30, RAM_32GB, Some(24_576), false));
    }

    #[test]
    fn geometry_whole_needs_20gib_ram_so_16gb_systems_stay_tiled() {
        // A whole DEFAULT buffer is charged to Windows commit in full, so a
        // 16 GB system keeps tile-mapped buffers whatever its card has.
        for vram in [16_338u64 << 20, 24 << 30] {
            // Unknown (0), 16 GB as installed, 16 GB as Windows reports it, and the boundary.
            assert!(!geometry_whole_fits(vram, 0), "vram {vram}: unknown RAM");
            assert!(
                !geometry_whole_fits(vram, 15_900 << 20),
                "vram {vram}: 16 GB reported"
            );
            assert!(!geometry_whole_fits(vram, 16 << 30), "vram {vram}: 16 GiB");
            assert!(
                !geometry_whole_fits(vram, (20 << 30) - 1),
                "vram {vram}: 20 GiB - 1"
            );
            // The boundary, 24 GB as Windows reports it, and 32 GB.
            assert!(geometry_whole_fits(vram, 20 << 30), "vram {vram}: 20 GiB");
            assert!(
                geometry_whole_fits(vram, 23_800 << 20),
                "vram {vram}: 24 GB reported"
            );
            assert!(geometry_whole_fits(vram, 32 << 30), "vram {vram}: 32 GiB");
        }
        // The failing configuration: a 16 GB card in a 16 GB PC stays tiled;
        // the same card with 24 or 32 GB of RAM commits whole.
        assert!(!geometry_whole_fits(16_338 << 20, 15_900 << 20));
        assert!(!geometry_whole_fits(16_338 << 20, 16 << 30));
        assert!(geometry_whole_fits(16_338 << 20, 24 << 30));
        assert!(geometry_whole_fits(16_338 << 20, 32 << 30));
        assert!(!geometry_whole_fits_for_profile(16_338 << 20, 16 << 30, None, false));
        // Ample RAM does not lift a 12 GB card (control for the VRAM side).
        assert!(!geometry_whole_fits(12 << 30, 32 << 30));
    }

    #[test]
    fn rounds_nonempty_width_without_overflow() {
        assert_eq!(round_up_to_chunk(0, 4), Some(4));
        assert_eq!(round_up_to_chunk(4, 4), Some(4));
        assert_eq!(round_up_to_chunk(5, 4), Some(8));
        assert_eq!(round_up_to_chunk(u64::MAX, 4), None);
        assert_eq!(round_up_to_chunk(1, 0), None);
    }

    #[test]
    fn span_uses_one_byte_for_zero_length_and_clamps_to_width() {
        assert_eq!(span_chunks(16, 4, 3, 0), Some((0, 0)));
        assert_eq!(span_chunks(16, 4, 3, 2), Some((0, 1)));
        assert_eq!(span_chunks(16, 4, 12, 100), Some((3, 3)));
        assert_eq!(span_chunks(16, 4, 16, 1), None);
    }

    #[test]
    fn overflowing_span_end_saturates_at_buffer_end() {
        assert_eq!(span_chunks(16, 4, 15, u64::MAX), Some((3, 3)));
        assert_eq!(span_chunks(16, 4, 8, u64::MAX), Some((2, 3)));
    }

    #[test]
    fn idle_unmaps_defer_only_when_async_paging_has_maps_and_vram_has_room() {
        assert!(!should_defer_idle_unmaps(false, true, false));
        assert!(!should_defer_idle_unmaps(true, false, false));
        assert!(!should_defer_idle_unmaps(true, true, true));
        assert!(should_defer_idle_unmaps(true, true, false));
    }

    #[test]
    fn watermarks_tighten_sparse_idle_timeout_while_honoring_env_override() {
        use super::{WATERMARK_LOW_IDLE_US, WATERMARK_TRIM_IDLE_US, resolve_watermark_idle_us};
        assert_eq!(resolve_watermark_idle_us(None, 6_000_000, false, false), 6_000_000);
        assert_eq!(resolve_watermark_idle_us(None, 6_000_000, false, true), WATERMARK_LOW_IDLE_US);
        assert_eq!(resolve_watermark_idle_us(None, 6_000_000, true, true), WATERMARK_TRIM_IDLE_US);
        assert_eq!(resolve_watermark_idle_us(None, 100_000, true, true), 100_000);
        // Explicit env override always wins even under trim_pressure.
        assert_eq!(resolve_watermark_idle_us(Some(5_000_000), 6_000_000, true, true), 5_000_000);
    }

    #[test]
    fn only_geometry_tile_mappings_route_to_copy_queue() {
        assert!(super::uses_copy_queue(super::Class::Geometry));
        assert!(!super::uses_copy_queue(super::Class::Positions));
        assert!(!super::uses_copy_queue(super::Class::Structures));
    }
}
