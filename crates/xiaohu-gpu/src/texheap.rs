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

static ALLOCATOR: OnceLock<Option<Allocator>> = OnceLock::new();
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
    let alloc = ALLOCATOR
        .get_or_init(|| {
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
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
                    tracing::info!(
                        small_texture_heaps = allocator.block == (32 << 20),
                        "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                         layer's pools, a heap made while the card's budget allows",
                        allocator.block >> 20
                    );
                    Some(allocator)
                }
                Err(e) => {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                    None
                }
            }
        })
        .as_ref()?;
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

/// Ensures D3D12MA pool `pool_index` has a ready empty spare block on the
/// background allocation worker when VRAM headroom permits.
pub(crate) fn pregrow_pool_from_bg(pool_index: usize) -> bool {
    if pool_index >= 3 {
        return false;
    }
    let Some(allocator) = ALLOCATOR.get().and_then(Option::as_ref) else {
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
    let allocator = ALLOCATOR.get()?.as_ref()?;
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
    let allocator = ALLOCATOR.get()?.as_ref()?;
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
    let Some(allocator) = ALLOCATOR.get().and_then(Option::as_ref) else {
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
    let Some(allocator) = ALLOCATOR.get().and_then(Option::as_ref) else {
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
    let allocator = ALLOCATOR.get()?.as_ref()?;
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
    let Some(allocator) = ALLOCATOR.get().and_then(Option::as_ref) else {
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
    let Some(allocator) = ALLOCATOR.get().and_then(Option::as_ref) else {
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
