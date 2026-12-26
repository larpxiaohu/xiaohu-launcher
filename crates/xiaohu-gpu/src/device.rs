//! The device titles get from device creation, laid out as their inlined
//! code expects: the object header, then device fields. Its table starts
//! like the PC device interface (IUnknown, the object methods, then the
//! device methods in PC order); console additions follow. Methods we have
//! not written log their table offset and fail, so a run shows what to
//! write next.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;

use crate::object::{
    self, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, HRESULT, Iid, Object, S_FALSE, S_OK, Table, This,
    guid, guid_text,
};
use crate::{
    descriptor, dxgi, fence, frame, list, pipeline, query, queue, resource, root, signature,
};

/// What D3D returns when none of the requested feature levels is supported.
const UNSUPPORTED: HRESULT = 0x887A_0004_u32 as i32;

/// The device interface id (the same as on PC). Titles also import it as
/// data.
pub static IID: Iid = guid(
    0x189819f1,
    0x1db6,
    0x4b57,
    [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
);

/// The levels the device answers to, as on PC: `ID3D12Device1` to
/// `ID3D12Device8`, and `ID3D12Device11`, which the title creates
/// its device as. Each level's table is the one before plus its methods.
const LEVEL_IIDS: [Iid; 9] = [
    guid(
        0x77acce80,
        0x638e,
        0x4e65,
        [0x88, 0x95, 0xc1, 0xf2, 0x33, 0x86, 0x86, 0x3e],
    ),
    guid(
        0x30baa41e,
        0xb15b,
        0x475c,
        [0xa0, 0xbb, 0x1a, 0xf5, 0xc5, 0xb6, 0x43, 0x28],
    ),
    guid(
        0x81dadc15,
        0x2bad,
        0x4392,
        [0x93, 0xc5, 0x10, 0x13, 0x45, 0xc4, 0xaa, 0x98],
    ),
    guid(
        0xe865df17,
        0xa9ee,
        0x46f9,
        [0xa4, 0x63, 0x30, 0x98, 0x31, 0x5a, 0xa2, 0xe5],
    ),
    guid(
        0x8b4f173b,
        0x2fea,
        0x4b80,
        [0x8f, 0x58, 0x43, 0x07, 0x19, 0x1a, 0xb9, 0x5d],
    ),
    guid(
        0xc70b221b,
        0x40e4,
        0x4a17,
        [0x89, 0xaf, 0x02, 0x5a, 0x07, 0x27, 0xa6, 0xdc],
    ),
    guid(
        0x5c014b53,
        0x68a1,
        0x4b9b,
        [0x8b, 0xd1, 0xdd, 0x60, 0x46, 0xb9, 0x35, 0x8b],
    ),
    guid(
        0x728f1fa2,
        0xea11,
        0x4a9f,
        [0x9b, 0x52, 0x9b, 0x42, 0xa4, 0x84, 0xd5, 0xc9],
    ),
    guid(
        0x5405c344,
        0xd457,
        0x444e,
        [0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39],
    ),
];

/// Whether `iid` names the device: its first interface or a newer level.
pub(crate) fn is_device(iid: *const Iid) -> bool {
    object::is(iid, &[IID]) || object::is(iid, &LEVEL_IIDS)
}

/// The interface version these layouts were checked against (2.4). Both
/// Minecraft (March 2022) and the title (April 2026) pass it.
pub const CHECKED_VERSION: u32 = 0x0002_0004;

/// Feature level 12_2, what the console hardware supports.
const HIGHEST_FEATURE_LEVEL: u32 = 0xc200;

#[repr(C)]
pub struct Device {
    object: Object,
    /// GPU address of a null constant buffer; none yet.
    null_constant_buffer: u64,
    /// Byte 0 non-zero: calls the title would otherwise inline come to the
    /// table. The rest is reserved.
    out_of_line: [u32; 16],
}
const _: () = assert!(size_of::<Device>() == 0x58);

/// One device per process, as on the console.
pub(crate) static DEVICE: Device = Device {
    object: Object::new(&FUNCTIONS),
    null_constant_buffer: 0,
    out_of_line: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
};

pub(crate) fn device() -> This {
    (&raw const DEVICE).cast()
}

/// Device creation: `(adapter, parameters, iid, out)`. The parameters start
/// with the interface version; the rest (ring and scratch sizes, features
/// to leave out) does not matter to us yet.
pub extern "system" fn create(
    _adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // Every answer but success leaves null in the caller's slot, never what
    // stood there before.
    let clear = || {
        if !out.is_null() {
            // SAFETY: a slot that is not null has room for a pointer.
            unsafe { out.write(std::ptr::null()) };
        }
    };
    if parameters.is_null() || iid.is_null() {
        clear();
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its parameters and an id.
    let (version, iid) = unsafe { (parameters.read(), iid.read()) };
    let iid = &iid;
    clear();
    tracing::info!(version = format_args!("{version:#x}"), "device: D3D12.X device made");
    if version != CHECKED_VERSION {
        tracing::warn!(
            version = format_args!("{version:#x}"),
            "device: its layouts were checked against version {CHECKED_VERSION:#x} only"
        );
    }
    if !is_device(iid) {
        tracing::warn!(iid = %guid_text(iid), "device: asked for as an unknown interface; refused");
        return E_NOINTERFACE;
    }
    if out.is_null() {
        return S_FALSE;
    }
    if *iid == LEVEL_IIDS[8] {
        NEWER.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    object::answer(object::DEVICE, iid, Some(device()), out)
}

/// Set when the title creates the device as `ID3D12Device11`. Its lists and
/// queues then have the newer layouts (two more methods each; see
/// `list` and `queue`), although the interface version stays 2.4.
/// shortcut: the creation interface is the only sign of the newer layouts
/// we have (the title, April 2026, versus Minecraft, March 2022);
/// look for a better one if a title breaks the rule.
static NEWER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn newer() -> bool {
    NEWER.load(std::sync::atomic::Ordering::Relaxed)
}

/// The device, or its DXGI side.
extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = if is_device(iid) {
        Some(this)
    } else if object::is(iid, &dxgi::DEVICE_IIDS) {
        Some(dxgi::device())
    } else {
        None
    };
    object::answer(object::DEVICE, iid, found, out)
}

/// What `D3D12ConfigureVirtualMemoryX` takes and fills in.
#[repr(C)]
pub struct VirtualMemory {
    flags: u32,
    /// GPU page table size in 4 MiB pages.
    page_table_pages: u32,
    /// Memory kept across title processes for the frame buffer.
    preserved_bytes: u32,
    /// Out: the range graphics addresses fall in.
    lowest: u64,
    highest: u64,
}
const _: () = assert!(size_of::<VirtualMemory>() == 0x20);

/// `d3d12_xs!D3D12ConfigureVirtualMemoryX`, called before any graphics
/// allocation. The inputs size console structures we do not have; the
/// range out is all of user space, since GPU addresses are CPU addresses.
pub extern "system" fn configure_virtual_memory(config: *mut VirtualMemory) -> HRESULT {
    // SAFETY: the title passes its configuration (null is tolerated).
    let Some(config) = (unsafe { config.as_mut() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(
        flags = config.flags,
        page_table_pages = config.page_table_pages,
        preserved_bytes = config.preserved_bytes,
        "device: the title's graphics virtual memory configuration"
    );
    (config.lowest, config.highest) = user_space();
    S_OK
}

fn user_space() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    // SAFETY: plain data, filled in by the call.
    let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer.
    unsafe { GetSystemInfo(&mut info) };
    (
        info.lpMinimumApplicationAddress as u64,
        info.lpMaximumApplicationAddress as u64,
    )
}

extern "system" fn node_count(_: This) -> u32 {
    1
}

/// Feature query 2: the highest of the requested feature levels we support.
#[repr(C)]
struct FeatureLevels {
    count: u32,
    requested: *const u32,
    highest: u32,
}

/// Feature query 0, what an RDNA 2 GPU reports. The console's layout has
/// one field more than PC's (index 11).
const OPTIONS: [u32; 16] = [
    1,  // double-precision shader operations
    1,  // output-merger logic operations
    2,  // minimum precision: 16-bit
    3,  // tiled resources tier
    3,  // resource binding tier
    1,  // stencil reference from pixel shaders
    1,  // typed UAV loads of more formats
    1,  // rasterizer-ordered views
    3,  // conservative rasterization tier
    40, // GPU address bits per resource
    0,  // 64 KiB standard swizzle
    0,  // console-only field
    0,  // cross-node sharing tier
    0,  // cross-adapter row-major textures
    1,  // viewport and render target index from any stage
    2,  // resource heap tier
];

extern "system" fn check_feature_support(
    _: This,
    feature: u32,
    data: *mut c_void,
    size: u32,
) -> HRESULT {
    const OPTIONS_QUERY: u32 = 0;
    const ARCHITECTURE: u32 = 1;
    const FEATURE_LEVELS: u32 = 2;
    const FORMAT_SUPPORT: u32 = 3;
    const MULTISAMPLE: u32 = 4;
    let expected = match feature {
        OPTIONS_QUERY => size_of_val(&OPTIONS),
        ARCHITECTURE => 16,
        FEATURE_LEVELS => size_of::<FeatureLevels>(),
        FORMAT_SUPPORT => 12,
        MULTISAMPLE => 16,
        _ => {
            tracing::warn!(feature, size, "device: a feature query not implemented; refused");
            return E_NOTIMPL;
        }
    };
    if data.is_null() || size as usize != expected {
        return E_INVALIDARG;
    }
    match feature {
        OPTIONS_QUERY => {
            // SAFETY: checked size and non-null.
            unsafe { data.cast::<[u32; 16]>().write_unaligned(OPTIONS) };
            S_OK
        }
        ARCHITECTURE => {
            // SAFETY: checked size and non-null.
            let a = unsafe { &mut *data.cast::<[u32; 4]>() };
            if a[0] != 0 {
                return E_INVALIDARG; // one node only
            }
            // Not tile-based; unified, cache-coherent memory.
            a[1..].copy_from_slice(&[0, 1, 1]);
            S_OK
        }
        FORMAT_SUPPORT => {
            // SAFETY: checked size and non-null.
            let q = unsafe { &mut *data.cast::<[u32; 3]>() };
            // shortcut: every use of every format; answer from the host
            // device once there is one.
            q[1] = 0x7fff_ffff;
            q[2] = 0xffff;
            S_OK
        }
        MULTISAMPLE => {
            // SAFETY: checked size and non-null.
            let q = unsafe { &mut *data.cast::<[u32; 4]>() };
            // Format, sample count, flags in; one quality level out for the
            // counts the hardware has.
            q[3] = u32::from(matches!(q[1], 1 | 2 | 4 | 8));
            S_OK
        }
        _ => feature_levels(data),
    }
}

fn feature_levels(data: *mut c_void) -> HRESULT {
    // SAFETY: the caller checked size and non-null.
    let query = unsafe { &mut *data.cast::<FeatureLevels>() };
    if query.requested.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes `count` levels.
    let requested = unsafe { std::slice::from_raw_parts(query.requested, query.count as usize) };
    match requested
        .iter()
        .copied()
        .filter(|&l| l <= HIGHEST_FEATURE_LEVEL)
        .max()
    {
        Some(level) => {
            query.highest = level;
            S_OK
        }
        None => UNSUPPORTED,
    }
}

/// Device methods 0x1c8 and 0x218 (`SLOT`): the title's fast path into its
/// precompiled pipeline library, tried in one burst at the shader load.
/// Both fail here with `out` null, and for each pipeline the title falls
/// back to a creation method the layer implements.
extern "system" fn unknown_pipeline<const SLOT: usize>(
    _: This,
    _desc: *const u8,
    _iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if !out.is_null() {
        // SAFETY: the title's out pointer (a local of its own).
        unsafe { *out = std::ptr::null() };
    }
    E_NOTIMPL
}

/// IUnknown 3, object methods 4, device methods 76 (0x18-0x290), then the
/// methods `ID3D12Device1` to `ID3D12Device8` add, in order: 3, 1, 3, 6, 9,
/// 1, 2, 9 (0x298-0x3a0, the console's own among them), then those of
/// `ID3D12Device9` to `ID3D12Device11`, whose console layout is unknown.
/// Every slot exists so that a call to one we have not written logs it.
static FUNCTIONS: Table<160> = {
    let mut f = object::d3d12_object(object::missing_table::<{ object::DEVICE }, 160>());
    f[0] = query_interface as *const (); // 0x00
    f[7] = node_count as *const (); // 0x38
    f[8] = queue::create as *const (); // 0x40
    f[9] = list::create_allocator as *const (); // 0x48
    f[12] = list::create_list as *const (); // 0x60
    f[10] = pipeline::create_graphics as *const (); // 0x50
    f[11] = pipeline::create_compute as *const (); // 0x58
    f[13] = check_feature_support as *const (); // 0x68
    f[14] = descriptor::create_heap as *const (); // 0x70
    f[15] = descriptor::increment_size as *const (); // 0x78
    f[16] = root::create as *const (); // 0x80
    f[17] = descriptor::create_cbv as *const (); // 0x88
    f[18] = descriptor::create_srv as *const (); // 0x90
    f[19] = descriptor::create_uav as *const (); // 0x98
    f[20] = descriptor::create_rtv as *const (); // 0xa0
    f[21] = descriptor::create_dsv as *const (); // 0xa8
    f[22] = descriptor::create_sampler as *const (); // 0xb0
    f[23] = descriptor::copy as *const (); // 0xb8
    f[24] = descriptor::copy_simple as *const (); // 0xc0
    f[25] = resource::allocation_info as *const (); // 0xc8
    f[26] = resource::custom_heap_properties as *const (); // 0xd0
    f[27] = resource::create_committed as *const (); // 0xd8
    f[28] = resource::create_heap as *const (); // 0xe0
    f[29] = resource::create_placed as *const (); // 0xe8
    f[36] = fence::create as *const (); // 0x120
    f[38] = resource::copyable_footprints as *const (); // 0x130
    f[39] = query::create as *const (); // 0x138
    f[41] = signature::create as *const (); // 0x148
    f[48] = queue::create_x as *const (); // 0x180
    f[57] = unknown_pipeline::<0x1c8> as *const (); // 0x1c8
    f[61] = descriptor::create_sampler_x as *const (); // 0x1e8
    f[62] = pipeline::create_compute_x as *const (); // 0x1f0
    f[67] = unknown_pipeline::<0x218> as *const (); // 0x218
    f[69] = object::ignore as *const (); // 0x228 debug error filter
    f[70] = descriptor::create_placed_srv as *const (); // 0x230
    f[71] = descriptor::create_placed_uav as *const (); // 0x238
    f[73] = list::create_list_x as *const (); // 0x248
    // 0x250 `RegisterPagePoolX` and 0x258 its unregistering: the title's
    // streaming pager calls them, and it does not run (`crate::pager`); a
    // call is said by the slot's report.
    // CreateCommittedResourceX: its description is PC's plus DCC options,
    // which we have no use for (the AMD upscaler's, on Series S).
    f[76] = resource::create_committed as *const (); // 0x260
    f[78] = frame::set_interval as *const (); // 0x270
    f[79] = frame::schedule as *const (); // 0x278
    f[80] = frame::wait as *const (); // 0x280
    f[81] = frame::statistics as *const (); // 0x288
    f[86] = pipeline::create_stream as *const (); // 0x2b0
    f[108] = resource::allocation_info2 as *const (); // 0x360
    f[127] = resource::create_committed3 as *const (); // 0x3f8
    f[133] = resource::create_at_address as *const (); // 0x428
    Table(f)
};

// ============================================================================
// Host-side D3D12 device creation (dual-GPU laptop dGPU selection, enhanced
// barriers multi-adapter retry, adapter metadata, and VRAM tier).
// ============================================================================

static ACTIVE_ADAPTER: std::sync::OnceLock<dxgi::SelectedAdapterInfo> = std::sync::OnceLock::new();
static ADAPTER_VENDOR_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static ADAPTER_DEVICE_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The ids DXGI names, which a DLL before it may have changed (`crate::adapter_ids::told_ids`).
static ADAPTER_TOLD_VENDOR_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static ADAPTER_TOLD_DEVICE_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static ADAPTER_IS_SOFTWARE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WAVE_LANE_COUNT_MIN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(32);

/// PCI vendor ID of the active host GPU adapter (`0` before device creation).
pub(crate) fn adapter_vendor_id() -> u32 {
    ADAPTER_VENDOR_ID.load(std::sync::atomic::Ordering::Relaxed)
}

/// PCI device ID of the active host GPU adapter (`0` before device creation).
pub(crate) fn adapter_device_id() -> u32 {
    ADAPTER_DEVICE_ID.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the active host GPU adapter is an Intel GPU (`VendorId == 0x8086`).
pub(crate) fn is_intel_adapter() -> bool {
    adapter_vendor_id() == 0x8086
}

/// The PCI vendor and device ids DXGI names for the active host GPU adapter (`0` before device
/// creation): [`adapter_vendor_id`]'s and [`adapter_device_id`]'s, except where a DLL before
/// DXGI names another vendor's card.
pub(crate) fn told_adapter_ids() -> crate::adapter_ids::Ids {
    use std::sync::atomic::Ordering::Relaxed;
    (ADAPTER_TOLD_VENDOR_ID.load(Relaxed), ADAPTER_TOLD_DEVICE_ID.load(Relaxed))
}

/// Whether NVIDIA's own libraries (NGX, NVAPI) are to be asked: DXGI names a discrete
/// (non-software) NVIDIA GPU (`VendorId == 0x10DE`). A player who has a DLL name one on another
/// vendor's card does it to have those libraries answered for, so this is no test for what the
/// card's driver needs: [`adapter_vendor_id`] and `Host::is_discrete_nvidia` are.
pub(crate) fn is_discrete_nvidia() -> bool {
    asks_nvidia_libraries(told_adapter_ids().0, ADAPTER_IS_SOFTWARE.load(std::sync::atomic::Ordering::Relaxed))
}

fn asks_nvidia_libraries(told_vendor: u32, software: bool) -> bool {
    told_vendor == 0x10DE && !software
}

#[cfg(test)]
#[test]
fn a_card_dxgi_names_nvidia_keeps_nvidias_libraries() {
    assert!(asks_nvidia_libraries(0x10DE, false));
    assert!(!asks_nvidia_libraries(0x10DE, true));
    for other in [0, 0x1002, 0x8086, 0x1414] {
        assert!(!asks_nvidia_libraries(other, false), "{other:#x}");
    }
}

/// Minimum wave lane count reported by `D3D12_FEATURE_DATA_D3D12_OPTIONS1` (default `32`).
#[allow(dead_code)]
pub(crate) fn wave_lane_count_min() -> u32 {
    WAVE_LANE_COUNT_MIN.load(std::sync::atomic::Ordering::Relaxed)
}

/// Verifies that `device` supports D3D12 enhanced barriers (`D3D12_OPTIONS12.EnhancedBarriersSupported`,
/// `ID3D12Device10`, and `ID3D12GraphicsCommandList7`), allowing multi-adapter startup to skip
/// incompatible adapters (e.g. an older hybrid iGPU) and retry the next hardware GPU.
fn check_enhanced_barriers(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
) -> windows::core::Result<()> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_D3D12_OPTIONS12, D3D12_FEATURE_DATA_D3D12_OPTIONS12, ID3D12Device10,
        ID3D12GraphicsCommandList7,
    };
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_UNSUPPORTED;
    use windows::core::Interface;

    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    // SAFETY: writes `options` of the given size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
            .is_ok()
    };
    if !ok || !options.EnhancedBarriersSupported.as_bool() {
        return Err(windows::core::Error::new(
            DXGI_ERROR_UNSUPPORTED,
            "the host device has no D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported)",
        ));
    }
    device.cast::<ID3D12Device10>()?;
    crate::allocators::closed_list(crate::allocators::DIRECT, device)?
        .cast::<ID3D12GraphicsCommandList7>()
        .map(drop)
}

/// Records the chosen host adapter's vendor/device/software metadata and queries
/// `D3D12_FEATURE_DATA_D3D12_OPTIONS1.WaveLaneCountMin`, forwarding the minimum
/// lane count to `xiaohu_shader::emit::set_wave_lane_count_min`.
fn record_adapter_metadata(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    adapter: Option<&windows::Win32::Graphics::Dxgi::IDXGIAdapter1>,
) -> (u32, u32, u32) {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_D3D12_OPTIONS1, D3D12_FEATURE_DATA_D3D12_OPTIONS1,
    };
    use windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_FLAG_SOFTWARE;

    let (mut vendor_id, mut device_id, mut is_software) = (0u32, 0u32, false);
    if let Some(adapter) = adapter
        && let Ok(desc) = crate::adapter_ids::desc(adapter)
    {
        vendor_id = desc.VendorId;
        device_id = desc.DeviceId;
        is_software = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
    }
    // The player's AMDNR is fed by our FSR: it names an NVIDIA card too, but nothing of NVIDIA's is there.
    let told = adapter
        .filter(|_| !crate::mfg::radeon_tool())
        .and_then(crate::adapter_ids::told_ids)
        .unwrap_or((vendor_id, device_id));
    ADAPTER_TOLD_VENDOR_ID.store(told.0, Relaxed);
    ADAPTER_TOLD_DEVICE_ID.store(told.1, Relaxed);
    ADAPTER_VENDOR_ID.store(vendor_id, Relaxed);
    ADAPTER_DEVICE_ID.store(device_id, Relaxed);
    ADAPTER_IS_SOFTWARE.store(is_software, Relaxed);

    let mut options1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
    // SAFETY: plain D3D12 feature query into `options1`.
    let min_lanes = if unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS1,
                (&raw mut options1).cast(),
                size_of_val(&options1) as u32,
            )
            .is_ok()
    } && options1.WaveLaneCountMin > 0
    {
        options1.WaveLaneCountMin
    } else {
        32
    };
    WAVE_LANE_COUNT_MIN.store(min_lanes, Relaxed);
    xiaohu_shader::emit::set_wave_lane_count_min(min_lanes);
    (vendor_id, device_id, min_lanes)
}

/// The adapter a screen hangs on when none hangs on the card the game renders
/// with: `own` is whether that card has one, `others` every adapter's name and
/// whether it has.
fn screen_elsewhere(own: bool, others: &[(String, bool)]) -> Option<&str> {
    if own {
        return None;
    }
    others.iter().find(|(_, screen)| *screen).map(|(name, _)| name.as_str())
}

/// Says once at startup when Windows has to copy every shown picture over the
/// bus to another adapter (a laptop whose screen hangs on the processor's
/// graphics). DXGI can show that screen as the card's own on such laptops, so
/// silence is no proof.
fn note_screen_elsewhere(adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1) {
    // SAFETY: plain DXGI query on a live adapter.
    if unsafe { adapter.EnumOutputs(0) }.is_ok() {
        return;
    }
    let others: Vec<(String, bool)> = dxgi::ranked_hardware_adapters()
        .into_iter()
        .map(|a| {
            // SAFETY: plain DXGI query on a live adapter.
            let screen = unsafe { a.adapter.EnumOutputs(0) }.is_ok();
            (a.name, screen)
        })
        .collect();
    if let Some(name) = screen_elsewhere(false, &others) {
        tracing::info!(
            screen_on = name,
            "the screen does not hang on the card the game renders with: Windows copies every shown picture, \
             generated ones too, to the other graphics; a laptop's switch to the graphics card alone, or a screen \
             plugged into the card, saves that"
        );
    }
}

/// Creates the host D3D12 device on the highest-priority hardware adapter from
/// [`dxgi::ranked_hardware_adapters`] that supports D3D12 enhanced barriers
/// (`DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE` + discrete-over-iGPU partitioning +
/// `VICTORY_ADAPTER` / `XIAOHU_ADAPTER` override). On hybrid/multi-GPU systems,
/// adapters lacking `EnhancedBarriersSupported` are skipped so the next capable
/// hardware adapter is tried instead of failing startup. Falls back to the
/// default D3D12 adapter only if no enumerated hardware adapter succeeds.
pub fn create_host_device() -> windows::core::Result<(
    windows::Win32::Graphics::Direct3D12::ID3D12Device,
    Option<dxgi::SelectedAdapterInfo>,
)> {
    crate::perf_flags::log_cpu_fast_switches();
    crate::perf_flags::texture_range_bounds();
    crate::perf_flags::log_warm_switches();
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, ID3D12Device};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1,
        IDXGIFactory4,
    };

    let mut device: Option<ID3D12Device> = None;
    let mut info: Option<dxgi::SelectedAdapterInfo> = None;
    let mut last_err: Option<windows::core::Error> = None;

    // SAFETY: D3D12CreateDevice with valid DXGI adapters (or None for fallback).
    unsafe {
        for sel in dxgi::ranked_hardware_adapters() {
            let desc = crate::adapter_ids::desc(&sel.adapter).ok();
            if let Some(ref d) = desc
                && (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0
            {
                continue;
            }
            let vendor = desc.as_ref().map_or(0, |d| d.VendorId);
            let dev_id = desc.as_ref().map_or(0, |d| d.DeviceId);
            let mut candidate: Option<ID3D12Device> = None;
            let created = D3D12CreateDevice(&sel.adapter, D3D_FEATURE_LEVEL_12_0, &mut candidate)
                .and_then(|()| candidate.ok_or_else(windows::core::Error::empty));
            match created {
                Ok(dev) => match check_enhanced_barriers(&dev) {
                    Ok(()) => {
                        let (_, _, min_lanes) = record_adapter_metadata(&dev, Some(&sel.adapter));
                        let selected = dxgi::SelectedAdapterInfo::from_parts(
                            sel.name,
                            sel.dedicated_bytes,
                            sel.luid,
                        );
                        let override_active = dxgi::adapter_override().is_some();
                        tracing::info!(
                            adapter = %selected.name,
                            vendor = format_args!("{vendor:#06x}"),
                            device = format_args!("{dev_id:#06x}"),
                            own_memory_mb = selected.dedicated_mb(),
                            vram_tier = selected.tier.label(),
                            recommended_fg_cap = selected.tier.recommended_fg_cap(),
                            wave_lane_count_min = min_lanes,
                            override_active,
                            "Xiaohu host device: created on high-performance adapter (VICTORY_ADAPTER / XIAOHU_ADAPTER overrides)"
                        );
                        note_screen_elsewhere(&sel.adapter);
                        let _ = ACTIVE_ADAPTER.set(selected.clone());
                        info = Some(selected);
                        device = Some(dev);
                        break;
                    }
                    Err(e) => {
                        tracing::info!(
                            adapter = %sel.name,
                            vendor = format_args!("{vendor:#06x}"),
                            vram_mb = sel.dedicated_bytes >> 20,
                            error = %e,
                            "Xiaohu host device: skipping adapter without enhanced barriers"
                        );
                        last_err = Some(e);
                    }
                },
                Err(e) => {
                    tracing::warn!(
                        adapter = %sel.name,
                        vendor = format_args!("{vendor:#06x}"),
                        vram_mb = sel.dedicated_bytes >> 20,
                        error = %e,
                        "Xiaohu host device: skipping adapter (D3D12CreateDevice failed)"
                    );
                    last_err = Some(e);
                }
            }
        }
        if device.is_none() {
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)
                .map_err(|e| last_err.clone().unwrap_or(e))?;
            let dev = device
                .as_ref()
                .ok_or_else(|| last_err.clone().unwrap_or_else(windows::core::Error::empty))?;
            check_enhanced_barriers(dev).map_err(|e| last_err.unwrap_or(e))?;
            let fallback_adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter1>(dev.GetAdapterLuid()))
                .ok();
            let (vendor, dev_id, min_lanes) =
                record_adapter_metadata(dev, fallback_adapter.as_ref());
            if let Some(ref adapter) = fallback_adapter
                && let Ok(desc) = crate::adapter_ids::desc(adapter)
            {
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end]);
                let selected = dxgi::SelectedAdapterInfo::from_parts(
                    name,
                    desc.DedicatedVideoMemory as u64,
                    desc.AdapterLuid,
                );
                let _ = ACTIVE_ADAPTER.set(selected.clone());
                info = Some(selected);
            }
            tracing::info!(
                vendor = format_args!("{vendor:#06x}"),
                device = format_args!("{dev_id:#06x}"),
                wave_lane_count_min = min_lanes,
                "Xiaohu host device: created on default D3D12 adapter"
            );
        }
    }

    let device = device.ok_or_else(windows::core::Error::empty)?;
    Ok((device, info))
}

/// Returns the metadata for the adapter the host D3D12 device was created on,
/// if created via [`create_host_device`].
pub fn active_adapter() -> Option<&'static dxgi::SelectedAdapterInfo> {
    ACTIVE_ADAPTER.get()
}

/// Returns the detected [`dxgi::VramTier`] for the active host adapter (or queries
/// [`dxgi::detected_vram_tier`] if [`create_host_device`] has not run yet).
pub fn active_vram_tier() -> Option<dxgi::VramTier> {
    if let Some(info) = ACTIVE_ADAPTER.get() {
        return Some(info.tier);
    }
    dxgi::detected_vram_tier().map(|(tier, _)| tier)
}

/// Queries `ID3D12Device::GetDeviceRemovedReason`, returning `Some(hr)` when the
/// device has been removed/hung/reset and `None` while healthy.
pub fn host_device_removed_reason(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
) -> Option<windows::core::HRESULT> {
    // SAFETY: plain COM query on a live D3D12 device.
    let hr = unsafe { device.GetDeviceRemovedReason() };
    hr.err().map(|e| e.code())
}

#[cfg(test)]
mod create_tests {
    use super::*;

    /// What `create` answers and what it leaves in a slot that held something.
    fn asked(parameters: *const u32, iid: *const Iid) -> (HRESULT, bool) {
        let mut out: This = std::ptr::dangling::<u64>().cast();
        let answer = create(std::ptr::null(), parameters, iid, &mut out);
        (answer, out.is_null())
    }

    #[test]
    fn a_refused_device_leaves_null_in_the_callers_slot() {
        let version = CHECKED_VERSION;
        let unknown = guid(0xdead_beef, 0, 0, [0; 8]);
        assert_eq!(asked(std::ptr::null(), &IID), (E_INVALIDARG, true));
        assert_eq!(asked(&version, std::ptr::null()), (E_INVALIDARG, true));
        assert_eq!(asked(&version, &unknown), (E_NOINTERFACE, true));
    }

    #[test]
    fn asking_with_no_slot_only_says_whether_it_would_work() {
        let version = CHECKED_VERSION;
        assert_eq!(create(std::ptr::null(), &version, &IID, std::ptr::null_mut()), S_FALSE);
        assert_eq!(create(std::ptr::null(), std::ptr::null(), &IID, std::ptr::null_mut()), E_INVALIDARG);
    }
}

#[cfg(test)]
mod screen_tests {
    use super::screen_elsewhere;

    #[test]
    fn the_screen_is_elsewhere_only_when_the_card_has_none_and_another_has() {
        let laptop = [("Card".to_owned(), false), ("Processor graphics".to_owned(), true)];
        assert_eq!(screen_elsewhere(false, &laptop), Some("Processor graphics"));
        assert_eq!(screen_elsewhere(true, &laptop), None);
        assert_eq!(screen_elsewhere(false, &[("Card".to_owned(), false)]), None);
        assert_eq!(screen_elsewhere(false, &[]), None);
    }
}
