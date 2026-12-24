//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: fixed-size heaps
//! in three pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Device, ID3D12Heap, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn xiaohu_d3d12ma_create(
        device: *mut c_void,
        adapter: *mut c_void,
        block: u64,
        prioritize: i32,
        track_streamed_heaps: i32,
        heaps: *mut *mut c_void,
    ) -> HRESULT;
    fn xiaohu_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn xiaohu_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn xiaohu_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64, spare: *mut u64);
    fn xiaohu_d3d12ma_empty_bytes(heaps: *mut c_void) -> u64;
    fn xiaohu_d3d12ma_oldest_empty_ms(heaps: *mut c_void) -> u64;
    fn xiaohu_d3d12ma_keep_empty(heaps: *mut c_void, max_bytes: u64, min_age_ms: u64);
    fn xiaohu_d3d12ma_set_keep_empty(heaps: *mut c_void, keep: i32);
    fn xiaohu_d3d12ma_set_fit(heaps: *mut c_void, fit: i32);
    fn xiaohu_d3d12ma_pregrow(heaps: *mut c_void, pool_index: i32, grew: *mut i32) -> HRESULT;
    fn xiaohu_d3d12ma_tracked(heaps: *mut c_void, rows: *mut [u64; 3], cap: u32) -> u32;
    fn xiaohu_d3d12ma_mark(heaps: *mut c_void, heap: u64, most_live: u64, cold_ms: u64, raise: i32) -> i32;
    fn xiaohu_d3d12ma_restore_demoted_heaps(heaps: *mut c_void, out: *mut *mut c_void, cap: u32) -> u32;
    fn xiaohu_d3d12ma_location(texture: *mut c_void, heap: *mut u64, bytes: *mut u64) -> *mut c_void;
    fn xiaohu_d3d12ma_leaving(piece: *mut c_void) -> i32;
    fn xiaohu_d3d12ma_state(heaps: *mut c_void, state: *mut u64);
    fn xiaohu_d3d12ma_sparse(
        heaps: *mut c_void,
        pool: u32,
        revision: u64,
        most: u64,
        pairs: *mut u64,
        capacity: u64,
        count: *mut u64,
    ) -> i32;
    fn xiaohu_d3d12ma_drain(heaps: *mut c_void, pool: u32, heap: u64, taken: u64) -> i32;
}

/// The size of a heap of the pools' on a card of 10 GiB or more: textures of
/// up to this are cut from such heaps (the allocator's own default size for
/// its heaps).
pub(crate) const BLOCK: u64 = 64 << 20;
/// The size of a heap on a smaller card. A heap goes back only when it is
/// empty, and the title's streamed textures come and go in pieces of a few
/// megabytes: on a 6 GB card in a drive, 20 heaps of 64 MB held 506 MB of
/// textures and 773 MB of free space, with the card past its budget by
/// 820 MB. Half the size leaves half as much stranded in a heap with one
/// texture left, and lets a heap empty twice as soon.
pub(crate) const SMALL_CARD_BLOCK: u64 = 32 << 20;
/// Cards under this have heaps of [`SMALL_CARD_BLOCK`].
const SMALL_CARD: u64 = 10 << 30;

/// The heap size for a card of `dedicated` bytes of its own memory (0:
/// unknown, the default).
pub(crate) fn block_for(dedicated: u64) -> u64 {
    if dedicated != 0 && dedicated < SMALL_CARD { SMALL_CARD_BLOCK } else { BLOCK }
}

/// `XIAOHU_TEXHEAP_MB=<MiB>` (alias `VICTORY_TEXHEAP_MB`): the heap size in
/// place of [`block_for`]'s, a power of two from 8 to 256. A smaller heap
/// strands less free space beside its last texture and is sooner empty, and
/// more heaps are made. A texture larger than a heap has one of its own.
fn asked_block(value: Option<&str>) -> Option<u64> {
    let mb: u64 = value?.trim().parse().ok()?;
    ((8..=256).contains(&mb) && mb.is_power_of_two()).then_some(mb << 20)
}

/// `XIAOHU_TEXHEAP_FIT=1` (alias `VICTORY_TEXHEAP_FIT`): a texture goes into
/// the smallest free space of the heaps that takes it.
fn asked_fit(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// The heap size chosen at the allocator's making ([`block_for`]).
static CHOSEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(BLOCK);

/// Whether the current run of failed makes has already been logged at
/// error level: retries log at debug instead, and a successful make resets
/// this so the next failure is loud again.
static MAKE_FAILURE_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The heap size of the pools now.
pub(crate) fn block() -> u64 {
    CHOSEN.load(std::sync::atomic::Ordering::Relaxed)
}

/// A mip's piece. The texture holds its own reference until GPU retirement.
pub(crate) struct Placement {
    piece: windows::core::IUnknown,
    heap: u64,
    bytes: u64,
}

impl Placement {
    /// A reference-counted test piece for drop tests only. Never pass it to the allocator.
    #[cfg(test)]
    pub(crate) fn test_piece(piece: windows::core::IUnknown) -> Self {
        Self::test_piece_at(piece, 0, 0)
    }

    /// [`Placement::test_piece`], said to lie in `heap` with `bytes`.
    #[cfg(test)]
    pub(crate) fn test_piece_at(piece: windows::core::IUnknown, heap: u64, bytes: u64) -> Self {
        Self { piece, heap, bytes }
    }

    /// Takes a reference to the private piece of a newly made mip.
    pub(crate) fn of(texture: &ID3D12Resource) -> Option<Self> {
        let (mut heap, mut bytes) = (0, 0);
        // SAFETY: the live placed texture owns PIECE. GetPrivateData adds a
        // reference for us, and the shim writes the heap id and allocation size.
        let piece = unsafe { xiaohu_d3d12ma_location(texture.as_raw(), &mut heap, &mut bytes) };
        if piece.is_null() {
            crate::cardmem::Refusal::Driver.record(1);
            return None;
        }
        // SAFETY: the shim returns one owned reference to an IUnknown allocation.
        Some(Self { piece: unsafe { windows::core::IUnknown::from_raw(piece) }, heap, bytes })
    }

    /// Numeric identity for matching a heap snapshot. Zero means unavailable.
    pub(crate) fn heap(&self) -> u64 {
        self.heap
    }

    /// Bytes occupied by this allocation in the pool's heap snapshot.
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Credits a pooled piece exactly until Free, including any lingering owners.
    pub(crate) fn leaving(&self) -> bool {
        // SAFETY: self owns the allocation returned by the shim. Lock order
        // is MIPS then block vector. The allocator never calls back into MIPS.
        unsafe { xiaohu_d3d12ma_leaving(self.piece.as_raw()) != 0 }
    }
}

/// A nonempty texture heap. Its id is compared only, never dereferenced.
#[derive(Clone, Copy)]
pub(crate) struct Block {
    /// Index in the allocator's fixed pool array.
    pub(crate) pool: usize,
    /// Identity of the live heap.
    pub(crate) heap: u64,
    /// Bytes occupied at this revision.
    pub(crate) taken: u64,
}

#[derive(Default)]
struct SparsePool {
    blocks: Vec<[u64; 2]>,
    revision: Option<u64>,
    last_sparse_most: u64,
}

impl SparsePool {
    fn refresh(&mut self, revision: u64, most: u64, scan: impl FnOnce(&mut Vec<[u64; 2]>) -> bool) -> bool {
        if self.revision == Some(revision) && self.last_sparse_most == most {
            return false;
        }
        self.last_sparse_most = most;
        self.revision = scan(&mut self.blocks).then_some(revision);
        if self.revision.is_none() {
            self.blocks.clear();
        }
        true
    }
}

/// The last sparse snapshot per D3D12MA pool, owned by the mip store.
#[derive(Default)]
pub(crate) struct Sparse {
    pools: [SparsePool; 3],
}

type PoolState = [[u64; 5]; 3];

fn pool_state(allocator: &Allocator) -> PoolState {
    let mut state = PoolState::default();
    // SAFETY: the allocator is live and state has five u64s for each of its three pools.
    unsafe { xiaohu_d3d12ma_state(allocator.raw, state.as_mut_ptr().cast()) };
    state
}

/// Pool bytes and effective use after pending returns. Dedicated heaps
/// have no reusable space. Each pool reports pending and occupied together,
/// so a piece cannot be both pending and free, even during retirement.
pub(crate) fn sweep_bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?;
    let mut totals = [0; 2];
    let size = block();
    for [_, pending, _, count, taken] in pool_state(allocator) {
        totals[0] += count.saturating_mul(size);
        totals[1] += sweep_taken(taken, pending);
    }
    Some(totals)
}

/// Use still owed by a pool after the pieces waiting for retirement return.
pub(crate) fn sweep_taken(taken: u64, pending: u64) -> u64 {
    taken.saturating_sub(pending)
}

impl Sparse {
    /// Reuse unchanged pools. Count whole blocks already draining against
    /// the device deficit, even though their pieces are still allocated.
    pub(crate) fn refresh(&mut self, most: u64) -> Option<(u64, bool)> {
        Some(self.refresh_in(ALLOCATOR.get()?, most, block()))
    }

    fn refresh_in(&mut self, allocator: &Allocator, most: u64, size: u64) -> (u64, bool) {
        let state = pool_state(allocator);
        let mut draining = 0;
        let mut changed = false;
        for i in [0, 2] {
            let [revision, _, marked, capacity, _] = state[i];
            draining += marked;
            changed |= self.pools[i].refresh(revision, most, |blocks| {
                let Ok(cap) = usize::try_from(capacity) else { return false };
                blocks.clear();
                if blocks.try_reserve(cap).is_err() {
                    return false;
                }
                blocks.resize(cap, [0; 2]);
                let mut count = 0;
                // SAFETY: two u64s per block, checked by the shim under the pool lock.
                let ok = unsafe {
                    xiaohu_d3d12ma_sparse(
                        allocator.raw, i as u32, revision, most, blocks.as_mut_ptr().cast(), capacity, &mut count,
                    )
                };
                blocks.truncate(usize::try_from(count).unwrap_or(cap));
                ok != 0
            });
        }
        (draining.saturating_mul(size), changed)
    }

    /// Nonempty heaps with their pool identities, excluding targets and drains.
    pub(crate) fn blocks(&self) -> impl Iterator<Item = Block> + '_ {
        self.pools.iter().enumerate().flat_map(|(pool, snapshot)| {
            snapshot.blocks.iter().map(move |&[heap, taken]| Block { pool, heap, taken })
        })
    }
}

/// Marks the block only if it still holds exactly the selected bytes.
pub(crate) fn drain(b: Block) -> bool {
    let Some(allocator) = ALLOCATOR.get() else { return false };
    // SAFETY: allocator lives for the run. The shim compares the id without dereferencing it.
    unsafe { xiaohu_d3d12ma_drain(allocator.raw, b.pool as u32, b.heap, b.taken) != 0 }
}

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator {
    raw: *mut c_void,
    block: u64,
}
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

/// The base rest after a failed allocator make. Repeated failures back off
/// exponentially, so a permanent failure cannot make the render thread
/// contend on the allocator mutex every second.
const RETRY_AFTER_MS: u64 = 1000;
/// Stop increasing the rest after one minute.
const MAX_RETRY_AFTER_MS: u64 = 60_000;

/// The delay after consecutive failed makes.
fn retry_delay_ms(failures: u32) -> u64 {
    let shift = failures.saturating_sub(1).min(6);
    RETRY_AFTER_MS
        .saturating_mul(1u64 << shift)
        .min(MAX_RETRY_AFTER_MS)
}

/// Whether a make may be tried at `now_ms`, the last failure at `last_fail_ms`
/// (0: never failed).
fn retry_due(last_fail_ms: u64, failures: u32, now_ms: u64) -> bool {
    last_fail_ms == 0 || now_ms.saturating_sub(last_fail_ms) >= retry_delay_ms(failures)
}

/// Owns the reservation while slow host calls run without the mutex.
/// Releases it even if allocator creation unwinds.
struct MakingGuard<'a>(&'a std::sync::Mutex<bool>);

impl Drop for MakingGuard<'_> {
    fn drop(&mut self) {
        let mut making = self.0.lock().unwrap_or_else(|error| error.into_inner());
        *making = false;
    }
}

/// The allocator cell: one make at a time; placements that find a make in
/// progress return `None` instead of waiting. Failed makes use an exponential
/// cooldown from one second to one minute.
struct AllocatorCell {
    allocator: OnceLock<Allocator>,
    making: std::sync::Mutex<bool>,
    last_fail_ms: AtomicU64,
    failures: std::sync::atomic::AtomicU32,
}

impl AllocatorCell {
    const fn new() -> Self {
        Self {
            allocator: OnceLock::new(),
            making: std::sync::Mutex::new(false),
            last_fail_ms: AtomicU64::new(0),
            failures: std::sync::atomic::AtomicU32::new(0),
        }
    }

    fn get(&self) -> Option<&Allocator> {
        self.allocator.get()
    }

    /// The allocator, if it is already made or can be made without blocking
    /// a placement on another thread's slow factory/device/allocator work.
    fn get_or_make(
        &self,
        now: impl Fn() -> u64,
        make: impl FnOnce() -> Option<Allocator>,
    ) -> Option<&Allocator> {
        if let Some(a) = self.get() {
            return Some(a);
        }
        let now_ms = now();
        if !retry_due(
            self.last_fail_ms.load(Ordering::Acquire),
            self.failures.load(Ordering::Relaxed),
            now_ms,
        ) {
            return None;
        }
        let mut making = match self.making.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return None,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
        };
        if *making {
            return None;
        }
        *making = true;
        drop(making);
        let _making = MakingGuard(&self.making);
        if let Some(a) = self.get() {
            return Some(a);
        }
        if !retry_due(
            self.last_fail_ms.load(Ordering::Acquire),
            self.failures.load(Ordering::Relaxed),
            now(),
        ) {
            return None;
        }
        match make() {
            Some(a) => {
                self.failures.store(0, Ordering::Relaxed);
                self.last_fail_ms.store(0, Ordering::Release);
                let _ = self.allocator.set(a);
                self.get()
            }
            None => {
                let _ = self.failures.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |failures| {
                    Some(failures.saturating_add(1))
                });
                self.last_fail_ms.store(now().max(1), Ordering::Release);
                None
            }
        }
    }
}

static ALLOCATOR: AllocatorCell = AllocatorCell::new();
static POOL_BYTES_SINCE_CHECK: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];
/// The most bytes of empty heaps a look found since the last line
/// ([`empty_bytes`], [`empty_since_line`]).
static EMPTY_MOST: AtomicU64 = AtomicU64::new(0);
/// The ceiling last said to [`keep_empty`].
static EMPTY_CEILING: AtomicU64 = AtomicU64::new(0);

/// Whether empty texture heaps stay mapped under `cardmem::spare_bytes`'s
/// ceiling instead of returning immediately on `BlockVector::Free`: on by
/// default on Intel adapters (`host::is_intel_vendor`), and opt-in on other
/// vendors via `XIAOHU_KEEP_EMPTY_TEX_HEAPS=1` (alias `VICTORY_KEEP_EMPTY_TEX_HEAPS=1`).
#[inline]
pub(crate) fn keep_empty_enabled() -> bool {
    crate::host::is_intel_vendor() || crate::perf_flags::keep_empty_tex_heaps()
}

#[inline]
fn pregrow_check_step(block_bytes: u64) -> u64 {
    (block_bytes / 4).max(4 << 20)
}

/// Opt-in `XIAOHU_SMALL_ALIGN_ARRAYS=1` (alias `VICTORY_SMALL_ALIGN_ARRAYS`,
/// default OFF): broaden 4 KiB placement probing in `d3d12ma/shim.cpp` beyond
/// the 128 KiB total-size cap to texture arrays and volumes whose mip-zero
/// slice/volume fits the small-alignment tile rule. Pieces > 128 KiB stay in
/// the regular non-target pool (`pool_for`) so they never fragment the small
/// pool.
fn small_align_arrays() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either(
            "XIAOHU_SMALL_ALIGN_ARRAYS",
            "VICTORY_SMALL_ALIGN_ARRAYS",
        );
        if on {
            tracing::info!("placed textures: small alignment for >128 KiB arrays/volumes (XIAOHU_SMALL_ALIGN_ARRAYS): on");
        }
        on
    })
}

/// C++ shim query for [`small_align_arrays`].
#[unsafe(no_mangle)]
extern "C" fn xiaohu_small_align_arrays() -> i32 {
    i32::from(small_align_arrays())
}

#[inline]
fn pool_index_for(how: u32, bytes: u64, is_target: bool) -> Option<usize> {
    if how & 3 == 2 {
        return None;
    }
    if how & 4 != 0 && bytes <= 128 << 10 {
        Some(2)
    } else if is_target {
        Some(1)
    } else {
        Some(0)
    }
}

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    let alloc = ALLOCATOR.get_or_make(crate::host::now_ms, || make_allocator(host))?;
    if crate::perf_flags::alloc_off_frame()
        || crate::perf_flags::buf_commit_pool()
        || crate::perf_flags::upload_heap_ahead()
    {
        static PREWARM_ONCE: std::sync::Once = std::sync::Once::new();
        PREWARM_ONCE.call_once(|| {
            crate::heaps::prewarm(&host.device, host.gpu_upload_supported());
            if crate::perf_flags::alloc_off_frame() && alloc.block >= BLOCK {
                crate::alloc_bg::enqueue_tex_pregrow(0);
                crate::alloc_bg::enqueue_tex_pregrow(2);
            }
        });
    }
    Some(alloc)
}

/// Whether the process-lifetime allocator has been published. False while a
/// make is in flight or the retry backoff is active.
pub(crate) fn allocator_ready() -> bool {
    ALLOCATOR.get().is_some()
}

fn make_allocator(host: &crate::host::Host) -> Option<Allocator> {
    // SAFETY: plain queries and object creation; the allocator
    // holds the device and the adapter it is given.
    let made = unsafe {
        (|| -> windows::core::Result<Allocator> {
            let adapter: IDXGIAdapter =
                CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                    .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
            let dedicated = crate::dxgi::cap_dedicated_bytes(
                adapter.GetDesc().map_or(0, |d| d.DedicatedVideoMemory as u64),
            );
            // XIAOHU_TEXHEAP_MB=<8..=256 power of two> overrides heap size;
            // otherwise XIAOHU_SMALL_TEXTURE_HEAPS=1 takes the small heaps on any card.
            let texheap_mb = std::env::var("XIAOHU_TEXHEAP_MB")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| {
                    std::env::var("VICTORY_TEXHEAP_MB")
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                });
            let block = asked_block(texheap_mb.as_deref()).unwrap_or_else(|| {
                if std::env::var("XIAOHU_SMALL_TEXTURE_HEAPS").as_deref() == Ok("1") {
                    SMALL_CARD_BLOCK
                } else {
                    block_for(dedicated)
                }
            });
            CHOSEN.store(block, std::sync::atomic::Ordering::Relaxed);
            let mut allocator = std::ptr::null_mut();
            let prioritize = std::env::var("XIAOHU_PLACED_TARGET_PRIORITY").as_deref() == Ok("1")
                && crate::residency::enabled();
            tracing::info!(prioritize, "placed textures: XIAOHU_PLACED_TARGET_PRIORITY");
            let track_streamed = crate::vram_governor::enabled();
            xiaohu_d3d12ma_create(
                host.device.as_raw(),
                adapter.as_raw(),
                block,
                i32::from(prioritize),
                i32::from(track_streamed),
                &mut allocator,
            )
            .ok()?;
            // Empty heaps are kept, and given back by the layer's ceiling, on Intel
            // adapters by default or when XIAOHU_KEEP_EMPTY_TEX_HEAPS=1 is set;
            // other hosts' pools give them back as the allocator does upstream.
            xiaohu_d3d12ma_set_keep_empty(allocator, i32::from(keep_empty_enabled()));
            let texheap_fit = std::env::var("XIAOHU_TEXHEAP_FIT")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| {
                    std::env::var("VICTORY_TEXHEAP_FIT")
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                });
            let fit = asked_fit(texheap_fit.as_deref());
            xiaohu_d3d12ma_set_fit(allocator, i32::from(fit));
            if fit {
                tracing::info!("placed textures: each goes into the smallest free space (XIAOHU_TEXHEAP_FIT)");
            }
            Ok(Allocator { raw: allocator, block })
        })()
    };
    match made {
        Ok(allocator) => {
            MAKE_FAILURE_LOGGED.store(false, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(
                small_texture_heaps = allocator.block == (32 << 20),
                "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                 layer's pools, a heap made while the card's budget allows",
                allocator.block >> 20
            );
            Some(allocator)
        }
        Err(e) => {
            if MAKE_FAILURE_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::debug!(error = %e, "placed textures: no allocator for their host textures: none is made");
            } else {
                tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
            }
            None
        }
    }
}

/// Ensures D3D12MA pool `pool_index` has a ready empty spare block on the
/// background allocation worker when VRAM headroom permits.
pub(crate) fn pregrow_pool_from_bg(pool_index: usize) -> bool {
    if pool_index >= 3 {
        return false;
    }
    let Some(allocator) = ALLOCATOR.get() else {
        return false;
    };
    if !crate::cardmem::may_grow(allocator.block)
        || !crate::alloc_bg::vram_headroom_allows(allocator.block)
    {
        return false;
    }
    let mut grew = 0i32;
    // SAFETY: allocator is live for the process; `pool_index < 3`; `grew` is valid.
    let hr = unsafe {
        let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::TexHeap);
        xiaohu_d3d12ma_pregrow(allocator.raw, pool_index as i32, &mut grew)
    };
    hr.is_ok() && grew != 0
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
// Out of line on purpose: see the note on inlining at `[profile.release]` in Cargo.toml.
#[inline(never)]
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    let grow = crate::cardmem::may_grow(block());
    let make = || {
        let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::TexHeap);
        let _trace = crate::slowtrace::Kind::Allocator.enter();
        // SAFETY: the allocator and the device are live; `desc` is a whole
        // description the caller holds; the out pointers are ours.
        unsafe {
            xiaohu_d3d12ma_texture(
                allocator.raw,
                host.device.as_raw(),
                desc,
                state.0,
                grow.into(),
                &mut texture,
                &mut bytes,
                &mut how,
                &mut saved,
            )
        }
        .ok()
    };
    // The most it may need is a whole new heap of the pool, or one of its own.
    let need = || {
        // SAFETY: a plain question about the caller's description.
        block().max(unsafe { host.device.GetResourceAllocationInfo(0, &[*desc]).SizeInBytes })
    };
    let made = crate::heaps::again_if_refused(need, make).map_or_else(|e| e.code(), |()| HRESULT(0));
    if made.is_err() || texture.is_null() {
        crate::cardmem::Refusal::Driver.record(1);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    match how & 3 {
        1 => crate::cardmem::Refusal::NoFit.record(1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        // Only pieces of 128 KiB or less go to the pool of small textures
        // (`shim.cpp` `pool_for`); a larger array on 4 KiB shares the other
        // textures' heaps, where the bytes it takes less are not a saving of
        // the small pool.
        if bytes <= 128 << 10 {
            crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
        }
    }
    if crate::perf_flags::alloc_off_frame() {
        // SAFETY: `desc` is a valid description pointer from the caller.
        let flags = unsafe { (*desc).Flags.0 };
        let is_target = (flags
            & (windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0
                | windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0))
            != 0;
        if let Some(pool_idx @ (0 | 2)) = pool_index_for(how, bytes, is_target) {
            let step = pregrow_check_step(allocator.block);
            let prev = POOL_BYTES_SINCE_CHECK[pool_idx]
                .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
            if prev.saturating_add(bytes) >= step {
                POOL_BYTES_SINCE_CHECK[pool_idx].store(0, std::sync::atomic::Ordering::Relaxed);
                crate::alloc_bg::enqueue_tex_pregrow(pool_idx);
            }
        }
    }
    crate::made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    Some(unsafe { ID3D12Resource::from_raw(texture) })
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { xiaohu_d3d12ma_bytes(allocator.raw, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The pools' heaps, their count and bytes, the bytes of all the
/// allocator's heaps (the rest are heaps of one texture), and how many of
/// the pools' heaps are empty and kept; `None` before the first texture. A
/// pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 4]> {
    let allocator = ALLOCATOR.get()?;
    let (mut count, mut pooled, mut spare, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        xiaohu_d3d12ma_blocks(allocator.raw, &mut count, &mut pooled, &mut spare);
        xiaohu_d3d12ma_bytes(allocator.raw, &mut all, &mut taken);
    }
    Some([count, pooled, all, spare])
}

/// The bytes of the pools' empty heaps together, 0 before the first
/// texture. A count the pools keep as heaps empty and fill, not a pass over
/// the heaps: said once a frame.
pub(crate) fn empty_bytes() -> u64 {
    let Some(allocator) = ALLOCATOR.get() else {
        return 0;
    };
    // SAFETY: the allocator is live for the run.
    let empty = unsafe { xiaohu_d3d12ma_empty_bytes(allocator.raw) };
    EMPTY_MOST.fetch_max(empty, Ordering::Relaxed);
    empty
}

/// Gives the pools' empty heaps back to the driver until they hold `most`
/// bytes or fewer together, the heap empty the longest first, whichever
/// pool holds it. The ceiling is `crate::cardmem::spare_bytes`'s, said once
/// a frame. The late reads that removed the device came 5.0 s and 5.4 s
/// after the texture went, so the heaps kept are the ones emptied last.
/// Under commit pressure the ceiling is the floor ([`empty_ceiling`]).
pub(crate) fn keep_empty(most: u64) {
    let pressure = crate::commit_pressure::current();
    EMPTY_CEILING.store(empty_ceiling(most, pressure), Ordering::Relaxed);
    let keep = keep_empty_enabled();
    let live = crate::commit_pressure::live_enabled();
    keep_empty_in(most, keep, pressure, live, |ceiling, min_age_ms| {
        if let Some(allocator) = ALLOCATOR.get() {
            // SAFETY: the allocator is live for the run.
            unsafe { xiaohu_d3d12ma_keep_empty(allocator.raw, ceiling, min_age_ms) };
        }
    });
}

fn keep_empty_in(
    most: u64,
    intel: bool,
    pressure: crate::commit_pressure::CommitPressure,
    live_pressure_trim: bool,
    apply: impl FnOnce(u64, u64),
) {
    // Keep non-Intel spares well past the 5.0 s and 5.4 s late reads recorded above (`keep_empty`).
    const MIN_EMPTY_AGE_MS: u64 = 10_000;
    if intel || (live_pressure_trim && pressure != crate::commit_pressure::CommitPressure::Normal) {
        apply(empty_ceiling(most, pressure), if intel { 0 } else { MIN_EMPTY_AGE_MS });
    }
}

/// The ceiling [`keep_empty`] holds the empty heaps under: `most` when the
/// system's commit `pressure` is normal (`crate::commit_pressure`); under
/// pressure no more than `crate::cardmem::SPARE_LEAST`, the floor the
/// ceiling has when the card's room is short, which keeps the heaps
/// emptied last for the title's late reads. Only heaps a pool keeps empty
/// are given back, and a heap is empty only once every texture cut from it
/// has gone, after the submissions that name it finished.
fn empty_ceiling(most: u64, pressure: crate::commit_pressure::CommitPressure) -> u64 {
    use crate::commit_pressure::CommitPressure;
    match pressure {
        CommitPressure::Normal => most,
        CommitPressure::Tight | CommitPressure::Critical => most.min(crate::cardmem::SPARE_LEAST),
    }
}

/// For the budget's line: the most bytes of empty heaps a look found since
/// the last line, the ceiling said last, and how long the heap empty the
/// longest has been empty, in ms; `None` before the first texture. A pass
/// over the heaps: for a line, not a frame.
pub(crate) fn empty_since_line() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?;
    // SAFETY: the allocator is live for the run.
    let oldest = unsafe { xiaohu_d3d12ma_oldest_empty_ms(allocator.raw) };
    Some([
        EMPTY_MOST.swap(0, Ordering::Relaxed),
        EMPTY_CEILING.load(Ordering::Relaxed),
        oldest,
    ])
}

/// A heap of streamed textures: its name, the textures alive in it, and
/// whether it is at low priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tracked {
    heap: u64,
    live: u64,
    demoted: bool,
}

/// Of `heaps`, those with nothing in them but kept textures no handle of the
/// title's shows (`unused`: how many by heap), to put at low priority, and
/// those at low priority in which something is shown again, to raise. A
/// texture that is not known to be unused counts as shown: one of another
/// kind, one just made, one dropped that the card is not done with.
fn cold_and_shown(
    heaps: &[Tracked],
    unused: &std::collections::HashMap<u64, u64>,
) -> (Vec<Tracked>, Vec<Tracked>) {
    let all_unused = |h: &&Tracked| h.live > 0 && unused.get(&h.heap).is_some_and(|&n| n >= h.live);
    (
        heaps.iter().filter(|h| !h.demoted && all_unused(h)).copied().collect(),
        heaps.iter().filter(|h| h.demoted && !all_unused(h)).copied().collect(),
    )
}

/// Puts up to `max_heaps` heaps of streamed textures at WDDM `Priority::Low`
/// that hold kept textures only, none shown and none placed for `cold_ms`
/// (`None`: no new one), so that Windows moves those out first; and raises
/// again those in which a texture is shown since ([`cold_and_shown`]). Never
/// touches the targets' heaps. How many were lowered and raised.
///
/// The heaps are read before the unused textures: a texture placed in between
/// is seen by [`xiaohu_d3d12ma_mark`], which asks for `cold_ms` again. That one
/// sets the priority too, under its lock and at once: queued
/// (`XIAOHU_ASYNC_PAGING`) it could come after a raise it was meant to precede.
pub(crate) fn review_cold_heaps(cold_ms: Option<u64>, max_heaps: usize) -> (usize, usize) {
    let Some(allocator) = ALLOCATOR.get().filter(|_| crate::residency::enabled()) else {
        return (0, 0);
    };
    let mut rows = vec![[0u64; 3]; 512];
    // SAFETY: `allocator.raw` is live for the process; `rows` has that many rows.
    let count = unsafe { xiaohu_d3d12ma_tracked(allocator.raw, rows.as_mut_ptr(), rows.len() as u32) } as usize;
    rows.truncate(count);
    let heaps: Vec<Tracked> =
        rows.iter().map(|&[heap, live, demoted]| Tracked { heap, live, demoted: demoted != 0 }).collect();
    if cold_ms.is_none() && heaps.iter().all(|h| !h.demoted) {
        return (0, 0);
    }
    let (cold, shown) = cold_and_shown(&heaps, &crate::mips::kept_by_heap());
    let mark = |h: &Tracked, cold_ms: u64, raise: bool| {
        // SAFETY: as above; the heap is a name, looked up under the shim's lock.
        unsafe { xiaohu_d3d12ma_mark(allocator.raw, h.heap, h.live, cold_ms, i32::from(raise)) != 0 }
    };
    let raised = shown.iter().filter(|h| mark(h, 0, true)).count();
    let lowered = cold_ms.map_or(0, |ms| cold.iter().filter(|h| mark(h, ms, false)).take(max_heaps).count());
    (lowered, raised)
}

#[cfg(test)]
mod cold_heaps_tests {
    use super::{Tracked, cold_and_shown};

    const fn heap(heap: u64, live: u64, demoted: bool) -> Tracked {
        Tracked { heap, live, demoted }
    }

    #[test]
    fn a_heap_with_one_texture_shown_is_left_alone() {
        let heaps = [heap(1, 3, false), heap(2, 3, false), heap(3, 5, false), heap(4, 0, false)];
        // Heap 1: all three unused. Heap 2: one of three is shown. Heap 3: none known.
        let unused = [(1, 3), (2, 2)].into();
        let (cold, shown) = cold_and_shown(&heaps, &unused);
        assert_eq!(cold, vec![heap(1, 3, false)]);
        assert!(shown.is_empty());
    }

    #[test]
    fn a_low_heap_is_raised_once_something_in_it_is_shown_again() {
        let heaps = [heap(1, 3, true), heap(2, 3, true), heap(3, 1, true)];
        let unused = [(1, 3), (2, 2)].into();
        let (cold, shown) = cold_and_shown(&heaps, &unused);
        assert!(cold.is_empty(), "it is low already");
        assert_eq!(shown, vec![heap(2, 3, true), heap(3, 1, true)]);
    }
}

/// Restores previously demoted non-target streamed-texture D3D12MA heaps back
/// to WDDM `Priority::Normal` once VRAM pressure has cleared.
pub(crate) fn restore_demoted_heaps(device: &ID3D12Device) -> usize {
    let Some(allocator) = ALLOCATOR.get() else {
        return 0;
    };
    let mut total = 0usize;
    for _ in 0..8 {
        let mut raw = [std::ptr::null_mut::<c_void>(); 64];
        // SAFETY: `allocator.raw` is live for the process; `raw` has length 64.
        let count = unsafe {
            xiaohu_d3d12ma_restore_demoted_heaps(allocator.raw, raw.as_mut_ptr(), raw.len() as u32)
        } as usize;
        for ptr in raw.into_iter().take(count.min(raw.len())) {
            if !ptr.is_null() {
                // SAFETY: `xiaohu_d3d12ma_restore_demoted_heaps` AddRef'd each returned `ID3D12Heap*`.
                let heap = unsafe { ID3D12Heap::from_raw(ptr) };
                crate::residency::set_heap(device, &heap, crate::residency::Priority::Normal);
                total += 1;
            }
        }
        if count < raw.len() {
            break;
        }
    }
    total
}

/// The C++ placement path uses the same eligibility check as Rust.
///
/// # Safety
/// A non-null pointer must reference a live, immutable descriptor for this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn xiaohu_mip0_fits_small(desc: *const D3D12_RESOURCE_DESC) -> i32 {
    if desc.is_null() {
        return 0;
    }
    // SAFETY: shim.cpp borrows the caller's descriptor for this synchronous call.
    mip0_fits_small(unsafe { &*desc })
}

pub(crate) fn mip0_fits_small(desc: &D3D12_RESOURCE_DESC) -> i32 {
    use windows::Win32::Graphics::Direct3D12::*;
    if desc.Alignment != 0
        || desc.SampleDesc.Count != 1
        || desc.Layout != D3D12_TEXTURE_LAYOUT_UNKNOWN
        || (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0
        // D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT: the driver chooses that alignment.
        || (desc.Flags & D3D12_RESOURCE_FLAGS(0x400)).0 != 0
        || desc.Width == 0
        || desc.Height == 0
        || desc.DepthOrArraySize == 0
    {
        return 0;
    }
    let format = desc.Format.0 as u32;
    // Single-plane DXGI formats only. Exclude packed pairs, video and
    // console-only formats even where the copy path knows their byte size.
    if !matches!(format, 1..=4 | 9..=18 | 23..=39 | 41..=43 | 48..=54 | 56..=65 | 67 | 70..=99 | 115) {
        return 0;
    }
    let Some((bytes, block)) = crate::resource::element(format) else { return 0 };
    // D3D12MA GetSmallAlignmentTileShape, in storage units (4x4 blocks
    // for BC). Array slices have independent mip0 tiles; only volume
    // textures contribute depth. 1D block-compressed formats and
    // non-unit 1D heights are not eligible.
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D && (block != 1 || desc.Height != 1) {
        return 0;
    }
    let (w, h, d) = match (desc.Dimension, bytes) {
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 1) => (4096, 1, 1),
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 2) => (2048, 1, 1),
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 4) => (1024, 1, 1),
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 8) => (512, 1, 1),
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 16) => (256, 1, 1),
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1) => (64, 64, 1),
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 2) => (64, 32, 1),
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 4) => (32, 32, 1),
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 8) => (32, 16, 1),
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 16) => (16, 16, 1),
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 1) => (16, 16, 16),
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 2) => (16, 16, 8),
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 4) => (16, 8, 8),
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 8) => (8, 8, 8),
        (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 16) => (8, 8, 4),
        _ => return 0,
    };
    let depth = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        u64::from(desc.DepthOrArraySize)
    } else {
        1
    };
    let tiles = desc
        .Width
        .div_ceil(w * block)
        .checked_mul(u64::from(desc.Height).div_ceil(h * block))
        .and_then(|xy| xy.checked_mul(depth.div_ceil(d)));
    i32::from(tiles.is_some_and(|count| count <= 16))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn small_cases() -> impl Iterator<Item = (D3D12_RESOURCE_DESC, bool)> {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let base = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 128,
            Height: 128,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let volume = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            Format: DXGI_FORMAT_R10G10B10A2_UNORM,
            Width: 32,
            Height: 32,
            DepthOrArraySize: 32,
            ..base
        };
        let one_d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE1D,
            Width: 4096,
            Height: 1,
            DepthOrArraySize: 2,
            Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
            ..base
        };
        let mut cases = vec![
            (base, true),
            (D3D12_RESOURCE_DESC { Width: 32, Height: 32, ..base }, true),
            (D3D12_RESOURCE_DESC { Width: 129, ..base }, false),
            (D3D12_RESOURCE_DESC { Width: 64, Height: 64, DepthOrArraySize: 2, ..base }, true),
            (D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..base }, true),
            (D3D12_RESOURCE_DESC { Width: 129, DepthOrArraySize: 2, ..base }, false),
            (volume, false),
            (D3D12_RESOURCE_DESC { DepthOrArraySize: 16, ..volume }, true),
            (one_d, true),
            (D3D12_RESOURCE_DESC { Width: 4097, ..one_d }, false),
        ];
        for (format, width) in [
            (DXGI_FORMAT_BC1_UNORM, 512),
            (DXGI_FORMAT_BC4_UNORM, 512),
            (DXGI_FORMAT_BC2_UNORM, 256),
            (DXGI_FORMAT_BC3_UNORM, 256),
            (DXGI_FORMAT_BC5_UNORM, 256),
            (DXGI_FORMAT_BC6H_UF16, 256),
            (DXGI_FORMAT_BC7_UNORM, 256),
        ] {
            // Four tile rows. One more block starts a fifth column.
            let bc = D3D12_RESOURCE_DESC { Format: format, Width: width, Height: 256, ..base };
            cases.push((bc, true));
            cases.push((D3D12_RESOURCE_DESC { Width: width + 4, ..bc }, false));
        }
        cases.into_iter()
    }

    #[test]
    fn small_alignment_counts_whole_tiles() {
        // SAFETY: null is explicitly supported by the shim entry point.
        assert_eq!(unsafe { xiaohu_mip0_fits_small(std::ptr::null()) }, 0);
        for (desc, accepted) in small_cases() {
            // SAFETY: the local descriptor remains live and immutable during the call.
            assert_eq!(unsafe { xiaohu_mip0_fits_small(&desc) } != 0, accepted, "{desc:?}");
            assert_eq!(mip0_fits_small(&desc) != 0, accepted, "{desc:?}");
        }
        let (mut desc, _) = small_cases().next().expect("RGBA control");
        desc.SampleDesc.Count = 4;
        assert_eq!(mip0_fits_small(&desc), 0);
        desc.SampleDesc.Count = 1;
        desc.Format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
        assert_eq!(mip0_fits_small(&desc), 0);
        {
            use windows::Win32::Graphics::Direct3D12::{
                D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE1D,
            };
            use windows::Win32::Graphics::Dxgi::Common::{
                DXGI_FORMAT_BC3_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
            };
            let valid_1d = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE1D,
                Width: 256,
                Height: 1,
                DepthOrArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                MipLevels: 1,
                ..Default::default()
            };
            assert_eq!(mip0_fits_small(&valid_1d), 1);
            let bc_1d = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_BC3_UNORM, ..valid_1d };
            assert_eq!(mip0_fits_small(&bc_1d), 0);
            // SAFETY: the local descriptor remains live and immutable during the call.
            assert_eq!(unsafe { xiaohu_mip0_fits_small(&bc_1d) }, 0);
            let bad_height_1d = D3D12_RESOURCE_DESC { Height: 2, ..valid_1d };
            assert_eq!(mip0_fits_small(&bad_height_1d), 0);
        }
    }

    fn dummy_allocator() -> Allocator {
        Allocator { raw: std::ptr::null_mut(), block: BLOCK }
    }

    #[test]
    fn sparse_pool_rescans_only_after_mutation_or_threshold_change() {
        let mut pool = SparsePool::default();
        let scans = Cell::new(0);
        for (revision, most, expected) in [(7, 500, 1), (7, 500, 1), (8, 500, 2), (8, 750, 3)] {
            pool.refresh(revision, most, |blocks| {
                scans.set(scans.get() + 1);
                blocks.clear();
                blocks.push([revision, 64]);
                true
            });
            assert_eq!(scans.get(), expected);
            assert_eq!(pool.blocks, [[revision, 64]]);
        }
        pool.refresh(9, 750, |_| false);
        assert!(pool.blocks.is_empty(), "a failed scan must not publish stale ids");
        pool.refresh(9, 750, |blocks| {
            blocks.push([19, 32]);
            true
        });
        assert_eq!(pool.blocks, [[19, 32]]);
    }

    #[test]
    fn a_failed_make_rests_before_the_next_try() {
        assert!(retry_due(0, 0, 0));
        assert!(!retry_due(100, 1, 1099));
        assert!(retry_due(100, 1, 1100));
        assert!(!retry_due(1100, 2, 3099));
        assert!(retry_due(1100, 2, 3100));
        assert_eq!(retry_delay_ms(1), 1000);
        assert_eq!(retry_delay_ms(2), 2000);
        assert_eq!(retry_delay_ms(3), 4000);
        assert_eq!(retry_delay_ms(7), MAX_RETRY_AFTER_MS);
        assert_eq!(retry_delay_ms(u32::MAX), MAX_RETRY_AFTER_MS);
    }

    #[test]
    fn a_failed_make_is_retried_after_the_rest_and_a_made_one_is_kept() {
        let cell = AllocatorCell::new();
        let tries = AtomicUsize::new(0);
        let now = Cell::new(10);
        let fail = || {
            tries.fetch_add(1, Ordering::Relaxed);
            None
        };
        assert!(cell.get_or_make(|| now.get(), fail).is_none());
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        // Still resting: no new try is made.
        now.set(500);
        assert!(
            cell.get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                None
            })
            .is_none()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        // Rested: tried again, and this make succeeds and is kept.
        now.set(1010);
        assert!(
            cell.get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                Some(dummy_allocator())
            })
            .is_some()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 2);
        now.set(2000);
        assert!(
            cell.get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                None
            })
            .is_some()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 2);
        assert!(cell.get().is_some());
    }

    /// A make that takes longer than the rest and then fails: the rest
    /// runs from the failure, so the next try waits a full
    /// [`RETRY_AFTER_MS`] past it, not past when the make started.
    #[test]
    fn a_slow_failed_make_rests_a_full_rest_from_its_failure() {
        let cell = AllocatorCell::new();
        let tries = AtomicUsize::new(0);
        let now = Cell::new(10);
        // The make starts at t=10 and fails at t=1510.
        assert!(
            cell.get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                now.set(now.get() + 1500);
                None
            })
            .is_none()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        // 490 ms after the failure (well past a rest from the start):
        // still resting, no new try is made.
        now.set(2000);
        assert!(
            cell.get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                Some(dummy_allocator())
            })
            .is_none()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        // 999 ms after the failure: still resting.
        now.set(2509);
        assert!(
            cell.get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                Some(dummy_allocator())
            })
            .is_none()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        // A full rest after the failure: tried again, and kept.
        now.set(2510);
        assert!(
            cell.get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                Some(dummy_allocator())
            })
            .is_some()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 2);
    }

    /// A failure at t=0 still rests: the stored stamp is `max(1)`, so it
    /// cannot read as "never failed" and retry every placement.
    #[test]
    fn a_failure_at_zero_rests_before_the_next_try() {
        let cell = AllocatorCell::new();
        let tries = AtomicUsize::new(0);
        let now = Cell::new(0);
        assert!(
            cell.get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                None
            })
            .is_none()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        // Not rested yet (the stamp is 1, so t=1000 is only 999 ms later):
        // no new try is made.
        now.set(1000);
        assert!(
            cell.get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                Some(dummy_allocator())
            })
            .is_none()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        // Rested: tried again, and this make succeeds.
        now.set(1001);
        assert!(
            cell.get_or_make(|| now.get(), || {
                tries.fetch_add(1, Ordering::Relaxed);
                Some(dummy_allocator())
            })
            .is_some()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 2);
    }

    /// Concurrent placements fall back while the first make is in progress;
    /// its successful allocator is published once for later placements.
    #[test]
    fn concurrent_arrivals_make_and_publish_once() {
        use std::sync::{Arc, Barrier, mpsc};
        use std::time::Duration;

        let cell = Arc::new(AllocatorCell::new());
        let makes = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let maker_cell = Arc::clone(&cell);
        let maker_makes = Arc::clone(&makes);
        let maker_entered = Arc::clone(&entered);
        let maker_release = Arc::clone(&release);
        let maker = std::thread::spawn(move || {
            maker_cell
                .get_or_make(
                    || 10,
                    || {
                        maker_makes.fetch_add(1, Ordering::Relaxed);
                        maker_entered.wait();
                        maker_release.wait();
                        Some(dummy_allocator())
                    },
                )
                .map(|a| a as *const Allocator as usize)
        });
        entered.wait();

        let (tx, rx) = mpsc::channel();
        let workers_ready = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..7)
            .map(|_| {
                let cell = Arc::clone(&cell);
                let tx = tx.clone();
                let workers_ready = Arc::clone(&workers_ready);
                std::thread::spawn(move || {
                    let _ = workers_ready.wait();
                    let result = cell
                        .get_or_make(|| 10, || panic!("a placement must not start a second make"))
                        .map(|a| a as *const Allocator as usize);
                    tx.send(result).unwrap();
                })
            })
            .collect();
        drop(tx);
        let _ = workers_ready.wait();

        let mut arrivals = Vec::new();
        for _ in 0..7 {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(result) => arrivals.push(result),
                Err(_) => break,
            }
        }
        release.wait();
        let published = maker.join().unwrap();
        for worker in workers {
            worker.join().unwrap();
        }

        assert_eq!(
            arrivals.len(),
            7,
            "all concurrent placements return while the make is still blocked"
        );
        assert!(
            arrivals.iter().all(Option::is_none),
            "placements during the make fall back instead of waiting"
        );
        assert_eq!(makes.load(Ordering::Relaxed), 1);
        let published = published.expect("the first make publishes the allocator");
        assert_eq!(
            Some(published),
            cell.get().map(|a| a as *const Allocator as usize)
        );
    }

    /// A panicking make must release the reservation for a later retry.
    #[test]
    fn a_panicking_make_releases_the_making_slot() {
        let cell = AllocatorCell::new();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = cell.get_or_make(|| 10, || panic!("injected allocator make panic"));
        }));
        assert!(panic.is_err());
        assert!(cell.get_or_make(|| 10, || Some(dummy_allocator())).is_some());
    }

    /// A slow failed make must not hold up the other placement threads.
    /// After it fails, repeated failures back off from one to two seconds.
    #[test]
    fn a_failing_make_does_not_block_placements_and_backs_off() {
        use std::sync::{Arc, Barrier, mpsc};
        use std::time::Duration;

        let cell = Arc::new(AllocatorCell::new());
        let tries = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let first_cell = Arc::clone(&cell);
        let first_tries = Arc::clone(&tries);
        let first_entered = Arc::clone(&entered);
        let first_release = Arc::clone(&release);
        let first = std::thread::spawn(move || {
            let _ = first_cell.get_or_make(
                || 100,
                || {
                    first_tries.fetch_add(1, Ordering::Relaxed);
                    first_entered.wait();
                    first_release.wait();
                    None
                },
            );
        });
        entered.wait();

        let (tx, rx) = mpsc::channel();
        let workers_ready = Arc::new(Barrier::new(9));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let cell = Arc::clone(&cell);
                let tries = Arc::clone(&tries);
                let tx = tx.clone();
                let workers_ready = Arc::clone(&workers_ready);
                std::thread::spawn(move || {
                    let _ = workers_ready.wait();
                    let result = cell.get_or_make(
                        || 100,
                        || {
                            tries.fetch_add(1, Ordering::Relaxed);
                            None
                        },
                    );
                    tx.send(result.is_none()).unwrap();
                })
            })
            .collect();
        drop(tx);
        let _ = workers_ready.wait();

        let mut returned_while_making = 0;
        for _ in 0..8 {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(returned_none) => {
                    assert!(
                        returned_none,
                        "a placement falls back while the make is busy"
                    );
                    returned_while_making += 1;
                }
                Err(_) => break,
            }
        }
        release.wait();
        first.join().unwrap();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(
            returned_while_making, 8,
            "all placements must fall back without waiting for the make"
        );
        assert_eq!(tries.load(Ordering::Relaxed), 1);

        // First failure at t=100: the first retry is due at t=1100.
        assert!(
            cell.get_or_make(
                || 1099,
                || {
                    tries.fetch_add(1, Ordering::Relaxed);
                    None
                },
            )
            .is_none()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 1);
        assert!(
            cell.get_or_make(
                || 1100,
                || {
                    tries.fetch_add(1, Ordering::Relaxed);
                    None
                },
            )
            .is_none()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 2);

        // Second failure at t=1100: the next retry is due after two seconds.
        assert!(
            cell.get_or_make(
                || 3099,
                || {
                    tries.fetch_add(1, Ordering::Relaxed);
                    None
                },
            )
            .is_none()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 2);
        assert!(
            cell.get_or_make(
                || 3100,
                || {
                    tries.fetch_add(1, Ordering::Relaxed);
                    None
                },
            )
            .is_none()
        );
        assert_eq!(tries.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn small_cards_get_smaller_heaps() {
        assert_eq!(block_for(6 << 30), SMALL_CARD_BLOCK);
        assert_eq!(block_for(8 << 30), SMALL_CARD_BLOCK);
        assert_eq!(block_for(12 << 30), BLOCK);
        assert_eq!(block_for(0), BLOCK);
        assert_eq!(SMALL_CARD_BLOCK & 0xFFFF, 0);
    }

    /// Whether the device's answer `info` to a description asking for 4 KiB placement
    /// grants it: on 4 KiB, and smaller than `size`, what the texture takes at the
    /// default alignment. As `d3d12ma/shim.cpp` `on_4k`.
    fn granted_small(
        info: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_ALLOCATION_INFO,
        size: u64,
    ) -> bool {
        info.SizeInBytes != u64::MAX
            && info.Alignment
                == u64::from(windows::Win32::Graphics::Direct3D12::D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT)
            && info.SizeInBytes < size
    }

    #[test]
    fn small_alignment_counts_one_slice_not_the_array() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
        let mut desc = D3D12_RESOURCE_DESC {
            Dimension: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Width: 128,
            Height: 128,
            DepthOrArraySize: 100,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ..Default::default()
        };
        assert!(mip0_fits_small(&desc) != 0);
        desc.Width += 1;
        assert!(mip0_fits_small(&desc) == 0);
        desc.Width = u64::MAX;
        assert!(mip0_fits_small(&desc) == 0);
    }

    #[test]
    fn small_alignment_checks_volume_depth_tile_padding_and_format() {
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
        let mut desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Width: 16,
            Height: 16,
            DepthOrArraySize: 100,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ..Default::default()
        };
        assert!(mip0_fits_small(&desc) == 0);
        desc.DepthOrArraySize = 4;
        assert!(mip0_fits_small(&desc) != 0);
        desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        (desc.Width, desc.Height) = (513, 1);
        assert!(mip0_fits_small(&desc) == 0);
        desc.Format = DXGI_FORMAT_BC1_UNORM;
        assert!(mip0_fits_small(&desc) != 0);
        desc.Format = DXGI_FORMAT_NV12;
        assert!(mip0_fits_small(&desc) == 0);
        desc.Format = DXGI_FORMAT_R1_UNORM;
        assert!(mip0_fits_small(&desc) == 0);
    }

    #[test]
    fn small_alignment_rejects_invalid_extents_and_tight_alignment_copy() {
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
        let valid = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 32,
            Height: 32,
            DepthOrArraySize: 33,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        assert!(mip0_fits_small(&valid) != 0);
        for invalid in [
            D3D12_RESOURCE_DESC { Width: 0, ..valid },
            D3D12_RESOURCE_DESC { Height: 0, ..valid },
            D3D12_RESOURCE_DESC { DepthOrArraySize: 0, ..valid },
            D3D12_RESOURCE_DESC { Width: u64::from(u32::MAX), ..valid },
            D3D12_RESOURCE_DESC { Height: u32::MAX, ..valid },
            D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
                Width: 1 << 31,
                Height: 1 << 31,
                DepthOrArraySize: u16::MAX,
                ..valid
            },
            D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAGS(0x400), ..valid },
            D3D12_RESOURCE_DESC { Alignment: 4096, ..valid },
            D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, ..valid },
            D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 2, Quality: 0 }, ..valid },
            D3D12_RESOURCE_DESC { Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..valid },
            D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..valid },
            D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, ..valid },
        ] {
            assert!(mip0_fits_small(&invalid) == 0, "unexpected candidate: {invalid:?}");
        }
    }

    #[test]
    fn a_small_texture_outside_d3d12mas_format_table_is_probed_and_the_answer_decides() {
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 32,
            Height: 32,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        assert_eq!(mip0_fits_small(&desc), 1);
        let whole = 64 << 10;
        let answer = |size: u64, alignment: u64| D3D12_RESOURCE_ALLOCATION_INFO {
            SizeInBytes: size,
            Alignment: alignment,
        };
        assert!(granted_small(&answer(4096, 4096), whole));
        assert!(!granted_small(&answer(whole, 64 << 10), whole));
        assert!(!granted_small(&answer(4096, 64 << 10), whole));
        assert!(!granted_small(&answer(whole, 4096), whole));
        assert!(!granted_small(&answer(u64::MAX, 4096), whole));
    }

    #[test]
    fn pregrow_pool_mapping_and_step_sizing() {
        assert_eq!(pool_index_for(0, 64 << 10, false), Some(0));
        assert_eq!(pool_index_for(1, 64 << 10, false), Some(0));
        assert_eq!(pool_index_for(0, 64 << 10, true), Some(1));
        assert_eq!(pool_index_for(4, 64 << 10, false), Some(2));
        assert_eq!(pool_index_for(5, 128 << 10, false), Some(2));
        assert_eq!(pool_index_for(4, 132 << 10, false), Some(0));
        assert_eq!(pool_index_for(2, 64 << 10, false), None);
        assert_eq!(pool_index_for(2, 64 << 10, true), None);

        assert_eq!(pregrow_check_step(BLOCK), 16 << 20);
        assert_eq!(pregrow_check_step(SMALL_CARD_BLOCK), 8 << 20);
        assert_eq!(pregrow_check_step(1 << 20), 4 << 20);
    }

    #[test]
    fn texheap_size_and_fit_switches_parse_and_default_off() {
        assert_eq!(block_for(8 << 30), SMALL_CARD_BLOCK);
        assert_eq!(block_for(12 << 30), BLOCK);
        assert_eq!(block_for(0), BLOCK);
        assert_eq!(asked_block(Some(" 8 ")), Some(8 << 20));
        assert_eq!(asked_block(Some("16")), Some(16 << 20));
        assert_eq!(asked_block(Some("256")), Some(256 << 20));
        for refused in [None, Some(""), Some("4"), Some("24"), Some("512"), Some("on")] {
            assert_eq!(asked_block(refused), None, "{refused:?}");
        }
        assert!(asked_fit(Some("On")) && asked_fit(Some("1")) && asked_fit(Some("true")));
        assert!(!asked_fit(Some("0")) && !asked_fit(Some("off")) && !asked_fit(None));
        assert_eq!(SMALL_CARD_BLOCK & 0xFFFF, 0);
    }
}

#[cfg(test)]
mod pressure_tests {
    use super::{empty_ceiling, keep_empty_in};
    use crate::cardmem::SPARE_LEAST;
    use crate::commit_pressure::CommitPressure;

    #[test]
    fn only_intel_trims_at_normal_pressure_and_live_opt_in_trims_all_vendors_under_pressure() {
        let most = 3 * SPARE_LEAST;
        let trim = |intel, pressure, live| {
            let mut applied = None;
            keep_empty_in(most, intel, pressure, live, |bytes, age| applied = Some((bytes, age)));
            applied
        };
        assert_eq!(trim(true, CommitPressure::Normal, true), Some((most, 0)));
        assert_eq!(trim(false, CommitPressure::Normal, true), None);
        assert_eq!(trim(false, CommitPressure::Normal, false), None);
        for pressure in [CommitPressure::Tight, CommitPressure::Critical] {
            assert_eq!(trim(true, pressure, false), Some((SPARE_LEAST, 0)));
            assert_eq!(trim(false, pressure, false), None);
            assert_eq!(trim(true, pressure, true), Some((SPARE_LEAST, 0)));
            assert_eq!(trim(false, pressure, true), Some((SPARE_LEAST, 10_000)));
        }
    }

    #[test]
    fn commit_pressure_holds_the_empty_heaps_to_their_floor_and_normal_changes_nothing() {
        let room = 4 * SPARE_LEAST;
        assert_eq!(empty_ceiling(room, CommitPressure::Normal), room);
        assert_eq!(empty_ceiling(room, CommitPressure::Tight), SPARE_LEAST);
        assert_eq!(empty_ceiling(room, CommitPressure::Critical), SPARE_LEAST);
        assert_eq!(empty_ceiling(0, CommitPressure::Critical), 0);
        assert_eq!(empty_ceiling(SPARE_LEAST - 1, CommitPressure::Tight), SPARE_LEAST - 1);
    }
}

#[cfg(test)]
mod spare_tests {
    use std::time::Duration;

    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAGS, D3D12_RESOURCE_STATE_COMMON,
        D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12CreateDevice, ID3D12Device,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

    const TEST_BLOCK: u64 = 8 << 20;

    fn texture_of_four_megabytes(flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 1024,
            Height: 1024,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        }
    }

    /// # Safety
    /// `allocator` is the shim's live `Heaps` over `device`.
    unsafe fn place_texture(
        allocator: *mut c_void,
        device: &ID3D12Device,
        desc: &D3D12_RESOURCE_DESC,
    ) -> ID3D12Resource {
        let mut texture = std::ptr::null_mut();
        let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
        // SAFETY: the caller's word; the out pointers are ours.
        unsafe {
            xiaohu_d3d12ma_texture(
                allocator,
                device.as_raw(),
                desc,
                D3D12_RESOURCE_STATE_COMMON.0,
                1,
                &mut texture,
                &mut bytes,
                &mut how,
                &mut saved,
            )
            .ok()
            .unwrap();
            assert_eq!(bytes, 4 << 20);
            ID3D12Resource::from_raw(texture)
        }
    }

    fn heaps_and_empty(allocator: *mut c_void) -> [u64; 2] {
        let (mut count, mut bytes, mut spare) = (0u64, 0u64, 0u64);
        // SAFETY: the allocator is live; the out pointers are ours.
        unsafe { xiaohu_d3d12ma_blocks(allocator, &mut count, &mut bytes, &mut spare) };
        [count, spare]
    }

    fn oldest_empty_ms(allocator: *mut c_void) -> u64 {
        // SAFETY: the allocator is live.
        unsafe { xiaohu_d3d12ma_oldest_empty_ms(allocator) }
    }

    fn keep_empty_in(allocator: *mut c_void, most: u64) {
        // SAFETY: the allocator is live.
        unsafe { xiaohu_d3d12ma_keep_empty(allocator, most, 0) };
    }

    /// With `xiaohu_d3d12ma_set_fit` a 1 MB texture takes the 1 MB hole and
    /// leaves the 4 MB hole whole so a subsequent 4 MB texture stays in one
    /// 8 MB heap; without, the 1 MB texture splits the 4 MB hole and forces a
    /// second heap.
    #[test]
    #[ignore = "requires a hardware D3D12 adapter"]
    fn a_fitting_piece_leaves_the_larger_space_whole() {
        let (device, allocator) = device_and_allocator();
        let make_desc = |w: u64, h: u32| D3D12_RESOURCE_DESC {
            Width: w,
            Height: h,
            ..texture_of_four_megabytes(D3D12_RESOURCE_FLAG_NONE)
        };
        let place_any = |desc: &D3D12_RESOURCE_DESC| -> ID3D12Resource {
            let mut texture = std::ptr::null_mut();
            let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
            // SAFETY: the allocator is live over `device`; out pointers are ours.
            unsafe {
                xiaohu_d3d12ma_texture(
                    allocator,
                    device.as_raw(),
                    desc,
                    D3D12_RESOURCE_STATE_COMMON.0,
                    1,
                    &mut texture,
                    &mut bytes,
                    &mut how,
                    &mut saved,
                )
                .ok()
                .unwrap();
                ID3D12Resource::from_raw(texture)
            }
        };
        let d1 = make_desc(512, 512);
        let d2 = make_desc(1024, 512);
        let d4 = make_desc(1024, 1024);

        for (fit, expected_heaps) in [(0, 2), (1, 1)] {
            keep_empty_in(allocator, 0);
            // SAFETY: the allocator is live and no other thread uses it.
            unsafe { xiaohu_d3d12ma_set_fit(allocator, fit) };
            let small = place_any(&d1);
            let wall = place_any(&d1);
            let large = place_any(&d4);
            let rest = place_any(&d2);
            assert_eq!(heaps_and_empty(allocator)[0], 1, "fit {fit}: initial 8 MB fills 1 heap");
            drop(small);
            drop(large);
            let again = place_any(&d1);
            let probe4 = place_any(&d4);
            assert_eq!(heaps_and_empty(allocator)[0], expected_heaps, "fit {fit}");
            drop(probe4);
            drop(again);
            drop(wall);
            drop(rest);
        }
    }

    fn device_and_allocator() -> (ID3D12Device, *mut c_void) {
        device_and_allocator_that(false)
    }

    /// With `tracks`, as the video memory governor has the allocator made.
    fn device_and_allocator_that(tracks: bool) -> (ID3D12Device, *mut c_void) {
        // SAFETY: plain creation on the default adapter, and the allocator
        // over that device and its adapter; the out pointers are ours and
        // outlive the calls.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
            let device = device.unwrap();
            let adapter: IDXGIAdapter =
                CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                    .unwrap()
                    .EnumAdapterByLuid(device.GetAdapterLuid())
                    .unwrap();
            let mut allocator = std::ptr::null_mut();
            xiaohu_d3d12ma_create(
                device.as_raw(),
                adapter.as_raw(),
                TEST_BLOCK,
                0,
                i32::from(tracks),
                &mut allocator,
            )
            .ok()
            .unwrap();
            xiaohu_d3d12ma_set_keep_empty(allocator, 1);
            (device, allocator)
        }
    }

    /// The heap outlives its last texture and its mark. (That it is at normal
    /// priority again cannot be asked of the host: read in the shim.)
    #[test]
    #[ignore = "requires a hardware D3D12 adapter"]
    fn a_demoted_heap_that_empties_is_kept_and_starts_unmarked() {
        let (device, allocator) = device_and_allocator_that(true);
        let desc = texture_of_four_megabytes(D3D12_RESOURCE_FLAG_NONE);
        let tracked = || {
            let mut rows = [[0u64; 3]; 4];
            // SAFETY: the allocator is live; four rows are ours.
            let count = unsafe { xiaohu_d3d12ma_tracked(allocator, rows.as_mut_ptr(), 4) };
            (count, rows[0])
        };
        // SAFETY: the allocator is live over `device`.
        let first = unsafe { place_texture(allocator, &device, &desc) };
        let (count, [heap, live, demoted]) = tracked();
        assert_eq!((count, live, demoted), (1, 1, 0));
        // SAFETY: as above.
        unsafe {
            assert_eq!(xiaohu_d3d12ma_mark(allocator, heap, 0, 0, 0), 0, "one more texture than was found unused");
            assert_eq!(xiaohu_d3d12ma_mark(allocator, heap, 1, 0, 0), 1);
        }
        assert_eq!(tracked(), (1, [heap, 1, 1]));
        drop(first);
        assert_eq!(tracked().0, 0);
        assert_eq!(heaps_and_empty(allocator), [1, 1], "the empty heap is kept");
        // SAFETY: as above.
        let _second = unsafe { place_texture(allocator, &device, &desc) };
        assert_eq!(tracked(), (1, [heap, 1, 0]), "the same heap, and nothing would raise it from now on");
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter"]
    fn the_heaps_empty_the_longest_go_first_down_to_the_ceiling() {
        let (device, allocator) = device_and_allocator();
        let desc = texture_of_four_megabytes(D3D12_RESOURCE_FLAG_NONE);
        let mut textures: Vec<ID3D12Resource> = (0..6)
            // SAFETY: the allocator is live over `device`.
            .map(|_| unsafe { place_texture(allocator, &device, &desc) })
            .collect();
        assert_eq!(
            heaps_and_empty(allocator),
            [3, 0],
            "six textures of 4 MB in heaps of 8 MB"
        );

        for _ in 0..3 {
            drop(textures.drain(..2));
            std::thread::sleep(Duration::from_millis(300));
        }
        assert_eq!(
            heaps_and_empty(allocator),
            [3, 3],
            "no heap is given back as it empties"
        );
        // SAFETY: the allocator is live.
        assert_eq!(
            unsafe { xiaohu_d3d12ma_empty_bytes(allocator) },
            3 * TEST_BLOCK
        );

        let first = oldest_empty_ms(allocator);
        keep_empty_in(allocator, 3 * TEST_BLOCK);
        assert_eq!(
            heaps_and_empty(allocator),
            [3, 3],
            "at the ceiling, none goes"
        );

        keep_empty_in(allocator, 2 * TEST_BLOCK + TEST_BLOCK / 2);
        let second = oldest_empty_ms(allocator);
        assert_eq!(
            heaps_and_empty(allocator),
            [2, 2],
            "one heap past the ceiling goes"
        );
        assert!(
            second + 200 <= first,
            "the heap emptied first went: the oldest was empty for {first} ms and is now {second} ms"
        );

        keep_empty_in(allocator, TEST_BLOCK);
        let third = oldest_empty_ms(allocator);
        assert_eq!(heaps_and_empty(allocator), [1, 1]);
        assert!(
            third + 200 <= second,
            "the heap emptied second went: {second} ms then {third} ms"
        );

        keep_empty_in(allocator, 0);
        assert_eq!(
            heaps_and_empty(allocator),
            [0, 0],
            "with no ceiling, all go"
        );
        assert_eq!(oldest_empty_ms(allocator), 0);
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter"]
    fn the_ceiling_holds_the_empty_heaps_of_all_the_pools_together() {
        let (device, allocator) = device_and_allocator();
        let target = texture_of_four_megabytes(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        let plain = texture_of_four_megabytes(D3D12_RESOURCE_FLAG_NONE);
        // SAFETY: the allocator is live over `device`.
        let (in_targets, in_plain) = unsafe {
            (
                place_texture(allocator, &device, &target),
                place_texture(allocator, &device, &plain),
            )
        };
        assert_eq!(heaps_and_empty(allocator), [2, 0], "a heap in each pool");

        drop(in_targets);
        std::thread::sleep(Duration::from_millis(300));
        drop(in_plain);
        assert_eq!(heaps_and_empty(allocator), [2, 2]);

        keep_empty_in(allocator, TEST_BLOCK);
        assert_eq!(
            heaps_and_empty(allocator),
            [1, 1],
            "one empty heap for the pools together, not one for each"
        );
        assert!(
            oldest_empty_ms(allocator) < 200,
            "the heap kept is the one emptied last"
        );

        // SAFETY: as above.
        let again = unsafe { place_texture(allocator, &device, &target) };
        assert_eq!(
            heaps_and_empty(allocator),
            [2, 1],
            "a target makes a heap again: the targets' pool kept none"
        );
        drop(again);
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter"]
    fn sparse_drain_tracks_actual_returns_and_reuses_marked_heaps_last() {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: local device and allocator outputs outlive all placements below.
        let (device, allocator) = unsafe {
            if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                eprintln!("no D3D12 device, skipping sparse drain");
                return;
            }
            let device = device.expect("created device");
            let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|f| f.EnumAdapterByLuid(device.GetAdapterLuid()))
                .expect("device adapter");
            let mut raw = std::ptr::null_mut();
            xiaohu_d3d12ma_create(device.as_raw(), adapter.as_raw(), TEST_BLOCK, 0, 0, &mut raw)
                .ok()
                .expect("allocator");
            xiaohu_d3d12ma_set_keep_empty(raw, 1);
            (device, Allocator { raw, block: TEST_BLOCK })
        };
        let desc = texture_of_four_megabytes(D3D12_RESOURCE_FLAG_NONE);
        // SAFETY: device and allocator live until after all textures are dropped.
        let place = || unsafe { place_texture(allocator.raw, &device, &desc) };
        let (first, b, third) = (place(), place(), place());
        let a = Placement::of(&first).expect("first piece");
        let c = Placement::of(&third).expect("third piece");
        assert_ne!(a.heap(), 0);
        assert_eq!(a.heap(), Placement::of(&b).expect("second piece").heap());
        assert_ne!(a.heap(), c.heap());
        let mut sparse = Sparse::default();
        assert_eq!(sparse.refresh_in(&allocator, 500, TEST_BLOCK), (0, true));
        assert_eq!(c.bytes(), 4 << 20);
        assert_eq!(
            sparse.blocks().map(|b| (b.heap, b.taken)).collect::<Vec<_>>(),
            [(c.heap(), c.bytes())]
        );
        assert_eq!(sparse.refresh_in(&allocator, 500, TEST_BLOCK), (0, false));
        drop(b);
        assert_eq!(sparse.refresh_in(&allocator, 500, TEST_BLOCK), (0, true));
        assert_eq!(sparse.blocks().count(), 2);
        // SAFETY: a owns the matching piece in pool zero. A stale size must be rejected.
        unsafe {
            assert_eq!(xiaohu_d3d12ma_drain(allocator.raw, 0, a.heap(), TEST_BLOCK), 0);
            assert_ne!(xiaohu_d3d12ma_drain(allocator.raw, 0, a.heap(), TEST_BLOCK / 2), 0);
        }
        let d = place();
        assert_eq!(
            Placement::of(&d).expect("fourth piece").heap(),
            c.heap(),
            "the unmarked heap has room"
        );
        let held = first.clone();
        assert!(a.leaving() && a.leaving());
        drop((first, a));
        assert_eq!(&pool_state(&allocator)[0][1..], &[TEST_BLOCK / 2, 1, 2, 3 * TEST_BLOCK / 2]);
        drop(held);
        assert_eq!(&pool_state(&allocator)[0][1..], &[0, 0, 2, TEST_BLOCK]);
        keep_empty_in(allocator.raw, 0);
        assert_eq!(heaps_and_empty(allocator.raw), [1, 0]);
        drop((third, c, d));
        keep_empty_in(allocator.raw, 0);
        assert_eq!(heaps_and_empty(allocator.raw), [0, 0]);

        // Identical free space. Without a preference the first block wins.
        let (first, second, third) = (place(), place(), place());
        let pending = Placement::of(&first).expect("retiring piece");
        let live = Placement::of(&third).expect("surviving piece");
        assert_ne!(pending.heap(), live.heap());
        drop(second);
        assert!(pending.leaving() && pending.leaving());
        let packed = place();
        assert_eq!(Placement::of(&packed).expect("packed").heap(), live.heap());
        let fallback = place();
        assert_eq!(Placement::of(&fallback).expect("fallback").heap(), pending.heap());
        assert_eq!(heaps_and_empty(allocator.raw), [2, 0]);
        drop((pending, first));
        assert_eq!(pool_state(&allocator)[0][1], 0);
        drop((live, third, packed, fallback));
        keep_empty_in(allocator.raw, 0);
        assert_eq!(heaps_and_empty(allocator.raw), [0, 0]);
    }

    /// End-to-end hardware verification of commit-pressure memory return
    /// under the D3D12 debug layer: drives `commit_pressure::note`
    /// (`Normal -> Tight -> Critical`) -> `mips::trim_kept` -> `Hosted::drop`
    /// -> `host::retire` -> hardware GPU fence -> `host::bury` -> D3D12MA 64 MiB
    /// mip-heap release (both NVIDIA/AMD `keep_empty = 0` and Intel
    /// `keep_empty = 1` with `empty_ceiling(..., Critical) == SPARE_LEAST`),
    /// asserting 0 D3D12 debug warnings/errors, `GetDeviceRemovedReason == S_OK`,
    /// deferral until fence completion, and Windows private/system commit drops.
    ///
    /// `cargo test -p xiaohu-gpu --lib texheap::tests::commit_pressure_mip_trim_reclaims_commit_under_debug_layer -- --exact --ignored --nocapture`
    #[test]
    #[ignore = "requires a hardware D3D12 adapter; measures end-to-end commit_pressure -> mips::trim_kept -> D3D12MA commit reclaim under the debug layer"]
    fn commit_pressure_mip_trim_reclaims_commit_under_debug_layer() {
        use crate::commit_pressure::{self, CommitPressure, Reading};
        use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_FENCE_FLAG_NONE,
            D3D12_INFO_QUEUE_FILTER, D3D12_INFO_QUEUE_FILTER_DESC, D3D12_MESSAGE_SEVERITY,
            D3D12_MESSAGE_SEVERITY_INFO, D3D12_MESSAGE_SEVERITY_MESSAGE, D3D12_RESOURCE_DESC,
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_STATE_COMMON,
            D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12CreateDevice, D3D12GetDebugInterface,
            ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12Debug,
            ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12InfoQueue, ID3D12Resource,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_BC3_UNORM, DXGI_SAMPLE_DESC};
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_ADAPTER_FLAG_REMOTE, DXGI_ADAPTER_FLAG_SOFTWARE,
            DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4,
        };
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::Interface;

        const CHILD: &str = "TEST_COMMIT_PRESSURE_DEBUG_CHILD";
        const NAME: &str = "texheap::tests::commit_pressure_mip_trim_reclaims_commit_under_debug_layer";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
                .args(["--exact", NAME, "--ignored", "--test-threads=1", "--nocapture"])
                .env(CHILD, "1")
                .env("XIAOHU_COMMIT_PRESSURE", "1")
                .output()
                .expect("the test binary started again");
            let said = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            print!("{said}");
            assert!(out.status.success() && said.contains("1 passed;"), "{said}");
            return;
        }

        let commit = || -> (u64, u64) {
            let priv_b = crate::host::private_bytes();
            let sys_b = crate::host::system_commit().map_or(0, |(u, _)| u);
            (priv_b, sys_b)
        };
        let say = |label: &str, base: (u64, u64), heaps_info: [u64; 3]| -> (u64, u64) {
            let now = commit();
            let dp = (now.0 >> 20) as i64 - (base.0 >> 20) as i64;
            let ds = (now.1 >> 20) as i64 - (base.1 >> 20) as i64;
            println!(
                "{label:<32} heaps={:>2} (empty={:>2}, {:>4} MiB) | priv={:>5} MiB ({:+5}) | sys={:>6} MiB ({:+5})",
                heaps_info[0],
                heaps_info[2],
                heaps_info[1] >> 20,
                now.0 >> 20,
                dp,
                now.1 >> 20,
                ds,
            );
            now
        };

        // SAFETY: plain D3D12/DXGI/Win32 calls on objects created in this
        // isolated child process; every placed texture is retired via
        // `host::retire` and only dropped after its GPU fence completes.
        unsafe {
            let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) else {
                println!("skipping: DXGI factory unavailable");
                return;
            };
            let mut hardware: Option<(IDXGIAdapter, String)> = None;
            for i in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(i) else { break };
                let Ok(desc) = adapter.GetDesc1() else { continue };
                let software = desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 | DXGI_ADAPTER_FLAG_REMOTE.0) as u32 != 0;
                if !software {
                    let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                    let name = String::from_utf16_lossy(&desc.Description[..end]);
                    hardware = Some((adapter.into(), name));
                    break;
                }
            }
            let Some((adapter, adapter_name)) = hardware else {
                println!("skipping: no hardware D3D12 adapter");
                return;
            };

            let mut debug: Option<ID3D12Debug> = None;
            if D3D12GetDebugInterface(&mut debug).is_ok()
                && let Some(debug) = &debug
            {
                debug.EnableDebugLayer();
            }
            let mut device: Option<ID3D12Device> = None;
            if let Err(e) = D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device) {
                println!("skipping: D3D12CreateDevice failed on {adapter_name}: {e}");
                return;
            }
            let Some(device) = device else {
                println!("skipping: D3D12CreateDevice returned no device");
                return;
            };
            let info_queue: Option<ID3D12InfoQueue> = device.cast().ok();
            println!(
                "adapter: {adapter_name} | debug layer: {}",
                if info_queue.is_some() { "on" } else { "unavailable on this host" }
            );
            if let Some(q) = &info_queue {
                let mut deny: [D3D12_MESSAGE_SEVERITY; 2] =
                    [D3D12_MESSAGE_SEVERITY_INFO, D3D12_MESSAGE_SEVERITY_MESSAGE];
                let filter = D3D12_INFO_QUEUE_FILTER {
                    DenyList: D3D12_INFO_QUEUE_FILTER_DESC {
                        NumSeverities: deny.len() as u32,
                        pSeverityList: deny.as_mut_ptr(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                q.PushStorageFilter(&filter).expect("storage filter");
                q.ClearStoredMessages();
            }

            let cmd_queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("command queue");
            let cmd_alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("command allocator");
            let cmd_list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &cmd_alloc, None)
                .expect("command list");
            cmd_list.Close().expect("initial close");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let fence_event: HANDLE = CreateEventW(None, false, false, None).expect("fence event");
            let mut fence_val = 0u64;

            let mut raw = std::ptr::null_mut();
            xiaohu_d3d12ma_create(device.as_raw(), adapter.as_raw(), BLOCK, 0, 0, &mut raw)
                .ok()
                .expect("allocator");

            let blocks = || -> [u64; 3] {
                let (mut count, mut bytes, mut spare) = (0u64, 0u64, 0u64);
                xiaohu_d3d12ma_blocks(raw, &mut count, &mut bytes, &mut spare);
                [count, bytes, spare]
            };
            let quiet = |what: &str| {
                if let Some(q) = &info_queue {
                    let n = q.GetNumStoredMessages();
                    assert_eq!(n, 0, "{what}: {n} warnings or errors from D3D12 debug layer");
                }
                device.GetDeviceRemovedReason().expect(what);
            };
            let mut submit_gpu = |textures: &[ID3D12Resource]| -> u64 {
                cmd_alloc.Reset().expect("reset alloc");
                cmd_list.Reset(&cmd_alloc, None).expect("reset list");
                for tex in textures {
                    cmd_list.DiscardResource(tex, None);
                }
                cmd_list.Close().expect("close list");
                let list: ID3D12CommandList = cmd_list.cast().expect("cast list");
                cmd_queue.ExecuteCommandLists(&[Some(list)]);
                fence_val += 1;
                cmd_queue.Signal(&fence, fence_val).expect("signal fence");
                crate::host::test_mark_submission_started(fence_val);
                fence_val
            };
            let wait_and_bury = |stamp: u64| {
                if fence.GetCompletedValue() < stamp {
                    fence.SetEventOnCompletion(stamp, fence_event).expect("SetEventOnCompletion");
                    let waited = WaitForSingleObject(fence_event, 10_000);
                    assert_eq!(waited, WAIT_OBJECT_0, "GPU fence timed out");
                }
                cmd_alloc.Reset().expect("reset alloc after fence");
                cmd_list.Reset(&cmd_alloc, None).expect("reset list after fence");
                cmd_list.Close().expect("close list after fence");
                crate::host::test_finish_submission(stamp);
            };

            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 2048,
                Height: 2048,
                DepthOrArraySize: 1,
                MipLevels: 12,
                Format: DXGI_FORMAT_BC3_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                ..Default::default()
            };
            let tex_size = device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes;
            let per_heap = (BLOCK / tex_size) as usize;
            let place = || -> (ID3D12Resource, u64) {
                let mut tex_raw = std::ptr::null_mut();
                let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
                xiaohu_d3d12ma_texture(
                    raw,
                    device.as_raw(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON.0,
                    1,
                    &mut tex_raw,
                    &mut bytes,
                    &mut how,
                    &mut saved,
                )
                .ok()
                .expect("xiaohu_d3d12ma_texture");
                (ID3D12Resource::from_raw(tex_raw), bytes)
            };

            // Warm-up: prime the WDDM/driver one-time deferred-destroy ring
            // (3 x 64 MiB on NVIDIA) so steady-state commit drops measure 1:1.
            xiaohu_d3d12ma_set_keep_empty(raw, 0);
            let w0 = say("W0 cold baseline", commit(), blocks());
            let warm: Vec<_> = (0..5 * per_heap).map(|_| place()).collect();
            let w1 = say("W1 warm-up placed (5 heaps)", w0, blocks());
            drop(warm);
            xiaohu_d3d12ma_keep_empty(raw, 0, 0);
            let _ = say("W2 warm-up cleared", w1, blocks());
            assert_eq!(blocks()[0], 0);
            quiet("warm-up");

            // Phase 1: NVIDIA/AMD path (keep_empty = 0).
            // Place 8 x 64 MiB heaps (512 MiB) into mips::Store via Hosted::with_test_texture.
            let n1 = 8 * per_heap;
            let p1_base = say("P1_0 baseline (keep_empty=0)", commit(), blocks());
            let mut seeded = Vec::with_capacity(n1);
            let mut total_bytes = 0u64;
            for i in 0..n1 {
                let (tex, bytes) = place();
                total_bytes += bytes;
                seeded.push((i as u32, crate::texevents::Hosted::with_test_texture(tex, bytes), bytes));
            }
            crate::mips::test_seed_kept(total_bytes, seeded);
            let p1_placed = say("P1_1 placed 8 heaps (kept)", p1_base, blocks());
            assert_eq!(blocks()[0], 8);
            assert_eq!(crate::mips::kept_bytes(), total_bytes);

            // Submit GPU work referencing all 88 textures; keep submission 1 in flight.
            let stamp1 = {
                let live = crate::mips::test_kept_resources();
                assert_eq!(live.len(), n1);
                submit_gpu(&live)
            };
            // Normal -> Tight (headroom 2 GiB < 3 GiB): mips::trim_kept halves ceiling immediately,
            // retiring oldest 44 textures into host::RETIRED without freeing live GPU heaps yet.
            commit_pressure::note(Reading {
                used: 30 << 30,
                limit: 32 << 30,
                ceiling: 32 << 30,
            });
            assert_eq!(commit_pressure::current(), CommitPressure::Tight);
            assert!(crate::mips::kept_bytes() <= total_bytes / 2, "Tight must halve kept_bytes");
            assert!(crate::host::retired_waiting() > 0, "retired textures must wait for submission {stamp1}");
            assert_eq!(blocks()[0], 8, "heaps stay allocated until GPU submission completes");
            let p1_tight_pre = say("P1_2a Tight (pre-fence)", p1_placed, blocks());

            // Fence 1 finishes -> host::bury drops retired textures -> D3D12MA releases emptied heaps.
            wait_and_bury(stamp1);
            assert_eq!(crate::host::retired_waiting(), 0);
            let p1_tight_post = say("P1_2b Tight (post-fence)", p1_tight_pre, blocks());
            let heaps_after_tight = blocks()[0];
            assert!(heaps_after_tight <= 5, "expected <= 5 heaps after Tight trim, got {heaps_after_tight}");
            let tight_drop = p1_tight_pre.0.saturating_sub(p1_tight_post.0);
            assert!(
                tight_drop >= BLOCK,
                "expected >= 64 MiB private commit drop after Tight fence, got {} MiB",
                tight_drop >> 20
            );
            quiet("Phase 1 Tight");

            // Submit GPU work referencing the remaining kept textures; keep submission 2 in flight.
            let stamp2 = {
                let live = crate::mips::test_kept_resources();
                assert!(!live.is_empty());
                submit_gpu(&live)
            };
            // Tight -> Critical (headroom 1 GiB < 1.5 GiB): mips::trim_kept empties kept store to 0.
            commit_pressure::note(Reading {
                used: 31 << 30,
                limit: 32 << 30,
                ceiling: 32 << 30,
            });
            assert_eq!(commit_pressure::current(), CommitPressure::Critical);
            assert_eq!(crate::mips::kept_bytes(), 0, "Critical must empty kept_bytes");
            assert!(crate::host::retired_waiting() > 0, "retired textures must wait for submission {stamp2}");
            let p1_crit_pre = say("P1_3a Critical (pre-fence)", p1_tight_post, blocks());

            wait_and_bury(stamp2);
            assert_eq!(crate::host::retired_waiting(), 0);
            let p1_crit_post = say("P1_3b Critical (post-fence)", p1_crit_pre, blocks());
            assert!(blocks()[0] <= 1, "upstream D3D12MA keeps at most 1 empty heap, got {}", blocks()[0]);
            let total_drop = p1_placed.0.saturating_sub(p1_crit_post.0);
            assert!(
                total_drop >= 6 * BLOCK,
                "expected >= 384 MiB total private commit drop after Critical fence, got {} MiB",
                total_drop >> 20
            );
            xiaohu_d3d12ma_keep_empty(raw, 0, 0);
            let _ = say("P1_3c keep_empty(0)", p1_crit_post, blocks());
            assert_eq!(blocks()[0], 0);
            quiet("Phase 1 Critical");

            // Phase 2: Intel path (keep_empty = 1 -> empty_ceiling(Critical) == SPARE_LEAST).
            commit_pressure::note(Reading {
                used: 26 << 30,
                limit: 32 << 30,
                ceiling: 32 << 30,
            });
            assert_eq!(commit_pressure::current(), CommitPressure::Normal);
            xiaohu_d3d12ma_set_keep_empty(raw, 1);

            let n2 = 5 * per_heap;
            let p2_base = say("P2_0 baseline (keep_empty=1)", commit(), blocks());
            let mut seeded2 = Vec::with_capacity(n2);
            let mut total_bytes2 = 0u64;
            for i in 0..n2 {
                let (tex, bytes) = place();
                total_bytes2 += bytes;
                seeded2.push((1000 + i as u32, crate::texevents::Hosted::with_test_texture(tex, bytes), bytes));
            }
            crate::mips::test_seed_kept(total_bytes2, seeded2);
            let p2_placed = say("P2_1 placed 5 heaps (kept)", p2_base, blocks());
            assert_eq!(blocks()[0], 5);

            let stamp3 = {
                let live = crate::mips::test_kept_resources();
                assert_eq!(live.len(), n2);
                submit_gpu(&live)
            };
            commit_pressure::note(Reading {
                used: 31 << 30,
                limit: 32 << 30,
                ceiling: 32 << 30,
            });
            assert_eq!(commit_pressure::current(), CommitPressure::Critical);
            assert_eq!(crate::mips::kept_bytes(), 0);
            wait_and_bury(stamp3);
            let p2_kept_empty = say("P2_2 retired (5 empty kept)", p2_placed, blocks());
            assert_eq!(blocks()[0], 5);
            assert_eq!(blocks()[2], 5);

            let floor = empty_ceiling(512 << 20, CommitPressure::Critical);
            assert_eq!(floor, crate::cardmem::SPARE_LEAST);
            xiaohu_d3d12ma_keep_empty(raw, floor, 0);
            let p2_trimmed = say("P2_3 keep_empty(SPARE_LEAST)", p2_kept_empty, blocks());
            assert_eq!(blocks()[0], 2);
            assert_eq!(blocks()[2], 2);
            let intel_drop = p2_kept_empty.0.saturating_sub(p2_trimmed.0);
            assert!(
                intel_drop >= 2 * BLOCK,
                "expected >= 128 MiB private commit drop from Intel empty_ceiling, got {} MiB",
                intel_drop >> 20
            );
            quiet("Phase 2 Intel ceiling");

            xiaohu_d3d12ma_keep_empty(raw, 0, 0);
            let _ = say("P2_4 keep_empty(0) cleanup", p2_trimmed, blocks());
            assert_eq!(blocks()[0], 0);
            crate::mips::test_clear_kept();
            let _ = CloseHandle(fence_event);
            quiet("Phase 2 cleanup");
        }
    }
}
