//! `d3d12_xs.dll`: virtual memory setup, device creation, root signature
//! serialization. The device and everything it creates live in
//! `xiaohu-gpu`.

use std::ffi::c_void;

use xiaohu_gpu::device;
use xiaohu_gpu::object::{HRESULT, Iid, Object};

use crate::{HleExport, HleModule};

/// Device creation; first hands the device the title's general allocator
/// (`XMemAlloc`, which honours the title's hooks) for resource memory.
extern "system" fn create_device(
    adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *const Object,
) -> HRESULT {
    xiaohu_gpu::resource::use_allocator(super::xmem::XMemAlloc, super::xmem::XMemFree);
    xiaohu_gpu::on_failure(host_gpu_failed);
    xiaohu_gpu::on_window_close(super::lifecycle::close_from_window);
    device::create(adapter, parameters, iid, out)
}

/// A host GPU failure ends the run like a crash: reported to the crash log,
/// then the process ends as the console ends a title.
fn host_gpu_failed(what: &str) -> ! {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    super::gameinput::stop_rumble();
    xiaohu_loader::log_crash(&format!("xiaohu: host GPU failure: {what}"));
    let _idle = super::lifecycle::hold_saves_before_exit();
    const DXGI_ERROR_DEVICE_REMOVED: u32 = 0x887A_0005;
    // SAFETY: ends our own process.
    unsafe { TerminateProcess(GetCurrentProcess(), DXGI_ERROR_DEVICE_REMOVED) };
    unreachable!("the process has ended")
}

/// Keeps the host's translations of the title's shaders in `dir` (a
/// folder of the cache) across runs, and its compiled pipelines in
/// `pipelines` (beside it, `<cache>/pipelines`, unless the user names
/// another folder: `XIAOHU_PIPELINE_CACHE_DIR`).
pub fn use_shader_cache(dir: std::path::PathBuf, pipelines: std::path::PathBuf) {
    xiaohu_gpu::pipeline::use_pipeline_cache(pipelines);
    xiaohu_gpu::shader_cache::use_shader_cache(dir);
}

pub use xiaohu_gpu::pipeline::{
    CacheProbe, PreloadOptions, PreloadReport, common_key_count,
    configure_graphics_pipeline_residency, configure_preload_threads, count_blobs_in_cache, export_common_pipelines,
    holding_input, is_two_tier_enabled, preload as preload_pipelines, probe_cache, run_preload_child, intel_preload_enabled,
    render_phases_begin, render_phases_hooked, save_pipeline_cache, stacks_at_stall, wait_until_all_made, warming_up,
};
/// Our own compiled shaders in place of translations, for the run's start and the offline
/// translator.
pub use xiaohu_gpu::shader_replace;

/// Caps implicit swapchain sizing (used when no explicit resolution was requested)
/// so a high-res UI overlay plane does not inflate a default Series S swapchain to 4K.
pub fn set_default_present_cap(width: u32, height: u32) {
    xiaohu_gpu::set_default_present_cap(width, height);
}

/// The title's watchdog heartbeat is at `at`: it is fed while the title's
/// threads wait for pipelines, and a start in which it stands still is said
/// before the watchdog ends the title.
pub fn feed_watchdog_at(at: usize) {
    xiaohu_gpu::pipeline::feed_watchdog_at(at);
    xiaohu_gpu::watch_boot(at);
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "d3d12x",
        dlls: &["d3d12_xs.dll"],
        exports: vec![
            crate::hle_export!("D3D12ConfigureVirtualMemoryX", device::configure_virtual_memory),
            crate::hle_export!("D3D12XboxCreateDevice", create_device),
            crate::hle_export!("D3D12SerializeRootSignature", xiaohu_gpu::root::serialize),
            crate::hle_export!("D3D12SerializeVersionedRootSignature", xiaohu_gpu::root::serialize_versioned),
            // The AMD upscaler's (Series S).
            crate::hle_export!("D3D12CreateRootSignatureDeserializer", xiaohu_gpu::root::create_deserializer),
            // A data import: the title reads the id at this address.
            HleExport {
                name: "IID_ID3D12Device",
                address: (&raw const device::IID) as usize,
            },
        ],
    }
}
