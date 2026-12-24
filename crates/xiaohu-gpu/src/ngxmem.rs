//! `XIAOHU_NGX_PRIORITY`: the memory DLSS and its frame generation take for
//! themselves stays on a full card as long as the render targets do.
//!
//! NVIDIA's library makes its own textures and buffers, some hundreds of MB,
//! with the residency priority every object starts with: that of a streamed
//! texture. They are read and written in every frame. On a card that is over
//! its memory Windows then moves them out among the first and back in the same
//! frame, as it did with the title's shared pool of render targets
//! ([`crate::residency::alias_pool`]).
//!
//! The library can be given two functions in the parameters of a feature, by
//! names its public header documents, which it calls to make and to release
//! its memory. With the switch on, ours make the same object, alone in memory
//! of its own, and raise its priority; the library's files are not touched.
//! Off (the default): it is given nothing and makes them itself.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{IUnknown, Interface};

use crate::host::{Host, host};
use crate::hostmem::Place;

const SWITCH: &str = "XIAOHU_NGX_PRIORITY";

/// The header's `PFN_NVSDK_NGX_D3D12_ResourceAllocCallback`.
type Allocate =
    unsafe extern "C" fn(*mut D3D12_RESOURCE_DESC, i32, *mut D3D12_HEAP_PROPERTIES, *mut *mut c_void);
/// The header's `PFN_NVSDK_NGX_ResourceReleaseCallback`.
type Release = unsafe extern "C" fn(*mut c_void);

/// Objects alive, and their bytes on the card; objects made since the start,
/// and those the host refused.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The switch (alias `VICTORY_NGX_PRIORITY`), read once; off as well where
/// priorities are (`XIAOHU_RESIDENCY_PRIORITY=0`).
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = xiaohu_core::switch::on_either(SWITCH, "VICTORY_NGX_PRIORITY");
        let on = asked && crate::residency::enabled();
        if asked {
            tracing::info!(on, "DLSS's own memory is made here, with the render targets' priority ({SWITCH})");
        }
        on
    })
}

/// Has the feature about to be made from `map` ask us for its memory.
pub(crate) fn give(map: &crate::dlss::Map) {
    if !on() {
        return;
    }
    let (make, free): (Allocate, Release) = (allocate, release);
    map.set_pointer(c"ResourceAllocCallback", make as *const c_void);
    map.set_pointer(c"ResourceReleaseCallback", free as *const c_void);
}

fn bytes_of(host: &Host, desc: &D3D12_RESOURCE_DESC) -> u64 {
    // SAFETY: a plain query on a live device. (All ones: a description the
    // device refuses.)
    let bytes = unsafe { host.device.GetResourceAllocationInfo(0, &[*desc]) }.SizeInBytes;
    if bytes == u64::MAX { 0 } else { bytes }
}

/// Makes what the library asks for, as it would itself; null where the host
/// refuses, which the library takes as its own creation failing.
unsafe extern "C" fn allocate(
    desc: *mut D3D12_RESOURCE_DESC,
    state: i32,
    heap: *mut D3D12_HEAP_PROPERTIES,
    out: *mut *mut c_void,
) {
    if out.is_null() {
        return;
    }
    // SAFETY: the library's place for the object.
    unsafe { out.write(std::ptr::null_mut()) };
    // SAFETY: the library's descriptions, alive for the call.
    let (Some(desc), Some(heap)) = (unsafe { desc.as_ref() }, unsafe { heap.as_ref() }) else { return };
    let Some(host) = host() else { return };
    let made = crate::heaps::again_if_refused(|| bytes_of(host, desc), || {
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation from the library's descriptions.
        unsafe {
            host.device.CreateCommittedResource(
                heap,
                D3D12_HEAP_FLAG_NONE,
                desc,
                D3D12_RESOURCE_STATES(state),
                None,
                &mut made,
            )
        }
        .map(|()| made)
    });
    let made = match made {
        Ok(Some(made)) => made,
        refused => {
            if COUNT[3].fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = ?refused.err(), ?desc, "DLSS's own memory: one was refused (said once; counted)");
            }
            return;
        }
    };
    COUNT[0].fetch_add(1, Relaxed);
    COUNT[2].fetch_add(1, Relaxed);
    if crate::hostmem::place_of(heap) == Place::Card {
        COUNT[1].fetch_add(bytes_of(host, desc), Relaxed);
        crate::residency::set_resource(&host.device, &made, crate::residency::Priority::Critical);
    }
    crate::host::name(&made, || format!("DLSS's own {}x{}", desc.Width, desc.Height));
    // SAFETY: as above; the reference is the library's from here on.
    unsafe { out.write(made.into_raw()) };
}

/// Lets go what [`allocate`] made. The library asks while a feature is
/// released, after the lists that ran it; the submissions running now are
/// waited for all the same.
unsafe extern "C" fn release(object: *mut c_void) {
    if object.is_null() {
        return;
    }
    // SAFETY: the reference `allocate` gave the library, given back.
    let object = unsafe { IUnknown::from_raw(object) };
    if let (Some(host), Ok(made)) = (host(), object.cast::<ID3D12Resource>()) {
        let mut heap = D3D12_HEAP_PROPERTIES::default();
        // SAFETY: plain queries of a live committed resource.
        let (desc, known) = unsafe { (made.GetDesc(), made.GetHeapProperties(Some(&mut heap), None)) };
        less(&COUNT[0], 1);
        if known.is_ok() && crate::hostmem::place_of(&heap) == Place::Card {
            less(&COUNT[1], bytes_of(host, &desc));
        }
    }
    crate::host::retire(object);
}

/// Never below none, whatever the library gives back.
fn less(count: &AtomicU64, by: u64) {
    let _ = count.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(by)));
}

/// With the memory line (`crate::shadow::memory_line`), once it made any.
pub(crate) fn line() {
    let [alive, bytes, made, refused] = COUNT.each_ref().map(|n| n.load(Relaxed));
    if made + refused == 0 {
        return;
    }
    tracing::info!(
        "  DLSS's own memory ({SWITCH}): {alive} objects, {} MB on the card with the render targets' priority; since \
         the start {made} made, {refused} refused",
        bytes >> 20
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_without_descriptions_gives_null_and_makes_nothing() {
        let mut out = 8usize as *mut c_void;
        // SAFETY: the function reads no null description.
        unsafe { allocate(std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut out) };
        assert!(out.is_null());
        // SAFETY: no place to write to, and nothing to release.
        unsafe {
            allocate(std::ptr::null_mut(), 0, std::ptr::null_mut(), std::ptr::null_mut());
            release(std::ptr::null_mut());
        }
    }

    #[test]
    fn a_count_never_goes_below_none() {
        let count = AtomicU64::new(3);
        less(&count, 2);
        assert_eq!(count.load(Relaxed), 1);
        less(&count, 2);
        assert_eq!(count.load(Relaxed), 0);
    }
}
