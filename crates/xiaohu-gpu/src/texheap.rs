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
    fn xiaohu_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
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

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        xiaohu_d3d12ma_blocks(allocator.raw, &mut count, &mut pooled);
        xiaohu_d3d12ma_bytes(allocator.raw, &mut all, &mut taken);
    }
    Some([count, pooled, all])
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
