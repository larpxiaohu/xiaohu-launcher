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
    fn xiaohu_d3d12ma_keep_empty(heaps: *mut c_void, max_bytes: u64);
    fn xiaohu_d3d12ma_set_keep_empty(heaps: *mut c_void, keep: i32);
    fn xiaohu_d3d12ma_pregrow(heaps: *mut c_void, pool_index: i32, grew: *mut i32) -> HRESULT;
    fn xiaohu_d3d12ma_demote_cold_heaps(heaps: *mut c_void, cold_ms: u64, out: *mut *mut c_void, cap: u32) -> u32;
    fn xiaohu_d3d12ma_restore_demoted_heaps(heaps: *mut c_void, out: *mut *mut c_void, cap: u32) -> u32;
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

#[inline]
fn pool_index_for(how: u32, is_target: bool) -> Option<usize> {
    if how & 3 == 2 {
        return None;
    }
    if how & 4 != 0 {
        Some(2)
    } else if is_target {
        Some(1)
    } else {
        Some(0)
    }
}

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    let alloc = ALLOCATOR.get_or_make(crate::host::now_ms, || make_allocator(host))?;
    if crate::perf_flags::alloc_off_frame() || crate::perf_flags::buf_commit_pool() {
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
            // XIAOHU_SMALL_TEXTURE_HEAPS=1 takes the small heaps on any card.
            let block = if std::env::var("XIAOHU_SMALL_TEXTURE_HEAPS").as_deref() == Ok("1") {
                SMALL_CARD_BLOCK
            } else {
                block_for(dedicated)
            };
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
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::TexHeap);
        let _trace = crate::slowtrace::Kind::Allocator.enter();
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
    };
    if made.is_err() || texture.is_null() {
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
        1 => crate::cardmem::add(crate::cardmem::PAST_TARGET, 1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    if crate::perf_flags::alloc_off_frame() {
        // SAFETY: `desc` is a valid description pointer from the caller.
        let flags = unsafe { (*desc).Flags.0 };
        let is_target = (flags
            & (windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0
                | windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0))
            != 0;
        if let Some(pool_idx @ (0 | 2)) = pool_index_for(how, is_target) {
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
pub(crate) fn keep_empty(most: u64) {
    EMPTY_CEILING.store(most, Ordering::Relaxed);
    if !keep_empty_enabled() {
        return;
    }
    let Some(allocator) = ALLOCATOR.get() else {
        return;
    };
    // SAFETY: the allocator is live for the run.
    unsafe { xiaohu_d3d12ma_keep_empty(allocator.raw, most) };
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

/// Demotes up to `max_heaps` cold non-target streamed-texture D3D12MA heaps
/// (idle for at least `cold_ms`) to WDDM `Priority::Low` so VidMm trims cold
/// streamed textures before render targets, depth, or card buffer heaps.
/// Never touches target pools (`pools[1]`).
pub(crate) fn demote_cold_heaps(device: &ID3D12Device, cold_ms: u64, max_heaps: usize) -> usize {
    let Some(allocator) = ALLOCATOR.get() else {
        return 0;
    };
    let cap = max_heaps.min(64);
    if cap == 0 {
        return 0;
    }
    let mut raw = [std::ptr::null_mut::<c_void>(); 64];
    // SAFETY: `allocator.raw` is live for the process; `raw` has length >= `cap`.
    let count = unsafe {
        xiaohu_d3d12ma_demote_cold_heaps(allocator.raw, cold_ms, raw.as_mut_ptr(), cap as u32)
    } as usize;
    let mut demoted = 0usize;
    for ptr in raw.into_iter().take(count.min(cap)) {
        if !ptr.is_null() {
            // SAFETY: `xiaohu_d3d12ma_demote_cold_heaps` AddRef'd each returned `ID3D12Heap*`.
            let heap = unsafe { ID3D12Heap::from_raw(ptr) };
            crate::residency::set_heap(device, &heap, crate::residency::Priority::Low);
            demoted += 1;
        }
    }
    demoted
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn dummy_allocator() -> Allocator {
        Allocator { raw: std::ptr::null_mut(), block: BLOCK }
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

    #[test]
    fn pregrow_pool_mapping_and_step_sizing() {
        assert_eq!(pool_index_for(0, false), Some(0));
        assert_eq!(pool_index_for(1, false), Some(0));
        assert_eq!(pool_index_for(0, true), Some(1));
        assert_eq!(pool_index_for(4, false), Some(2));
        assert_eq!(pool_index_for(5, false), Some(2));
        assert_eq!(pool_index_for(2, false), None);
        assert_eq!(pool_index_for(2, true), None);

        assert_eq!(pregrow_check_step(BLOCK), 16 << 20);
        assert_eq!(pregrow_check_step(SMALL_CARD_BLOCK), 8 << 20);
        assert_eq!(pregrow_check_step(1 << 20), 4 << 20);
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
        unsafe { xiaohu_d3d12ma_keep_empty(allocator, most) };
    }

    fn device_and_allocator() -> (ID3D12Device, *mut c_void) {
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
                0,
                &mut allocator,
            )
            .ok()
            .unwrap();
            xiaohu_d3d12ma_set_keep_empty(allocator, 1);
            (device, allocator)
        }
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
}
