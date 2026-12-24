//! The memory the layer takes on the host device, by pool: what each pool
//! holds now, in every build, for a log line ([`second`]) and the
//! performance panel (`crate::overlay::perf`).
//!
//! A pool is a purpose, as one tuning memory names it ([`Pool`]); the
//! maker of a resource names the pool, as a parameter of the function that
//! makes it (`Host::uav_buffer` and its kin, `crate::heaps::buffer`). Each
//! count says where the memory lies ([`Place`], from the heap's
//! properties): the card's own memory (heap types DEFAULT and GPU_UPLOAD,
//! a custom heap in pool L1) or the PC's (UPLOAD, READBACK, the custom
//! write-back heap of `Host::shared_buffer`).
//!
//! What is counted, and its bytes:
//! - A committed resource ([`committed`]): a buffer's width on 64 KiB (the
//!   step D3D12 places a buffer on), a texture's `GetResourceAllocationInfo`
//!   size.
//! - A heap used whole by one maker ([`heap`]): its size. A resource placed
//!   in it takes nothing more (`Host::uav_buffer_from`).
//! - A piece of a heap of `crate::heaps`' ([`piece`]): the piece's length,
//!   in the maker's pool; the heaps themselves ([`heap_of_pieces`]) are
//!   counted apart, and what pieces do not take of them is their free
//!   space.
//! - The textures the title places (`crate::texheap`): D3D12 Memory
//!   Allocator's own counts of its heaps and of the pieces taken, read when
//!   the account is read; the pieces are [`Pool::Streamed`], the rest of
//!   those heaps is free space.
//!
//! What is done with the account, the card's budget and what each pool
//! gives up for it, is `crate::cardmem`; its figures end the line.
//!
//! So the pools on the card and the free space of the layer's heaps there
//! are the card's memory the layer took. The system's count of the card's
//! memory in use (`Host::video_memory_groups`) less that is memory nothing
//! here names: the runtime's and the driver's own, DLSS's, the swap chain,
//! pipelines, descriptor and query heaps (not counted: small, and their
//! memory is the host's to lay out).
//!
//! A count ends when the host destroys the object: a private-data object of
//! the resource's or the heap's ([`Tag`]), which the host releases then, as
//! `crate::host`'s `Gone` and `crate::heaps`' pieces are; no release path
//! has to know of the account. A piece of `crate::heaps` is taken out by
//! that module's own private data, so a piece costs two atomic adds and
//! nothing else. The counts are atomics, read without a lock of the
//! layer's by the panel four times a second ([`now`]).

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// What memory is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Pool {
    /// The textures the title places in its memory and streams: pieces of
    /// D3D12 Memory Allocator's heaps (`crate::texheap`), the kept mip
    /// textures among them (`crate::mips`).
    Streamed = 0,
    /// The title's texture objects (its render targets and the other
    /// textures it makes as objects, `crate::resource` `host_texture`),
    /// their depth twins and the buffers copies between twins and aliased
    /// textures go through.
    Textures,
    /// Host copies of title memory (`crate::shadow`): buffers on the card,
    /// windows mapped on the card or in the PC's memory, buffer objects'
    /// copies, the hashes of copies' pieces on the card.
    Copies,
    /// The title's graphics heap fed on the card (`crate::heapfeed`,
    /// `Host::uav_buffer_in_heap`).
    FedHeap,
    /// The buffers streamed geometry is cut from (`crate::pieces`).
    Geometry,
    /// Ray tracing (`crate::rt`): structures, scratch, the positions' pool,
    /// decoded inputs, instance arrays, counts.
    RayTracing,
    /// What binding takes: the lists' scratch chunks and constants on the
    /// card, indirect work's budget and arguments, the shift table
    /// (`crate::descriptor::host`), the walks' directory and tables
    /// (`crate::memory`), buffers a list's copy goes through.
    Bind,
    /// Frame generation's own textures (`crate::dlssfg`).
    FrameGen,
    /// The sharpening pass's copy of the upscaled picture (`crate::sharpen`).
    Sharpen,
    /// The stabiliser's copy of the upscaled picture and its histories
    /// (`crate::stabilise`).
    Stabilise,
    /// Upload and staging memory the CPU fills for the card to read.
    Upload,
    /// Memory the card writes for the CPU to read: read-back buffers,
    /// textures' read-back buffers (`crate::copyback`), what shaders wrote
    /// to copies fetched back, occlusion query results.
    ReadBack,
    /// Diagnostics and timing: time stamps, the pass recorder, captures.
    Diagnostics,
    /// The heaps the title's alias pool's host copies share
    /// (`crate::poolheap`); without sharing those copies are with the
    /// texture objects and the title memory copies.
    AliasPool,
}

/// Every pool, in [`Pool`]'s order.
pub(crate) const POOLS: [Pool; 14] = [
    Pool::Streamed,
    Pool::Textures,
    Pool::Copies,
    Pool::FedHeap,
    Pool::Geometry,
    Pool::RayTracing,
    Pool::Bind,
    Pool::FrameGen,
    Pool::Sharpen,
    Pool::Stabilise,
    Pool::Upload,
    Pool::ReadBack,
    Pool::Diagnostics,
    Pool::AliasPool,
];
const N: usize = POOLS.len();

impl Pool {
    /// Its name in the log line and on the panel (20 characters at most).
    pub(crate) fn name(self) -> &'static str {
        let (key, fallback) = match self {
            Pool::Streamed => ("pool.streamed", "streamed textures"),
            Pool::Textures => ("pool.textures", "texture objects"),
            Pool::Copies => ("pool.copies", "title memory copies"),
            Pool::FedHeap => ("pool.fed_heap", "fed graphics heap"),
            Pool::Geometry => ("pool.geometry", "geometry pieces"),
            Pool::RayTracing => ("pool.ray_tracing", "ray tracing"),
            Pool::Bind => ("pool.bind", "bind scratch, tables"),
            Pool::FrameGen => ("pool.frame_gen", "frame generation"),
            Pool::Sharpen => ("pool.sharpen", "sharpening"),
            Pool::Stabilise => ("pool.stabilise", "stabilising"),
            Pool::Upload => ("pool.upload", "upload, staging"),
            Pool::ReadBack => ("pool.read_back", "read-backs"),
            Pool::Diagnostics => ("pool.diagnostics", "diagnostics"),
            Pool::AliasPool => ("pool.alias_pool", "alias pool, shared"),
        };
        xiaohu_core::i18n::lookup(key).unwrap_or(fallback)
    }
}

/// Where memory lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Place {
    /// The card's own memory.
    Card = 0,
    /// The PC's memory.
    Pc = 1,
}

/// Where a heap of `heap`'s properties lies.
pub(crate) fn place_of(heap: &D3D12_HEAP_PROPERTIES) -> Place {
    match heap.Type {
        D3D12_HEAP_TYPE_DEFAULT | D3D12_HEAP_TYPE_GPU_UPLOAD => Place::Card,
        D3D12_HEAP_TYPE_CUSTOM if heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L1 => Place::Card,
        _ => Place::Pc,
    }
}

/// Bytes alive by pool and place: committed resources, heaps used whole,
/// pieces of `crate::heaps`' heaps (not `crate::texheap`'s, read at
/// [`now`]).
static BYTES: [[AtomicU64; 2]; N] = [const { [const { AtomicU64::new(0) }; 2] }; N];
/// `crate::heaps`' heaps by place, and the bytes of their pieces taken.
static HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static IN_HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Objects that took no private data, so are not counted (said once).
static UNTAGGED: AtomicU64 = AtomicU64::new(0);

fn add(pool: Pool, place: Place, bytes: u64) {
    BYTES[pool as usize][place as usize].fetch_add(bytes, Ordering::Relaxed);
}

fn sub(pool: usize, place: usize, bytes: u64) {
    BYTES[pool][place].fetch_sub(bytes, Ordering::Relaxed);
}

/// `resource`, made committed in a heap of `heap`'s properties, is counted
/// into `pool` until the host destroys it.
pub(crate) fn committed(pool: Pool, heap: &D3D12_HEAP_PROPERTIES, resource: &ID3D12Resource) {
    // SAFETY: a plain query of a live resource.
    let desc = unsafe { resource.GetDesc() };
    let bytes = if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        desc.Width.next_multiple_of(64 << 10)
    } else {
        let Some(host) = crate::host::host() else { return };
        // SAFETY: a plain query on a live device.
        unsafe { host.device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes }
    };
    tag(resource, pool, place_of(heap), bytes);
}

/// `heap`, made for `pool` and used whole by it, is counted into it until
/// the host destroys it.
pub(crate) fn heap(pool: Pool, heap: &ID3D12Heap) {
    // SAFETY: a plain query of a live heap.
    let desc = unsafe { heap.GetDesc() };
    tag(heap, pool, place_of(&desc.Properties), desc.SizeInBytes);
}

/// A heap of `crate::heaps`' of `bytes` was made at `place`;
/// [`heap_of_pieces_gone`] when it is released.
pub(crate) fn heap_of_pieces(place: Place, bytes: u64) {
    HEAPS[place as usize].fetch_add(bytes, Ordering::Relaxed);
}

/// A heap [`heap_of_pieces`] counted was released.
pub(crate) fn heap_of_pieces_gone(place: Place, bytes: u64) {
    HEAPS[place as usize].fetch_sub(bytes, Ordering::Relaxed);
}

/// A piece of `bytes` of a heap of `crate::heaps`' at `place` was taken for
/// `pool`; [`piece_back`] when it is given back.
pub(crate) fn piece(pool: Pool, place: Place, bytes: u64) {
    add(pool, place, bytes);
    IN_HEAPS[place as usize].fetch_add(bytes, Ordering::Relaxed);
}

/// A piece [`piece`] counted was given back.
pub(crate) fn piece_back(pool: Pool, place: Place, bytes: u64) {
    sub(pool as usize, place as usize, bytes);
    IN_HEAPS[place as usize].fetch_sub(bytes, Ordering::Relaxed);
}

/// Counts `bytes` at `place` into `pool` until the host destroys `object`.
fn tag(object: &ID3D12Object, pool: Pool, place: Place, bytes: u64) {
    let tag = Box::into_raw(Box::new(Tag { methods: &METHODS, refs: AtomicU32::new(1), pool, place, bytes }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(tag.cast()) };
    // Counted first: the host may release the tag at once on a refusal.
    add(pool, place, bytes);
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own and releases it when it destroys the object.
    if let Err(e) = unsafe { object.SetPrivateDataInterface(&KEY, &unknown) } {
        // `unknown` goes here and takes the bytes out again.
        if UNTAGGED.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::warn!(error = %e, pool = pool.name(), bytes, "memory account: a host object takes no private data and is not counted (said once; counted)");
        }
    }
}

/// A counted object's pool, place and bytes: private data of the object, a
/// minimal COM object (its first field the table of `IUnknown`'s three
/// methods) whose last release takes the bytes out.
#[repr(C)]
struct Tag {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: Pool,
    place: Place,
    bytes: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Tag::query, add_ref: Tag::add_ref, release: Tag::release };

/// The key of a [`Tag`] in an object's private data.
const KEY: GUID = GUID::from_u128(0x2b7e_41c9_d305_4a86_b1f2_6c0e_93a5_d71b);

impl Tag {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Tag`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Tag::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Tag`.
        unsafe { &*this.cast::<Tag>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Tag`.
        let left = unsafe { &*this.cast::<Tag>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `tag`.
            let tag = unsafe { Box::from_raw(this.cast::<Tag>()) };
            sub(tag.pool as usize, tag.place as usize, tag.bytes);
        }
        left
    }
}

/// The account as it stands.
pub(crate) struct Account {
    /// Bytes by pool and place.
    pub(crate) pools: [[u64; 2]; N],
    /// The free space of the layer's heaps by place, and of it what is in
    /// the streamed textures' heaps (on the card).
    pub(crate) free: [u64; 2],
    pub(crate) streamed_free: u64,
}

impl Account {
    /// What the layer took at `place`: its pools and its heaps' free space.
    pub(crate) fn total(&self, place: Place) -> u64 {
        self.pools.iter().map(|p| p[place as usize]).sum::<u64>() + self.free[place as usize]
    }

    /// The pools at `place` with bytes, largest first.
    pub(crate) fn largest(&self, place: Place) -> Vec<(Pool, u64)> {
        let mut pools: Vec<(Pool, u64)> =
            POOLS.iter().map(|&p| (p, self.pools[p as usize][place as usize])).filter(|&(_, b)| b > 0).collect();
        pools.sort_by_key(|&(_, b)| std::cmp::Reverse(b));
        pools
    }
}

/// Reads the account: atomics, and D3D12 Memory Allocator's own counts
/// (`crate::texheap::bytes`, under the allocator's budget lock, which it
/// writes only when it asks the system for the budget; no lock of the
/// layer's).
pub(crate) fn now() -> Account {
    let mut pools = [[0u64; 2]; N];
    for (p, bytes) in pools.iter_mut().zip(&BYTES) {
        *p = [0, 1].map(|i| bytes[i].load(Ordering::Relaxed));
    }
    let free_of = |i: usize| HEAPS[i].load(Ordering::Relaxed).saturating_sub(IN_HEAPS[i].load(Ordering::Relaxed));
    let mut free = [free_of(0), free_of(1)];
    let [heaps, taken] = crate::texheap::bytes().unwrap_or_default();
    let streamed_free = heaps.saturating_sub(taken);
    pools[Pool::Streamed as usize][Place::Card as usize] += taken;
    free[Place::Card as usize] += streamed_free;
    Account { pools, free, streamed_free }
}

/// The title's write-combined heap's allocator object, 0 until named
/// ([`title_wc_heap`]).
static TITLE_WC_HEAP: AtomicU64 = AtomicU64::new(0);

/// Names the title's write-combined heap's allocator (the object's address;
/// `xiaohu_game::hooks::Capacities::wc_heap_allocator`), for the line's
/// reading of how full that heap is: the title stops at a break when an
/// allocation finds no room in it.
pub fn title_wc_heap(allocator: usize) {
    TITLE_WC_HEAP.store(allocator as u64, Ordering::Relaxed);
}

/// The title's write-combined heap as its allocator counts it: bytes
/// handed out, the heap's size, and the largest allocation made so far.
/// Zeros before the title made the heap.
pub(crate) fn title_wc_heap_use() -> Option<[u64; 3]> {
    let allocator = TITLE_WC_HEAP.load(Ordering::Relaxed) as usize;
    if allocator == 0 {
        return None;
    }
    // SAFETY: a static object of the title's image, named by the build's
    // table; three aligned u64 fields the title writes under its own lock,
    // read here as figures for a log line.
    Some([88, 48, 128].map(|at| unsafe { ((allocator + at) as *const u64).read_volatile() }))
}

/// How often the detailed debug line is written.
const EVERY: Duration = Duration::from_secs(30);
/// Minimum interval between VRAM budget breach warnings while the overage stays
/// roughly the same, after the run's first [`WARN_FIRST`].
const WARN_EVERY: Duration = Duration::from_secs(60);
/// The run's first warnings come every [`WARN_FIRST_EVERY`]: the run report
/// (`scripts/report.ps1`, `$run.Budget`) counts the seconds that have one, and
/// gives its advice about the card's memory from 5 on.
const WARN_FIRST: u64 = 5;
const WARN_FIRST_EVERY: Duration = Duration::from_secs(5);
/// Overage growth (bytes) above the last warned excess that fires an immediate
/// repeat warning before [`WARN_EVERY`] elapses.
const WARN_GROW_BYTES: u64 = 128 << 20;
/// Minimum interval between automatic high-memory INFO breakdown lines.
const HIGH_INFO_EVERY: Duration = Duration::from_secs(60);

/// When the line was last written, in milliseconds from [`START`]; whether
/// the card's use was above its budget at the last look.
static START: OnceLock<Instant> = OnceLock::new();
static WRITTEN: AtomicU64 = AtomicU64::new(0);
static WARNED: AtomicU64 = AtomicU64::new(0);
static WARNED_OVER_BYTES: AtomicU64 = AtomicU64::new(0);
/// Over-budget warnings written since the start.
static WARNINGS: AtomicU64 = AtomicU64::new(0);
static HIGH_INFO_WRITTEN: AtomicU64 = AtomicU64::new(0);
static BUDGET_OVER: AtomicBool = AtomicBool::new(false);
static PASS_UNSAID: AtomicBool = AtomicBool::new(false);
static OVER: AtomicBool = AtomicBool::new(false);

/// Pure trigger for the over-budget `WARN` line in [`second`]:
/// - Fires at once the first time `over_bytes > 0` (`last_warn_ms == 0`).
/// - Then fires at most once per [`WARN_EVERY`] (60 s; [`WARN_FIRST_EVERY`]
///   until the run has written [`WARN_FIRST`]) while overage stays near the
///   same level (ignoring brief boundary dips).
/// - Fires at once again whenever `over_bytes` grows by at least
///   [`WARN_GROW_BYTES`] above `last_warn_over_bytes`.
fn should_warn_over_budget(
    over_bytes: u64,
    now_ms: u64,
    last_warn_ms: u64,
    last_warn_over_bytes: u64,
    warnings: u64,
) -> bool {
    if over_bytes == 0 {
        return false;
    }
    if last_warn_ms == 0 {
        return true;
    }
    let every = if warnings < WARN_FIRST { WARN_FIRST_EVERY } else { WARN_EVERY };
    if now_ms.saturating_sub(last_warn_ms) >= every.as_millis() as u64 {
        return true;
    }
    over_bytes >= last_warn_over_bytes.saturating_add(WARN_GROW_BYTES)
}

/// Why the automatic high-memory INFO breakdown fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HighMemReason {
    PassedBudget,
    PassedReal90,
    PassedBoth,
}

impl HighMemReason {
    fn tag(self, passed: bool) -> &'static str {
        match self {
            Self::PassedBudget if !passed => ", while the card is over its budget",
            Self::PassedBoth if !passed => ", while the card is over its budget and above 90% of its real memory",
            Self::PassedBudget => ", as the card's use passes its budget",
            Self::PassedReal90 => ", as the card's use passes 90% of the card's real memory",
            Self::PassedBoth => ", as the card's use passes its budget and 90% of the card's real memory",
        }
    }
}

/// Pure trigger for the rate-limited INFO memory breakdown (at most once per
/// [`HIGH_INFO_EVERY`]): fires when `own_used` passes `own_budget` or passes
/// 90% of the card's dedicated physical memory (`real_bytes`).
fn high_mem_trigger(
    own_used: u64,
    own_budget: u64,
    real_bytes: u64,
    now_ms: u64,
    last_written_ms: u64,
) -> Option<HighMemReason> {
    let over_budget = own_budget > 0 && own_used > own_budget;
    let over_real90 = real_bytes > 0 && u128::from(own_used) * 10 >= u128::from(real_bytes) * 9;
    let reason = match (over_budget, over_real90) {
        (true, true) => HighMemReason::PassedBoth,
        (true, false) => HighMemReason::PassedBudget,
        (false, true) => HighMemReason::PassedReal90,
        (false, false) => return None,
    };
    if last_written_ms != 0
        && now_ms.saturating_sub(last_written_ms) < (if over_budget { EVERY } else { HIGH_INFO_EVERY }).as_millis() as u64
    {
        return None;
    }
    Some(reason)
}

fn cached_adapter_memory(host: &crate::host::Host) -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    if let Some(&b) = BYTES.get() {
        return b;
    }
    let b = host.adapter_memory();
    if b > 0 {
        let _ = BYTES.set(b);
    }
    b
}

/// Opt-in (`XIAOHU_HOSTMEM_LOG=1`, alias `VICTORY_HOSTMEM_LOG`, `XIAOHU_` wins):
/// write the periodic per-pool VRAM/RAM breakdown line at `INFO` level every 30 s
/// even while VRAM is under budget in release builds.
fn log_at_info_in(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    xiaohu_core::switch::on_either_in(
        "XIAOHU_HOSTMEM_LOG",
        primary,
        "VICTORY_HOSTMEM_LOG",
        alias,
    )
}

fn log_at_info() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = log_at_info_in(
            std::env::var_os("XIAOHU_HOSTMEM_LOG").as_deref(),
            std::env::var_os("VICTORY_HOSTMEM_LOG").as_deref(),
        );
        tracing::info!(
            enabled,
            "hostmem periodic INFO breakdown (XIAOHU_HOSTMEM_LOG)"
        );
        enabled
    })
}

/// Once a second (the frame line's): always checks for VRAM budget overflow
/// (logging rate-limited `WARN` lines), logs ONE rate-limited `INFO` breakdown
/// (every 30 s over budget or every minute above 90% real memory) whenever the card's own memory in use passes its
/// budget or 90% of the card's real memory, and writes the periodic breakdown
/// every [`EVERY`] when `DEBUG` logging or `XIAOHU_HOSTMEM_LOG=1` is enabled.
pub(crate) fn second() {
    let start = *START.get_or_init(Instant::now);
    let now = (start.elapsed().as_millis() as u64).max(1);
    let host = crate::host::host_if_initialized();
    let groups = || host.and_then(|h| h.video_memory_groups());
    let figures = crate::cardmem::figures();
    let real_bytes = host.map_or(0, cached_adapter_memory);
    let over_bytes = figures
        .filter(|f| f.system > 0)
        .map_or(0, |f| f.used.saturating_sub(f.system));
    let over = over_bytes > 0;
    let was_over = OVER.swap(over, Ordering::Relaxed);
    let passed = over && !was_over;
    if should_warn_over_budget(
        over_bytes,
        now,
        WARNED.load(Ordering::Relaxed),
        WARNED_OVER_BYTES.load(Ordering::Relaxed),
        WARNINGS.load(Ordering::Relaxed),
    ) && let Some([own, shared]) = groups()
    {
        WARNED.store(now.max(1), Ordering::Relaxed);
        WARNED_OVER_BYTES.store(over_bytes, Ordering::Relaxed);
        WARNINGS.fetch_add(1, Ordering::Relaxed);
        let mb = |b: u64| b >> 20;
        tracing::warn!(
            "video memory: the card's own memory in use {} of a budget of {} MB ({} MB past its budget; \
             shared in use {} of {} MB)",
            mb(own[1]),
            mb(own[0]),
            mb(own[1].saturating_sub(own[0])),
            mb(shared[1]),
            mb(shared[0]),
        );
    }
    let budget_over = figures.is_some_and(|f| f.budget > 0 && f.used > f.budget);
    if !BUDGET_OVER.swap(budget_over, Ordering::Relaxed) && budget_over {
        PASS_UNSAID.store(true, Ordering::Relaxed);
    }
    if let Some(f) = figures {
        if let Some(reason) = high_mem_trigger(
            f.used,
            f.budget,
            real_bytes,
            now,
            HIGH_INFO_WRITTEN.load(Ordering::Relaxed),
        ) {
            HIGH_INFO_WRITTEN.store(now.max(1), Ordering::Relaxed);
            WRITTEN.store(now, Ordering::Relaxed);
            line(groups(), take_pass(budget_over, &PASS_UNSAID), Some(reason), true);
            return;
        }
    }
    let at_info = log_at_info() || budget_over;
    if !wanted(passed, at_info || tracing::enabled!(tracing::Level::DEBUG), now, WRITTEN.load(Ordering::Relaxed)) {
        return;
    }
    WRITTEN.store(now, Ordering::Relaxed);
    line(groups(), take_pass(budget_over, &PASS_UNSAID), None, at_info || passed);
}

/// Whether [`second`] writes the line (`now` and `written`, the last
/// line's time, in milliseconds; `written` 0 for none yet): with debug on,
/// [`EVERY`] after the last; when the card's use has just passed its
/// budget, at once, but not again within [`EVERY`] of the last line, so
/// that a use going back and forth over the budget gives a line every
/// [`EVERY`] at most.
fn wanted(passed: bool, debug: bool, now: u64, written: u64) -> bool {
    let due = written == 0 || now >= written + EVERY.as_millis() as u64;
    (passed || debug) && due
}

/// Whether the line written now says the use passed the budget: a pass
/// not said yet (`unsaid`), while the use is still over it. Any line
/// clears the pass: one that use went back under before a line was due
/// is not said on a line under the budget, and a new pass sets it again.
fn take_pass(over: bool, unsaid: &AtomicBool) -> bool {
    let pending = unsaid.swap(false, Ordering::Relaxed);
    over && pending
}

/// The account's line. The kept mip textures' bytes in it are read under
/// the mip handles' lock (`crate::mips::kept_bytes`): once a line, not by
/// the panel.
fn line(groups: Option<[[u64; 4]; 2]>, passed: bool, reason: Option<HighMemReason>, at_info: bool) {
    let mb = |b: u64| b >> 20;
    let a = now();
    let kept = crate::mips::kept_bytes();
    let (alias_pools, alias_heaps, alias_bytes) = crate::poolheap::alive();
    let retired_slots = if alias_pools > 1 {
        let active = crate::poolheap::active_pool_ids();
        crate::descriptor::count_retired_pool_slots(&active)
    } else {
        0
    };
    let list = |place: Place| {
        a.largest(place)
            .iter()
            .map(|&(p, b)| {
                if p == Pool::Streamed {
                    format!("{} {} (kept mip textures {})", p.name(), mb(b), mb(kept))
                } else {
                    format!("{} {}", p.name(), mb(b))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let card = a.total(Place::Card);
    let system = groups.map_or_else(
        || "the system reports no figures".to_owned(),
        |[own, shared]| {
            format!(
                "the system's count: the card's own memory in use {} of a budget of {}, the PC's shared with the card in \
                 use {} of {}; on the card and in no pool (the runtime's and the driver's, DLSS's, the swap chain, \
                 pipelines, descriptor heaps): {}",
                mb(own[1]),
                mb(own[0]),
                mb(shared[1]),
                mb(shared[0]),
                (own[1] as i64 - card as i64) / (1 << 20)
            )
        },
    );
    let alias_summary = if retired_slots > 0 {
        format!(
            "; alias pools alive: {alias_pools} ({} MB in {alias_heaps} heap(s), {retired_slots} kept descriptor slots in retired pools)",
            mb(alias_bytes)
        )
    } else {
        format!(
            "; alias pools alive: {alias_pools} ({} MB in {alias_heaps} heap(s))",
            mb(alias_bytes)
        )
    };
    let why = match reason {
        Some(r) => r.tag(passed),
        None if passed => ", as the card's use passes its budget",
        None => "",
    };
    let msg = continued(&format!(
        "the layer's memory on the host device, MB{why}: on the card {}: {}; free in the layer's heaps there {} (of it in the \
         streamed textures' heaps {}); in the PC's memory {}: {}; free in the layer's heaps there {}; {system}{alias_summary}{}{}{}",
        mb(card),
        list(Place::Card),
        mb(a.free[0]),
        mb(a.streamed_free),
        mb(a.total(Place::Pc)),
        list(Place::Pc),
        mb(a.free[1]),
        match title_wc_heap_use() {
            Some([used, size, largest]) if size > 0 => format!(
                "; the title's write-combined heap: {} of {} handed out, its largest allocation {}{}",
                mb(used),
                mb(size),
                mb(largest),
                match crate::wcdemand::figures() {
                    Some((
                        [now, most, outside, refused],
                        [commits, commit_ms, decommits, decommit_ms],
                    )) => format!(
                        ", live-range eager-commit credit {} (peak {}); shared pages can be credited once per overlapping \
                         allocation, {outside} pages committed for an access outside an allocation, {refused} \
                         commits refused, {commits:.1} commits ({commit_ms:.3} ms) and \
                         {decommits:.1} decommits ({decommit_ms:.3} ms) a frame",
                        mb(now),
                        mb(most)
                    ),
                    None => ", committed whole".to_owned(),
                }
            ),
            _ => String::new(),
        },
        match UNTAGGED.load(Ordering::Relaxed) {
            0 => String::new(),
            n => format!("; {n} objects not counted (they took no private data)"),
        },
        crate::cardmem::line(&a, kept)
    ));
    if at_info {
        tracing::info!("{msg}");
    } else {
        tracing::debug!("{msg}");
    }
}

/// The longest line of a report ([`continued`]), as the logging rule has
/// it (`xiaohu_core::logging`).
const MOST: usize = 200;

/// `text` laid out as the logging rule wants a long report: its first
/// `; `-separated part on the first line, every further part on a line of
/// its own indented two spaces, and a part that would pass [`MOST`]
/// continued, after the `, ` where it would, on a further indented line.
fn continued(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 32);
    for (i, part) in text.split("; ").enumerate() {
        let mut width = 0;
        if i > 0 {
            out.push_str(";\n  ");
            width = 2;
        }
        for (j, piece) in part.split(", ").enumerate() {
            // The `, ` before the piece and the `,` a later break leaves.
            if j > 0 && width + 3 + piece.len() > MOST {
                out.push_str(",\n  ");
                width = 2;
            } else if j > 0 {
                out.push_str(", ");
                width += 2;
            }
            out.push_str(piece);
            width += piece.len();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn over_budget_warn_fires_once_at_first_then_every_minute_or_on_large_growth() {
        // Under budget -> never warns.
        assert!(!should_warn_over_budget(0, 10_000, 0, 0, 0));

        // First time over budget -> warns at once.
        assert!(should_warn_over_budget(10 * MIB, 10_000, 0, 0, 0));

        // The run's first five come every 5 s, so that the run report still
        // tells of a run that was past its budget for half a minute.
        for warnings in 1..WARN_FIRST {
            assert!(!should_warn_over_budget(10 * MIB, 14_999, 10_000, 10 * MIB, warnings));
            assert!(should_warn_over_budget(10 * MIB, 15_000, 10_000, 10 * MIB, warnings));
        }
        let said = WARN_FIRST;

        // Hovering near the same overage (10..32 MB, or < +128 MB growth) stays
        // silent for a full minute (unlike the old 5 s interval).
        assert!(!should_warn_over_budget(10 * MIB, 15_000, 10_000, 10 * MIB, said));
        assert!(!should_warn_over_budget(32 * MIB, 40_000, 10_000, 10 * MIB, said));
        assert!(!should_warn_over_budget(
            10 * MIB + WARN_GROW_BYTES - 1,
            69_999,
            10_000,
            10 * MIB,
            said
        ));

        // After 60 s at the same overage -> warns again.
        assert!(should_warn_over_budget(10 * MIB, 70_000, 10_000, 10 * MIB, said));

        // Growing by at least WARN_GROW_BYTES (128 MB) -> warns at once before 60 s.
        assert!(should_warn_over_budget(
            10 * MIB + WARN_GROW_BYTES,
            15_000,
            10_000,
            10 * MIB,
            said
        ));
        // Staying near the new plateau waits for 60 s or another +128 MB jump.
        let new_base = 10 * MIB + WARN_GROW_BYTES;
        assert!(!should_warn_over_budget(
            new_base + 32 * MIB,
            25_000,
            15_000,
            new_base,
            said
        ));
        assert!(should_warn_over_budget(
            new_base + WARN_GROW_BYTES,
            25_000,
            15_000,
            new_base,
            said
        ));
    }

    #[test]
    fn high_mem_trigger_fires_on_budget_or_90pct_real_and_rate_limits_to_one_minute() {
        let budget = 11_242 * MIB;
        let real = 12_010 * MIB;

        // Well below both thresholds -> does not fire.
        assert_eq!(high_mem_trigger(7_000 * MIB, budget, real, 10_000, 0), None);
        // Just below 90% of real (10,809 MB) and below budget -> does not fire.
        assert_eq!(high_mem_trigger(10_808 * MIB, budget, real, 10_000, 0), None);

        // At/above 90% of real memory (10,809 MB) while still under budget -> fires PassedReal90.
        assert_eq!(
            high_mem_trigger(10_809 * MIB, budget, real, 10_000, 0),
            Some(HighMemReason::PassedReal90)
        );
        // Rate-limited within 60 seconds.
        assert_eq!(high_mem_trigger(10_900 * MIB, budget, real, 69_999, 10_000), None);
        // Fires again after 60 seconds.
        assert_eq!(
            high_mem_trigger(10_900 * MIB, budget, real, 70_000, 10_000),
            Some(HighMemReason::PassedReal90)
        );

        // Over budget (e.g. capped budget 8,000 MB) while under 90% real -> fires PassedBudget.
        assert_eq!(
            high_mem_trigger(8_001 * MIB, 8_000 * MIB, real, 10_000, 0),
            Some(HighMemReason::PassedBudget)
        );

        assert_eq!(high_mem_trigger(8_001 * MIB, 8_000 * MIB, real, 39_999, 10_000), None);
        assert_eq!(high_mem_trigger(8_001 * MIB, 8_000 * MIB, real, 40_000, 10_000), Some(HighMemReason::PassedBudget));

        // Over both budget and 90% real -> fires PassedBoth.
        assert_eq!(
            high_mem_trigger(11_500 * MIB, budget, real, 10_000, 0),
            Some(HighMemReason::PassedBoth)
        );

        // Zero budget / zero real -> never fires spuriously.
        assert_eq!(high_mem_trigger(10_000 * MIB, 0, 0, 10_000, 0), None);
    }
    const E: u64 = EVERY.as_millis() as u64;

    #[test]
    fn passing_the_budget_is_written_without_debug() {
        assert!(wanted(true, false, 5_000, 0));
        assert!(wanted(true, false, 100_000, 100_000 - E));
    }

    #[test]
    fn without_debug_or_a_pass_nothing_is_written() {
        assert!(!wanted(false, false, 100_000, 0));
        assert!(!wanted(false, false, 100_000, 1));
    }

    #[test]
    fn debug_writes_every_interval() {
        assert!(wanted(false, true, 1_000, 0));
        assert!(!wanted(false, true, 1_000 + E - 1, 1_000));
        assert!(wanted(false, true, 1_000 + E, 1_000));
    }

    #[test]
    fn a_use_going_back_and_forth_over_the_budget_is_written_once_an_interval() {
        assert!(wanted(true, false, 10_000, 0));
        assert!(!wanted(true, false, 12_000, 10_000));
        assert!(wanted(true, false, 10_000 + E, 10_000));
    }
    #[test]
    fn a_pass_the_use_went_back_under_from_is_not_said_under_the_budget() {
        // Over at 10 s inside the window (no line due), under again by the
        // next debug line: that line is under the budget and says no pass.
        let unsaid = AtomicBool::new(true);
        assert!(!take_pass(false, &unsaid));
        // Nor does a later line over the budget without a new pass.
        assert!(!take_pass(true, &unsaid));
    }

    #[test]
    fn the_first_line_over_the_budget_after_a_pass_says_it_once() {
        let unsaid = AtomicBool::new(true);
        assert!(take_pass(true, &unsaid));
        assert!(!take_pass(true, &unsaid));
    }

    #[test]
    fn a_long_report_continues_on_indented_lines_none_past_the_most() {
        let pools = (0..40).map(|i| format!("pool number {i} {}", i * 37)).collect::<Vec<_>>().join(", ");
        let text = format!("the layer's memory, MB: on the card 9000: {pools}; free there 12; the system's count: 3 of 4");
        let laid = continued(&text);
        let lines = laid.lines().collect::<Vec<_>>();
        assert!(lines.len() > 3);
        assert!(lines.iter().all(|l| l.len() <= MOST), "{laid}");
        assert!(lines[1..].iter().all(|l| l.starts_with("  ") && !l.starts_with("   ")));
        assert!(lines.iter().any(|l| l == &"  free there 12;"));
        let back = laid.replace(";\n  ", "; ").replace(",\n  ", ", ");
        assert_eq!(back, text);
    }

    #[test]
    fn a_short_report_stays_on_one_line_per_part() {
        assert_eq!(continued("memory: a 1, b 2"), "memory: a 1, b 2");
        assert_eq!(continued("memory: a 1; b 2"), "memory: a 1;\n  b 2");
    }

    #[test]
    fn hostmem_log_switch_defaults_off_and_primary_beats_alias() {
        use std::ffi::OsStr;
        assert!(!log_at_info_in(None, None));
        assert!(log_at_info_in(Some(OsStr::new("1")), None));
        assert!(log_at_info_in(None, Some(OsStr::new("1"))));
        assert!(!log_at_info_in(
            Some(OsStr::new("0")),
            Some(OsStr::new("1"))
        ));
        assert!(log_at_info_in(
            Some(OsStr::new("1")),
            Some(OsStr::new("0"))
        ));
        assert!(log_at_info_in(
            Some(OsStr::new("")),
            Some(OsStr::new("on"))
        ));
    }
}
