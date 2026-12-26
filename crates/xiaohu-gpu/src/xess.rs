//! Intel XeSS Super Resolution (XeSS-SR) in place of the title's FidelityFX
//! upscaler: the third answer of [`crate::dlss`] alongside NVIDIA DLSS and
//! AMD FSR (`crate::fsr`).
//!
//! `libxess.dll` is loaded dynamically at run time from `xess\` (or an explicit
//! `XIAOHU_XESS_PATH` / `VICTORY_XESS_PATH` / `XIAOHU_XESS_DIR` /
//! `VICTORY_XESS_DIR` directory); nothing of Intel's SDK is linked or shipped
//! in this repository. The C ABI declarations match Intel's public XeSS 3 SDK
//! headers (`xess.h`, `xess_d3d12.h`).
//!
//! XeSS-SR is not thread-safe (`xess_sr_developer_guide_english.md`, "Thread
//! safety"): all SDK calls (`xessD3D12CreateContext`, `xessD3D12Init`,
//! `xessSetVelocityScale`, `xessSetExposureMultiplier`, `xessD3D12Execute`,
//! `xessDestroyContext`) run on a single dedicated worker thread so contexts
//! are created, executed, and destroyed from the same OS thread.

use std::ffi::{CStr, c_char, c_void};
use std::mem::{offset_of, size_of};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use windows::core::Interface;

use crate::dlss::{History, Moves};
use crate::ffx::{self, Header};
use crate::object::This;

/// PCI vendor ID for Intel GPUs (Arc / Iris Xe).
pub const PCI_VENDOR_INTEL: u32 = 0x8086;

const XESS_DLL: &str = "libxess.dll";

// ---------------------------------------------------------------------------
// Intel XeSS C ABI (`xess.h`, `xess_d3d12.h`, pack(8) on x64 Windows)
// ---------------------------------------------------------------------------

pub(crate) type XessContextHandle = *mut c_void;
pub(crate) type XessResult = i32;

pub(crate) const XESS_RESULT_WARNING_NONEXISTING_FOLDER: XessResult = 1;
pub(crate) const XESS_RESULT_WARNING_OLD_DRIVER: XessResult = 2;
pub(crate) const XESS_RESULT_SUCCESS: XessResult = 0;
pub(crate) const XESS_RESULT_ERROR_UNSUPPORTED_DEVICE: XessResult = -1;
pub(crate) const XESS_RESULT_ERROR_UNSUPPORTED_DRIVER: XessResult = -2;
pub(crate) const XESS_RESULT_ERROR_UNINITIALIZED: XessResult = -3;
pub(crate) const XESS_RESULT_ERROR_INVALID_ARGUMENT: XessResult = -4;
pub(crate) const XESS_RESULT_ERROR_DEVICE_OUT_OF_MEMORY: XessResult = -5;
pub(crate) const XESS_RESULT_ERROR_DEVICE: XessResult = -6;
pub(crate) const XESS_RESULT_ERROR_NOT_IMPLEMENTED: XessResult = -7;
pub(crate) const XESS_RESULT_ERROR_INVALID_CONTEXT: XessResult = -8;
pub(crate) const XESS_RESULT_ERROR_OPERATION_IN_PROGRESS: XessResult = -9;
pub(crate) const XESS_RESULT_ERROR_UNSUPPORTED: XessResult = -10;
pub(crate) const XESS_RESULT_ERROR_CANT_LOAD_LIBRARY: XessResult = -11;
pub(crate) const XESS_RESULT_ERROR_WRONG_CALL_ORDER: XessResult = -12;
pub(crate) const XESS_RESULT_ERROR_UNKNOWN: XessResult = -1000;

/// `xess_init_flags_t`.
pub(crate) const XESS_INIT_FLAG_NONE: u32 = 0;
pub(crate) const XESS_INIT_FLAG_HIGH_RES_MV: u32 = 1 << 0;
pub(crate) const XESS_INIT_FLAG_INVERTED_DEPTH: u32 = 1 << 1;
pub(crate) const XESS_INIT_FLAG_EXPOSURE_SCALE_TEXTURE: u32 = 1 << 2;
pub(crate) const XESS_INIT_FLAG_RESPONSIVE_PIXEL_MASK: u32 = 1 << 3;
#[allow(dead_code)]
pub(crate) const XESS_INIT_FLAG_USE_NDC_VELOCITY: u32 = 1 << 4;
#[allow(dead_code)]
pub(crate) const XESS_INIT_FLAG_EXTERNAL_DESCRIPTOR_HEAP: u32 = 1 << 5;
pub(crate) const XESS_INIT_FLAG_LDR_INPUT_COLOR: u32 = 1 << 6;
pub(crate) const XESS_INIT_FLAG_JITTERED_MV: u32 = 1 << 7;
pub(crate) const XESS_INIT_FLAG_ENABLE_AUTOEXPOSURE: u32 = 1 << 8;

/// `xess_logging_level_t`.
const XESS_LOGGING_LEVEL_WARNING: u32 = 2;

/// `xess_quality_settings_t`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum XessQualitySetting {
    UltraPerformance = 100,
    Performance = 101,
    Balanced = 102,
    Quality = 103,
    UltraQuality = 104,
    UltraQualityPlus = 105,
    Aa = 106,
}

impl XessQualitySetting {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::UltraPerformance => "ultra performance",
            Self::Performance => "performance",
            Self::Balanced => "balanced",
            Self::Quality => "quality",
            Self::UltraQuality => "ultra quality",
            Self::UltraQualityPlus => "ultra quality plus",
            Self::Aa => "native AA",
        }
    }

    const fn step_lower(self) -> Option<Self> {
        match self {
            Self::Aa => Some(Self::UltraQualityPlus),
            Self::UltraQualityPlus => Some(Self::UltraQuality),
            Self::UltraQuality => Some(Self::Quality),
            Self::Quality => Some(Self::Balanced),
            Self::Balanced => Some(Self::Performance),
            Self::Performance => Some(Self::UltraPerformance),
            Self::UltraPerformance => None,
        }
    }
}

/// `xess_version_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct XessVersion {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
    pub reserved: u16,
}

impl XessVersion {
    pub(crate) fn is_zero(self) -> bool {
        self.major == 0 && self.minor == 0 && self.patch == 0
    }

    pub(crate) fn format(self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// `xess_2d_t` / `xess_coord_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Xess2d {
    pub x: u32,
    pub y: u32,
}

/// `xess_properties_t`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct XessProperties {
    pub required_descriptor_count: u32,
    pub temp_buffer_heap_size: u64,
    pub temp_texture_heap_size: u64,
}

/// `xess_d3d12_init_params_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct XessD3d12InitParams {
    pub output_resolution: Xess2d,
    pub quality_setting: u32,
    pub init_flags: u32,
    pub creation_node_mask: u32,
    pub visible_node_mask: u32,
    pub temp_buffer_heap: *mut c_void,
    pub buffer_heap_offset: u64,
    pub temp_texture_heap: *mut c_void,
    pub texture_heap_offset: u64,
    pub pipeline_library: *mut c_void,
}

impl Default for XessD3d12InitParams {
    fn default() -> Self {
        Self {
            output_resolution: Xess2d::default(),
            quality_setting: XessQualitySetting::Performance as u32,
            init_flags: XESS_INIT_FLAG_NONE,
            creation_node_mask: 0,
            visible_node_mask: 0,
            temp_buffer_heap: std::ptr::null_mut(),
            buffer_heap_offset: 0,
            temp_texture_heap: std::ptr::null_mut(),
            texture_heap_offset: 0,
            pipeline_library: std::ptr::null_mut(),
        }
    }
}

/// `xess_d3d12_execute_params_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct XessD3d12ExecuteParams {
    pub color_texture: *mut c_void,
    pub velocity_texture: *mut c_void,
    pub depth_texture: *mut c_void,
    pub exposure_scale_texture: *mut c_void,
    pub responsive_pixel_mask_texture: *mut c_void,
    pub output_texture: *mut c_void,
    pub jitter_offset_x: f32,
    pub jitter_offset_y: f32,
    pub exposure_scale: f32,
    pub reset_history: u32,
    pub input_width: u32,
    pub input_height: u32,
    pub input_color_base: Xess2d,
    pub input_motion_vector_base: Xess2d,
    pub input_depth_base: Xess2d,
    pub input_responsive_mask_base: Xess2d,
    pub reserved0: Xess2d,
    pub output_color_base: Xess2d,
    pub descriptor_heap: *mut c_void,
    pub descriptor_heap_offset: u32,
}

impl Default for XessD3d12ExecuteParams {
    fn default() -> Self {
        Self {
            color_texture: std::ptr::null_mut(),
            velocity_texture: std::ptr::null_mut(),
            depth_texture: std::ptr::null_mut(),
            exposure_scale_texture: std::ptr::null_mut(),
            responsive_pixel_mask_texture: std::ptr::null_mut(),
            output_texture: std::ptr::null_mut(),
            jitter_offset_x: 0.0,
            jitter_offset_y: 0.0,
            exposure_scale: 1.0,
            reset_history: 0,
            input_width: 0,
            input_height: 0,
            input_color_base: Xess2d::default(),
            input_motion_vector_base: Xess2d::default(),
            input_depth_base: Xess2d::default(),
            input_responsive_mask_base: Xess2d::default(),
            reserved0: Xess2d::default(),
            output_color_base: Xess2d::default(),
            descriptor_heap: std::ptr::null_mut(),
            descriptor_heap_offset: 0,
        }
    }
}

const _: () = {
    assert!(size_of::<XessVersion>() == 8);
    assert!(size_of::<Xess2d>() == 8);
    assert!(size_of::<XessProperties>() == 24);
    assert!(offset_of!(XessProperties, temp_buffer_heap_size) == 8);
    assert!(offset_of!(XessProperties, temp_texture_heap_size) == 16);

    assert!(size_of::<XessD3d12InitParams>() == 64);
    assert!(offset_of!(XessD3d12InitParams, quality_setting) == 8);
    assert!(offset_of!(XessD3d12InitParams, init_flags) == 12);
    assert!(offset_of!(XessD3d12InitParams, temp_buffer_heap) == 24);
    assert!(offset_of!(XessD3d12InitParams, pipeline_library) == 56);

    assert!(size_of::<XessD3d12ExecuteParams>() == 136);
    assert!(offset_of!(XessD3d12ExecuteParams, output_texture) == 40);
    assert!(offset_of!(XessD3d12ExecuteParams, jitter_offset_x) == 48);
    assert!(offset_of!(XessD3d12ExecuteParams, input_width) == 64);
    assert!(offset_of!(XessD3d12ExecuteParams, descriptor_heap) == 120);
    assert!(offset_of!(XessD3d12ExecuteParams, descriptor_heap_offset) == 128);
};

/// Human-readable name for a `xess_result_t` code (`xess.h`).
pub(crate) fn result_name(result: XessResult) -> &'static str {
    match result {
        XESS_RESULT_SUCCESS => "SUCCESS",
        XESS_RESULT_WARNING_NONEXISTING_FOLDER => "WARNING_NONEXISTING_FOLDER",
        XESS_RESULT_WARNING_OLD_DRIVER => "WARNING_OLD_DRIVER",
        XESS_RESULT_ERROR_UNSUPPORTED_DEVICE => "ERROR_UNSUPPORTED_DEVICE",
        XESS_RESULT_ERROR_UNSUPPORTED_DRIVER => "ERROR_UNSUPPORTED_DRIVER",
        XESS_RESULT_ERROR_UNINITIALIZED => "ERROR_UNINITIALIZED",
        XESS_RESULT_ERROR_INVALID_ARGUMENT => "ERROR_INVALID_ARGUMENT",
        XESS_RESULT_ERROR_DEVICE_OUT_OF_MEMORY => "ERROR_DEVICE_OUT_OF_MEMORY",
        XESS_RESULT_ERROR_DEVICE => "ERROR_DEVICE",
        XESS_RESULT_ERROR_NOT_IMPLEMENTED => "ERROR_NOT_IMPLEMENTED",
        XESS_RESULT_ERROR_INVALID_CONTEXT => "ERROR_INVALID_CONTEXT",
        XESS_RESULT_ERROR_OPERATION_IN_PROGRESS => "ERROR_OPERATION_IN_PROGRESS",
        XESS_RESULT_ERROR_UNSUPPORTED => "ERROR_UNSUPPORTED",
        XESS_RESULT_ERROR_CANT_LOAD_LIBRARY => "ERROR_CANT_LOAD_LIBRARY",
        XESS_RESULT_ERROR_WRONG_CALL_ORDER => "ERROR_WRONG_CALL_ORDER",
        XESS_RESULT_ERROR_UNKNOWN => "ERROR_UNKNOWN",
        _ => "UNKNOWN_CODE",
    }
}

pub(crate) fn result_text(result: XessResult) -> String {
    format!("{result} ({})", result_name(result))
}

// ---------------------------------------------------------------------------
// Dynamic DLL discovery & loading
// ---------------------------------------------------------------------------

type XessLogCallback = unsafe extern "C" fn(message: *const c_char, level: u32);

struct Api {
    _module: usize,
    path: PathBuf,
    sdk_version: XessVersion,
    get_xefx_version: Option<unsafe extern "C" fn(XessContextHandle, *mut XessVersion) -> XessResult>,
    is_optimal_driver: Option<unsafe extern "C" fn(XessContextHandle) -> XessResult>,
    get_properties: Option<unsafe extern "C" fn(XessContextHandle, *const Xess2d, *mut XessProperties) -> XessResult>,
    get_optimal_input_resolution: Option<
        unsafe extern "C" fn(
            XessContextHandle,
            *const Xess2d,
            u32,
            *mut Xess2d,
            *mut Xess2d,
            *mut Xess2d,
        ) -> XessResult,
    >,
    set_velocity_scale: Option<unsafe extern "C" fn(XessContextHandle, f32, f32) -> XessResult>,
    set_exposure_multiplier: Option<unsafe extern "C" fn(XessContextHandle, f32) -> XessResult>,
    set_max_responsive_mask_value: Option<unsafe extern "C" fn(XessContextHandle, f32) -> XessResult>,
    set_logging_callback: Option<unsafe extern "C" fn(XessContextHandle, u32, XessLogCallback) -> XessResult>,
    d3d12_create_context: unsafe extern "C" fn(*mut c_void, *mut XessContextHandle) -> XessResult,
    d3d12_build_pipelines: Option<unsafe extern "C" fn(XessContextHandle, *mut c_void, bool, u32) -> XessResult>,
    d3d12_init: unsafe extern "C" fn(XessContextHandle, *const XessD3d12InitParams) -> XessResult,
    d3d12_execute: unsafe extern "C" fn(XessContextHandle, *mut c_void, *const XessD3d12ExecuteParams) -> XessResult,
    destroy_context: unsafe extern "C" fn(XessContextHandle) -> XessResult,
}

// SAFETY: process-lifetime loaded DLL handle and function pointers.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(Some(0)).collect()
}

unsafe fn proc_addr<T>(module: usize, name: &CStr) -> Option<T> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: caller passes a loaded HMODULE and NUL-terminated export name.
    let f = unsafe { GetProcAddress(module as _, name.as_ptr().cast()) }?;
    // SAFETY: caller matches the exported C function signature in `xess.h` / `xess_d3d12.h`.
    Some(unsafe { std::mem::transmute_copy(&f) })
}

/// Checks whether `base`, `base\bin`, or `base\xess` holds `dll_name`.
pub(crate) fn resolve_dll_in_dir(base: &Path, dll_name: &str) -> Option<PathBuf> {
    for rel in [Path::new(""), Path::new("xess"), Path::new("bin")] {
        let dir = if rel.as_os_str().is_empty() { base.to_path_buf() } else { base.join(rel) };
        if dir.join(dll_name).is_file() {
            return Some(dir);
        }
    }
    None
}

/// Searches explicit env vars (`XIAOHU_XESS_PATH`, `VICTORY_XESS_PATH`,
/// `XIAOHU_XESS_DIR`, `VICTORY_XESS_DIR`) and default `xess\` folders beside
/// the executable, up to two parent directories, and CWD for `dll_name`.
pub(crate) fn find_dll_dir(dll_name: &str) -> Result<(PathBuf, &'static str), String> {
    const ENV_VARS: [&str; 4] = [
        "XIAOHU_XESS_PATH",
        "VICTORY_XESS_PATH",
        "XIAOHU_XESS_DIR",
        "VICTORY_XESS_DIR",
    ];
    let mut explicit_missing: Vec<String> = Vec::new();
    for var in ENV_VARS {
        if let Some(raw) = std::env::var_os(var) {
            let trimmed = raw.to_string_lossy();
            let trimmed = trimmed.trim();
            if trimmed.is_empty() {
                continue;
            }
            let base = PathBuf::from(trimmed);
            if let Some(found) = resolve_dll_in_dir(&base, dll_name) {
                return Ok((found, var));
            }
            explicit_missing.push(format!("{var}={}", base.display()));
        }
    }

    let mut roots: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        if exe_dir.join("xess").join(dll_name).is_file() {
            return Ok((exe_dir.join("xess"), "exe-dir"));
        }
        if exe_dir.join(dll_name).is_file() {
            return Ok((exe_dir.to_path_buf(), "exe-dir"));
        }
        roots.push((exe_dir.to_path_buf(), "exe-dir"));
        let mut parent = exe_dir.parent();
        for _ in 0..2 {
            if let Some(p) = parent {
                roots.push((p.to_path_buf(), "repo-dir"));
                parent = p.parent();
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir()
        && !roots.iter().any(|(r, _)| r == &cwd)
    {
        roots.push((cwd, "cwd"));
    }

    for (root, source) in &roots {
        for sub in [PathBuf::from("xess"), Path::new("xess").join("bin")] {
            let candidate = root.join(&sub);
            if let Some(found) = resolve_dll_in_dir(&candidate, dll_name) {
                return Ok((found, *source));
            }
        }
    }

    if !explicit_missing.is_empty() {
        Err(format!(
            "no {dll_name} found in {} or default xess\\ (run Get-Intel-XeSS.cmd or set XIAOHU_XESS_PATH)",
            explicit_missing.join(", ")
        ))
    } else {
        Err(format!(
            "Intel XeSS runtime not found (no {dll_name} in xess\\; run Get-Intel-XeSS.cmd)"
        ))
    }
}

/// Returns whether the user explicitly asked for XeSS at startup via env var.
fn startup_xess_requested() -> bool {
    let raw = std::env::var("XIAOHU_UPSCALER")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("VICTORY_UPSCALER").ok().filter(|v| !v.trim().is_empty()));
    raw.is_some_and(|v| {
        let t = v.trim();
        t.eq_ignore_ascii_case("xess") || t == "3"
    })
}

/// Returns whether the active host GPU is Intel (`0x8086`).
pub(crate) fn is_intel_gpu() -> bool {
    crate::host::host()
        .and_then(|h| h.adapter_vendor_id())
        .unwrap_or_else(crate::device::adapter_vendor_id)
        == PCI_VENDOR_INTEL
}

// ---------------------------------------------------------------------------
// Dedicated single SDK worker thread
// ---------------------------------------------------------------------------

type SdkJob = Box<dyn FnOnce() + Send>;

thread_local! {
    static ON_SDK_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn spawn_sdk_worker() -> std::io::Result<mpsc::Sender<SdkJob>> {
    let (send, receive) = mpsc::channel::<SdkJob>();
    std::thread::Builder::new()
        .name("xiaohu-xess-sr".into())
        .spawn(move || {
            ON_SDK_THREAD.set(true);
            for job in receive {
                job();
            }
        })?;
    Ok(send)
}

fn try_sdk_with<R: Send + 'static>(
    worker_cell: &OnceLock<mpsc::Sender<SdkJob>>,
    init_lock: &Mutex<()>,
    spawn: impl FnOnce() -> std::io::Result<mpsc::Sender<SdkJob>>,
    call: impl FnOnce() -> R + Send + 'static,
) -> Result<R, &'static str> {
    let worker = if let Some(w) = worker_cell.get() {
        w
    } else {
        let _guard = init_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(w) = worker_cell.get() {
            w
        } else {
            let sender = spawn().map_err(|_| "XeSS-SR SDK worker failed to start")?;
            let _ = worker_cell.set(sender);
            worker_cell
                .get()
                .ok_or("XeSS-SR SDK worker failed to initialize")?
        }
    };
    let (send, receive) = mpsc::sync_channel(1);
    worker
        .send(Box::new(move || {
            let _ = send.send(call());
        }))
        .map_err(|_| "XeSS-SR SDK worker stopped")?;
    receive.recv().map_err(|_| "XeSS-SR SDK call failed")
}

fn try_sdk<R: Send + 'static>(call: impl FnOnce() -> R + Send + 'static) -> Result<R, &'static str> {
    if ON_SDK_THREAD.get() {
        return Ok(call());
    }
    static WORKER: OnceLock<mpsc::Sender<SdkJob>> = OnceLock::new();
    static WORKER_INIT: Mutex<()> = Mutex::new(());
    try_sdk_with(&WORKER, &WORKER_INIT, spawn_sdk_worker, call)
}

/// SDK log callback (first 50 warning/error messages).
unsafe extern "C" fn xess_log_callback(message: *const c_char, level: u32) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if message.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    // SAFETY: SDK guarantees a NUL-terminated UTF-8 string valid for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let kind = match level {
        0 => "debug",
        1 => "info",
        2 => "warning",
        _ => "error",
    };
    tracing::warn!(kind, "XeSS: SDK message: {trimmed}");
}

// ---------------------------------------------------------------------------
// Prepare & lazy/eager load state
// ---------------------------------------------------------------------------

struct Loaded {
    api: Api,
    xefx_version: XessVersion,
    optimal_driver: XessResult,
    source: &'static str,
}

static LOADED: OnceLock<Result<Loaded, String>> = OnceLock::new();
static PREPARED: OnceLock<Result<String, String>> = OnceLock::new();
static REFUSED_RUN: RunRefusal = RunRefusal::new();
static RUNNING_INFO: Mutex<Option<String>> = Mutex::new(None);

/// `XIAOHU_XESS_TRY_AGAIN` (on): XeSS that failed for a moment is not given up
/// for the run ([`RunRefusal`]).
pub(crate) fn tries_again() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_XESS_TRY_AGAIN",
        "VICTORY_XESS_TRY_AGAIN",
        "XeSS is tried again after a failure that need not last",
    )
}

/// Whether XeSS is out of the running. For the run where the card or its
/// driver cannot do it at all. Where a context could not be made in one moment
/// (a new mode's targets beside the old ones, a card without memory) or XeSS
/// failed frame after frame, only until the player picks an upscaler or the
/// title resets its frame for a change of its own ([`try_again`]), and not
/// within [`REFUSED_AGAIN_US`]: the reset that puts another upscaler in its
/// place comes at once. The title is never made to reset its frame for it, as
/// that takes most of a second.
struct RunRefusal {
    /// Keep checking and clearing an old refusal together with publishing a new one.
    change: Mutex<()>,
    now: AtomicBool,
    lasting: AtomicBool,
    /// Failures since it last worked, and when the last one is old enough.
    times: AtomicU32,
    over_us: AtomicU64,
}

const REFUSED_AGAIN_US: u64 = 10_000_000;
/// So many failures without a picture between them, and it is for the run.
const REFUSED_MOST: u32 = 5;

impl RunRefusal {
    const fn new() -> RunRefusal {
        RunRefusal {
            change: Mutex::new(()),
            now: AtomicBool::new(false),
            lasting: AtomicBool::new(false),
            times: AtomicU32::new(0),
            over_us: AtomicU64::new(0),
        }
    }

    fn stands(&self) -> bool {
        // Acquire: with the time and the kind of the refusal it tells of.
        self.now.load(std::sync::atomic::Ordering::Acquire)
    }

    fn refuse(&self, lasting: bool, now_us: u64) {
        let _change = self.change.lock().unwrap_or_else(|e| e.into_inner());
        let times = self.times.fetch_add(1, Relaxed).saturating_add(1);
        if lasting || times >= REFUSED_MOST {
            self.lasting.store(true, Relaxed);
        }
        self.over_us.store(now_us.saturating_add(REFUSED_AGAIN_US), Relaxed);
        self.now.store(true, std::sync::atomic::Ordering::Release);
    }

    fn try_again(&self, now_us: u64) {
        let _change = self.change.lock().unwrap_or_else(|e| e.into_inner());
        if self.stands() && !self.lasting.load(Relaxed) && now_us >= self.over_us.load(Relaxed) {
            self.now.store(false, Relaxed);
        }
    }

    /// It upscaled a picture.
    fn works(&self) {
        if self.times.load(Relaxed) != 0 {
            self.times.store(0, Relaxed);
        }
    }
}

/// The player picked an upscaler, or the title makes its context again: XeSS,
/// refused a while ago for a reason that need not last, is asked once more.
pub(crate) fn try_again() {
    REFUSED_RUN.try_again(crate::host::now_us());
}

/// XeSS has no answer that another try could change.
fn for_good(result: XessResult) -> bool {
    matches!(
        result,
        XESS_RESULT_ERROR_UNSUPPORTED_DEVICE
            | XESS_RESULT_ERROR_UNSUPPORTED_DRIVER
            | XESS_RESULT_ERROR_NOT_IMPLEMENTED
            | XESS_RESULT_ERROR_UNSUPPORTED
            | XESS_RESULT_ERROR_CANT_LOAD_LIBRARY
    )
}

fn load_and_probe() -> &'static Result<Loaded, String> {
    LOADED.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};

        let host = crate::host::host().ok_or_else(|| "no host D3D12 device".to_owned())?;
        let (dir, source) = find_dll_dir(XESS_DLL)?;
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        let path = dir.join(XESS_DLL);
        let w = wide(path.as_os_str());
        // SAFETY: NUL-terminated absolute path to an existing DLL.
        let module = unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() {
            return Err(format!(
                "could not load {} ({})",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        let module = module as usize;
        // SAFETY: loaded `libxess.dll` exporting Intel XeSS C API symbols.
        let api = unsafe {
            let d3d12_create_context = proc_addr(module, c"xessD3D12CreateContext")
                .ok_or_else(|| format!("{} missing xessD3D12CreateContext", path.display()))?;
            let d3d12_init = proc_addr(module, c"xessD3D12Init")
                .ok_or_else(|| format!("{} missing xessD3D12Init", path.display()))?;
            let d3d12_execute = proc_addr(module, c"xessD3D12Execute")
                .ok_or_else(|| format!("{} missing xessD3D12Execute", path.display()))?;
            let destroy_context = proc_addr(module, c"xessDestroyContext")
                .ok_or_else(|| format!("{} missing xessDestroyContext", path.display()))?;
            let get_version =
                proc_addr::<unsafe extern "C" fn(*mut XessVersion) -> XessResult>(module, c"xessGetVersion");
            let mut sdk_version = XessVersion::default();
            if let Some(gv) = get_version {
                let _ = gv(&mut sdk_version);
            }
            Api {
                _module: module,
                path: path.clone(),
                sdk_version,
                get_xefx_version: proc_addr(module, c"xessGetIntelXeFXVersion"),
                is_optimal_driver: proc_addr(module, c"xessIsOptimalDriver"),
                get_properties: proc_addr(module, c"xessGetProperties"),
                get_optimal_input_resolution: proc_addr(module, c"xessGetOptimalInputResolution"),
                set_velocity_scale: proc_addr(module, c"xessSetVelocityScale"),
                set_exposure_multiplier: proc_addr(module, c"xessSetExposureMultiplier"),
                set_max_responsive_mask_value: proc_addr(module, c"xessSetMaxResponsiveMaskValue"),
                set_logging_callback: proc_addr(module, c"xessSetLoggingCallback"),
                d3d12_create_context,
                d3d12_build_pipelines: proc_addr(module, c"xessD3D12BuildPipelines"),
                d3d12_init,
                d3d12_execute,
                destroy_context,
            }
        };

        // Probe device support on the SDK worker thread.
        let device_raw = host.device.as_raw() as usize;
        let create_fn = api.d3d12_create_context;
        let destroy_fn = api.destroy_context;
        let xefx_fn = api.get_xefx_version;
        let opt_fn = api.is_optimal_driver;
        let set_log_fn = api.set_logging_callback;
        let probe = try_sdk(move || {
            let mut ctx: XessContextHandle = std::ptr::null_mut();
            // SAFETY: live process-lifetime host ID3D12Device pointer and valid out-pointer.
            let res = unsafe { create_fn(device_raw as *mut c_void, &mut ctx) };
            if res != XESS_RESULT_SUCCESS || ctx.is_null() {
                return Err(res);
            }
            if let Some(set_log) = set_log_fn {
                // SAFETY: valid XeSS context and static C log callback.
                let _ = unsafe { set_log(ctx, XESS_LOGGING_LEVEL_WARNING, xess_log_callback) };
            }
            let mut xefx = XessVersion::default();
            if let Some(f) = xefx_fn {
                // SAFETY: live XeSS context handle.
                let _ = unsafe { f(ctx, &mut xefx) };
            }
            // SAFETY: live XeSS context handle.
            let opt = opt_fn.map_or(XESS_RESULT_SUCCESS, |f| unsafe { f(ctx) });
            // SAFETY: probe context has no recorded command lists.
            let _ = unsafe { destroy_fn(ctx) };
            Ok((xefx, opt))
        })
        .map_err(|why| format!("XeSS probe worker unavailable ({why})"))?;

        let (xefx_version, optimal_driver) = match probe {
            Ok(v) => v,
            Err(res) => {
                REFUSED_RUN.refuse(true, crate::host::now_us());
                return Err(format!(
                    "device refused by libxess.dll ({}, SDK {})",
                    result_text(res),
                    api.sdk_version.format()
                ));
            }
        };

        let backend = backend_path_label(xefx_version, is_intel_gpu());
        tracing::info!(
            source,
            path = %api.path.display(),
            sdk_version = %api.sdk_version.format(),
            backend = %backend,
            optimal_driver = %result_text(optimal_driver),
            "XeSS: runtime loaded and device verified"
        );
        Ok(Loaded {
            api,
            xefx_version,
            optimal_driver,
            source,
        })
    })
}

/// Human-readable backend label for XeSS startup / init logs.
///
/// XeSS 2.x (`libxess.dll` 2.0.2+ from XeSS SDK 3.x) retired the XeSS 1.x XeFX
/// library and unconditionally returns `0.0.0` from `xessGetIntelXeFXVersion`
/// even when running Intel's native `igxess2.dll` / XMX backend on Intel Arc
/// GPUs, so `0.0.0` on an Intel adapter must not be labelled cross-vendor DP4a.
pub(crate) fn backend_path_label(xefx: XessVersion, is_intel: bool) -> String {
    if !xefx.is_zero() {
        format!("Intel XeFX {}", xefx.format())
    } else if is_intel {
        "Intel native (XeFX version n/a)".to_owned()
    } else {
        "cross-vendor SM 6.4 / DP4a".to_owned()
    }
}

/// Checks whether Intel XeSS-SR can answer on this host.
///
/// - When `xess\libxess.dll` is absent: returns `Err` without loading any DLL.
/// - When `xess\libxess.dll` is present AND either XeSS was explicitly requested
///   (`XIAOHU_UPSCALER=xess`) or the host GPU is Intel (`0x8086`): loads
///   `libxess.dll` and verifies device support right away so unsupported devices
///   fall back cleanly before the title starts.
/// - On non-Intel cards where XeSS was not requested at startup: leaves
///   `libxess.dll` unloaded (completely inert) while still allowing live F1
///   menu selection to load it on demand.
pub fn prepare() -> Result<String, String> {
    PREPARED
        .get_or_init(|| {
            crate::host::host().ok_or_else(|| "no host D3D12 device".to_owned())?;
            let (dir, source) = find_dll_dir(XESS_DLL)?;
            if startup_xess_requested() || is_intel_gpu() {
                let loaded = load_and_probe().as_ref().map_err(Clone::clone)?;
                let backend = backend_path_label(loaded.xefx_version, is_intel_gpu());
                let drv_note = if loaded.optimal_driver == XESS_RESULT_WARNING_OLD_DRIVER {
                    "; driver warning: old driver"
                } else {
                    ""
                };
                Ok(format!(
                    "XeSS {} ({backend}) at {} ({}{drv_note})",
                    loaded.api.sdk_version.format(),
                    loaded.api.path.display(),
                    loaded.source,
                ))
            } else {
                Ok(format!(
                    "XeSS runtime present at {} ({source}; idle until selected)",
                    dir.join(XESS_DLL).display()
                ))
            }
        })
        .clone()
}

/// True when XeSS-SR is available (library present and not refused by the device).
pub fn ready() -> bool {
    PREPARED.get().is_some_and(Result::is_ok) && !REFUSED_RUN.stands()
}

/// Why XeSS cannot answer in this run; `None` where it can, and before
/// [`prepare`] was asked, when nobody knows yet.
pub(crate) fn why_not() -> Option<String> {
    why_not_of(PREPARED.get(), REFUSED_RUN.stands())
}

fn why_not_of(prepared: Option<&Result<String, String>>, refused: bool) -> Option<String> {
    match prepared? {
        Err(why) => Some(why.clone()),
        Ok(_) if refused => Some("libxess.dll failed on this card during the run".to_owned()),
        Ok(_) => None,
    }
}

#[cfg(test)]
mod why_not_tests {
    use super::why_not_of;

    #[test]
    fn xess_is_called_missing_only_once_it_was_looked_for() {
        assert_eq!(why_not_of(None, false), None);
        assert_eq!(why_not_of(Some(&Ok("XeSS 2.0.2".to_owned())), false), None);
        assert!(why_not_of(Some(&Ok("XeSS 2.0.2".to_owned())), true).is_some());
        assert_eq!(why_not_of(Some(&Err("no file".to_owned())), false).as_deref(), Some("no file"));
    }
}

/// Version string for the F1 menu status line (e.g. `"2.1.0"` or `"3.0.2"`).
pub fn version() -> Option<String> {
    let running = RUNNING_INFO.lock().unwrap_or_else(|e| e.into_inner()).clone();
    running.or_else(|| {
        LOADED
            .get()
            .and_then(|r| r.as_ref().ok())
            .map(|l| l.api.sdk_version.format())
    })
}

// ---------------------------------------------------------------------------
// FFX -> XeSS flag & quality mapping
// ---------------------------------------------------------------------------

/// `FFX_UPSCALE_ENABLE_*` flags (`crates/xiaohu-gpu/src/dlss.rs`).
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

/// Maps Xiaohu's render-to-output scale ratio to Intel's `XessQualitySetting`.
/// Matches `dlss::perf_quality` thresholds so Native / Ultra Quality / Quality /
/// Balanced / Performance / Ultra Performance keep identical render resolutions
/// and comparable GPU cost.
pub(crate) fn quality_for_ratio(ratio: f32) -> XessQualitySetting {
    if ratio >= 0.98 {
        XessQualitySetting::Aa
    } else if ratio >= 0.74 {
        XessQualitySetting::UltraQuality
    } else if ratio >= 0.65 {
        XessQualitySetting::Quality
    } else if ratio >= 0.57 {
        XessQualitySetting::Balanced
    } else if ratio >= 0.49 {
        XessQualitySetting::Performance
    } else {
        XessQualitySetting::UltraPerformance
    }
}

/// Translates FidelityFX create flags + optional exposure / reactive texture
/// presence into Intel `xess_init_flags_t`.
pub(crate) fn map_init_flags(ffx_flags: u32, has_exposure_tex: bool, has_reactive_tex: bool) -> u32 {
    let mut flags = XESS_INIT_FLAG_NONE;
    if ffx_flags & FFX_HDR == 0 {
        flags |= XESS_INIT_FLAG_LDR_INPUT_COLOR;
    }
    if ffx_flags & FFX_DISPLAY_RESOLUTION_MV != 0 {
        flags |= XESS_INIT_FLAG_HIGH_RES_MV;
    }
    if ffx_flags & FFX_DEPTH_INVERTED != 0 {
        flags |= XESS_INIT_FLAG_INVERTED_DEPTH;
    }
    if ffx_flags & FFX_MV_JITTERED != 0 {
        flags |= XESS_INIT_FLAG_JITTERED_MV;
    }
    if ffx_flags & FFX_AUTO_EXPOSURE != 0 || !has_exposure_tex {
        flags |= XESS_INIT_FLAG_ENABLE_AUTOEXPOSURE;
    } else {
        flags |= XESS_INIT_FLAG_EXPOSURE_SCALE_TEXTURE;
    }
    if has_reactive_tex {
        flags |= XESS_INIT_FLAG_RESPONSIVE_PIXEL_MASK;
    }
    flags
}

/// Computes `xessSetExposureMultiplier` from the title's FidelityFX `pre_exposure`.
/// Per XeSS-SR Developer Guide ("Color"): if input color is pre-exposed by `P`,
/// pass `1.0 / P` as the exposure multiplier so XeSS normalises before its AI pass
/// and restores the exact scale on output.
pub(crate) fn exposure_multiplier_for_pre_exposure(pre_exposure: f32) -> f32 {
    if pre_exposure.is_finite() && pre_exposure > 0.0 {
        1.0 / pre_exposure
    } else {
        1.0
    }
}

fn sanitize_jitter(jitter: [f32; 2]) -> [f32; 2] {
    jitter.map(|v| if v.is_finite() { v.clamp(-0.5, 0.5) } else { 0.0 })
}

fn sanitize_mv_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 })
}

// ---------------------------------------------------------------------------
// Context & Generation lifecycle
// ---------------------------------------------------------------------------

struct Generation {
    api: &'static Api,
    ctx: usize,
    output: [u32; 2],
    init_flags: u32,
    quality: XessQualitySetting,
    /// The setting asked for; `quality` is a lower one where the render size
    /// was below what it takes.
    asked: XessQualitySetting,
}

/// Whether a dispatch needs another context than `made` (its creation flags,
/// output size and the setting asked for it). The setting is compared as it
/// was asked: a context made with a lower one is what asking again gives, and
/// was made again at every dispatch.
fn needs_reinit(
    made: (u32, [u32; 2], XessQualitySetting),
    wanted: (u32, [u32; 2], XessQualitySetting),
) -> bool {
    made != wanted
}

// SAFETY: handle is exclusively accessed/destroyed on the single SDK worker thread.
unsafe impl Send for Generation {}
unsafe impl Sync for Generation {}

impl Drop for Generation {
    fn drop(&mut self) {
        let destroy = self.api.destroy_context;
        let ctx = self.ctx;
        match try_sdk(move || {
            // SAFETY: every host list holding this generation has finished running on the GPU.
            unsafe { destroy(ctx as XessContextHandle) }
        }) {
            Ok(XESS_RESULT_SUCCESS) => {}
            Ok(res) => tracing::warn!(result = %result_text(res), "XeSS: xessDestroyContext failed"),
            Err(why) => tracing::warn!(why, "XeSS: could not destroy context on SDK worker"),
        }
        DESTROYED.fetch_add(1, Relaxed);
    }
}

type RefusedKey = ([u32; 2], u32, XessQualitySetting);

/// Frames to wait before retrying a refused XeSS re-init for the same key (~5 s at 60 fps).
const REINIT_RETRY_FRAMES: u64 = 300;

fn should_attempt_reinit(
    refused: Option<(RefusedKey, u64)>,
    asked: RefusedKey,
    frame: u64,
) -> bool {
    match refused {
        Some((key, retry_at)) if key == asked && frame < retry_at => false,
        _ => true,
    }
}

struct Inner {
    generation: Arc<Generation>,
    last_mv_scale: Option<[f32; 2]>,
    last_exp_mult: Option<f32>,
    refused: Option<(RefusedKey, u64)>,
}

/// The XeSS-SR side of a context the title made.
pub(crate) struct Context {
    inner: Mutex<Inner>,
    dispatches: AtomicU64,
    /// Dispatches XeSS failed in a row ([`FAILED_MOST`]).
    failed: AtomicU32,
    history: History,
}

/// So many dispatches failed in a row, about a second of them, and another
/// upscaler takes over: none of them wrote the picture, which stands still.
const FAILED_MOST: u32 = 60;

fn hand_over_after_failure(failed: &AtomicU32, again: impl FnOnce() -> bool) -> bool {
    failed.fetch_add(1, Relaxed).saturating_add(1) == FAILED_MOST && again()
}

/// Why no context was made, and whether that is for good ([`for_good`]).
#[derive(Debug)]
struct NotMade {
    why: String,
    lasting: bool,
}

impl NotMade {
    fn call(call: &str, result: XessResult) -> NotMade {
        NotMade { why: format!("{call} failed: {}", result_text(result)), lasting: for_good(result) }
    }

    fn other(why: String) -> NotMade {
        NotMade { why, lasting: false }
    }
}

static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// `ffxCreateContextDescUpscale`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
}

/// `ffxDispatchDescUpscale`.
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    resources: [ffx::Resource; RESOURCE_COUNT],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const RESOURCE_COUNT: usize = 7;
const OUTPUT: usize = 6;
const REQUIRED: [usize; 3] = [0, 1, 2];

fn make_generation(
    loaded: &'static Loaded,
    render: [u32; 2],
    output: [u32; 2],
    init_flags: u32,
    requested_quality: XessQualitySetting,
) -> Result<Arc<Generation>, NotMade> {
    let _zone = xiaohu_tracy::zone!("upscaler: XeSS context");
    let host = crate::host::host().ok_or_else(|| NotMade::other("no host D3D12 device".to_owned()))?;
    let device_raw = host.device.as_raw() as usize;
    let api = &loaded.api;

    host.log_video_memory("right before the XeSS context is made");
    let made = try_sdk(move || -> Result<(usize, XessQualitySetting, Xess2d, Xess2d, Xess2d, XessProperties), NotMade> {
        let mut ctx: XessContextHandle = std::ptr::null_mut();
        // SAFETY: live process-lifetime D3D12 device and valid out-pointer.
        let res = unsafe { (api.d3d12_create_context)(device_raw as *mut c_void, &mut ctx) };
        if res != XESS_RESULT_SUCCESS || ctx.is_null() {
            return Err(NotMade::call("xessD3D12CreateContext", res));
        }
        if let Some(set_log) = api.set_logging_callback {
            // SAFETY: valid XeSS context and static C log callback.
            let _ = unsafe { set_log(ctx, XESS_LOGGING_LEVEL_WARNING, xess_log_callback) };
        }

        let out_res = Xess2d { x: output[0], y: output[1] };
        let mut quality = requested_quality;
        let mut opt = Xess2d::default();
        let mut min = Xess2d::default();
        let mut max = Xess2d::default();
        if let Some(get_opt) = api.get_optimal_input_resolution {
            loop {
                // SAFETY: valid context and output pointers.
                let qres = unsafe { get_opt(ctx, &out_res, quality as u32, &mut opt, &mut min, &mut max) };
                if qres != XESS_RESULT_SUCCESS {
                    break;
                }
                if (render[0] == 0 || render[0] >= min.x) && (render[1] == 0 || render[1] >= min.y) {
                    break;
                }
                if let Some(lower) = quality.step_lower() {
                    quality = lower;
                } else {
                    break;
                }
            }
        }

        let mut props = XessProperties::default();
        if let Some(get_props) = api.get_properties {
            // SAFETY: valid context and output pointers.
            let _ = unsafe { get_props(ctx, &out_res, &mut props) };
        }

        // Serialize XeSS D3D12 pipeline creation with `igc_lock()` on Intel Arc
        // so it cannot race with background pipeline workers inside `igc-default64.dll`.
        let _igc = crate::intelgen::igc_lock();
        if let Some(build) = api.d3d12_build_pipelines {
            // SAFETY: valid context before xessD3D12Init with identical flags.
            let _ = unsafe { build(ctx, std::ptr::null_mut(), false, init_flags) };
        }

        let init_params = XessD3d12InitParams {
            output_resolution: out_res,
            quality_setting: quality as u32,
            init_flags,
            ..Default::default()
        };
        // SAFETY: valid context and init params.
        let init_res = unsafe { (api.d3d12_init)(ctx, &init_params) };
        drop(_igc);
        if init_res != XESS_RESULT_SUCCESS {
            // SAFETY: clean up failed context immediately on the SDK thread.
            let _ = unsafe { (api.destroy_context)(ctx) };
            return Err(NotMade::call("xessD3D12Init", init_res));
        }

        static FULL_MASK_RANGE: OnceLock<bool> = OnceLock::new();
        if init_flags & XESS_INIT_FLAG_RESPONSIVE_PIXEL_MASK != 0
            && crate::perf_flags::env_bool_default_off(
                &FULL_MASK_RANGE,
                "XIAOHU_XESS_FULL_MASK_RANGE",
                "allow full history rejection at fully responsive XeSS pixels",
            )
        {
            if let Some(set_max) = api.set_max_responsive_mask_value {
                // SAFETY: initialized context on the SDK thread, upper limit in [0, 1].
                let status = unsafe { set_max(ctx, 1.0) };
                tracing::info!(result = %result_text(status), "XeSS: requested responsive mask maximum 1.0");
            } else {
                tracing::warn!("XeSS: responsive mask setter unavailable; using SDK default");
            }
        }

        Ok((ctx as usize, quality, opt, min, max, props))
    });
    host.log_video_memory("right after the XeSS context is made");

    let (ctx, quality, opt, min, max, props) = made
        .map_err(|why| NotMade::other(format!("XeSS context worker unavailable ({why})")))??;
    CREATED.fetch_add(1, Relaxed);

    let backend = backend_path_label(loaded.xefx_version, is_intel_gpu());
    let ver = api.sdk_version.format();
    tracing::info!(
        sdk_version = %ver,
        backend = %backend,
        quality = quality.label(),
        quality_id = quality as u32,
        init_flags = format_args!("{init_flags:#x}"),
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        optimal_input = format_args!("{}x{} (range {}x{}..{}x{})", opt.x, opt.y, min.x, min.y, max.x, max.y),
        temp_buf_mib = props.temp_buffer_heap_size >> 20,
        temp_tex_mib = props.temp_texture_heap_size >> 20,
        descriptors = props.required_descriptor_count,
        "XeSS: upscaler context initialized"
    );
    *RUNNING_INFO.lock().unwrap_or_else(|e| e.into_inner()) = Some(ver);

    Ok(Arc::new(Generation {
        api,
        ctx,
        output,
        init_flags,
        quality,
        asked: requested_quality,
    }))
}

/// Creates a XeSS-SR context for the title's `ffxCreateContextDescUpscale`.
/// Returns `None` if `libxess.dll` is unavailable or initialization fails so
/// [`crate::dlss::create_context`] can fall back cleanly without crashing.
pub(crate) fn create(desc: *const u8) -> Option<Context> {
    // SAFETY: the title's description of this type (`ffxCreateContextDescUpscale`).
    let title = unsafe { desc.cast::<CreateUpscale>().read_unaligned() };
    let loaded = match load_and_probe() {
        Ok(l) => l,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            REFUSED_RUN.refuse(true, crate::host::now_us());
            tracing::warn!(reason = %why, "XeSS: cannot create context; falling back");
            return None;
        }
    };
    let ratio = title.max_render[0] as f32 / title.max_upscale[0].max(1) as f32;
    let quality = quality_for_ratio(ratio);
    // (The title's exposure and mask are not known before its first dispatch;
    // a mask of ours is.)
    let init_flags = map_init_flags(title.flags, false, crate::upscale_mask::for_xess());
    let make = || make_generation(loaded, title.max_render, title.max_upscale, init_flags, quality);
    let made = made_or_again(make, tries_again(), |first| {
        tracing::warn!(
            reason = %first.why,
            "XeSS: a context was not made; once more, with the last one's memory let go (XIAOHU_XESS_TRY_AGAIN)"
        );
        // The title destroyed its last context: the lists that ran it hold it
        // until they are taken back.
        let _ = crate::host::drain_landed(Duration::from_secs(2));
    });
    match made {
        Ok(generation) => Some(Context {
            inner: Mutex::new(Inner {
                generation,
                last_mv_scale: None,
                last_exp_mult: None,
                refused: None,
            }),
            dispatches: AtomicU64::new(0),
            failed: AtomicU32::new(0),
            history: History::default(),
        }),
        Err(no) => {
            REFUSED.fetch_add(1, Relaxed);
            REFUSED_RUN.refuse(no.lasting || !tries_again(), crate::host::now_us());
            tracing::warn!(reason = %no.why, for_good = no.lasting, "XeSS: initialization refused; falling back");
            None
        }
    }
}

/// `make`'s answer; where that is a failure that need not last and `again` is
/// on, its answer to a second call behind `between`.
fn made_or_again<T>(
    make: impl Fn() -> Result<T, NotMade>,
    again: bool,
    between: impl FnOnce(&NotMade),
) -> Result<T, NotMade> {
    match make() {
        Err(first) if again && !first.lasting => {
            between(&first);
            make()
        }
        answer => answer,
    }
}

fn once_failed(result: XessResult) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            result = %result_text(result),
            "XeSS: xessD3D12Execute failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

struct SdkExecute(XessD3d12ExecuteParams);

// SAFETY: synchronous SDK thread call; pointers stay alive while the caller waits.
unsafe impl Send for SdkExecute {}

/// What the card's time in a XeSS upscaler dispatch goes under (`crate::cardzones`).
pub(crate) const CARD_UPSCALING: &str = "layer: XeSS upscaling";

/// `ffxDispatch` on a XeSS context: transitions any inputs not already in
/// `NON_PIXEL_SHADER_RESOURCE` (or output not in `UNORDERED_ACCESS`), runs
/// `xessD3D12Execute`, restores transitions, runs optional NIS sharpening, and
/// feeds frame-generation inputs.
pub(crate) fn dispatch(ctx: &Context, ctx_flags: u32, desc: *const u8, title_list: This, force_reset: bool) -> u32 {
    let _zone = xiaohu_tracy::zone!("upscaler: XeSS dispatch");
    // SAFETY: the title's description of this type (`ffxDispatchDescUpscale`).
    let title = unsafe { desc.cast::<DispatchUpscale>().read_unaligned() };
    let Ok(loaded) = load_and_probe() else {
        SKIPPED.fetch_add(1, Relaxed);
        return ffx::ERROR;
    };

    let dispatch_id = ctx.dispatches.fetch_add(1, Relaxed).wrapping_add(1);
    let mut code = ffx::ERROR;
    let mut ran = false;

    crate::list::with_state_for_upscaler(title_list, |list, state| {
        ran = true;
        crate::cardzones::own(list, "layer: upscaler (XeSS)");
        let named = title.resources.map(|r| r.resource as This);
        let stated = title.resources.map(|r| r.state);
        static STACK_SLOTS: OnceLock<bool> = OnceLock::new();
        let stack = crate::perf_flags::env_bool_default_off(&STACK_SLOTS, "XIAOHU_XESS_STACK_SLOTS", "XeSS stack slots");

        let resolve = |i: usize| match i {
            OUTPUT => crate::dlss::output_resource(list, named[i]),
            _ => crate::dlss::input_resource(list, named[i]),
        };
        let stack_host: [_; RESOURCE_COUNT];
        let heap_host;
        let host = if stack {
            stack_host = std::array::from_fn(resolve);
            stack_host.as_slice()
        } else {
            heap_host = (0..RESOURCE_COUNT).map(resolve).collect::<Vec<_>>();
            heap_host.as_slice()
        };
        let missing: Vec<usize> = REQUIRED.into_iter().chain([OUTPUT]).filter(|&i| host[i].is_none()).collect();
        let mut moves = Moves::default();
        let mut result: Option<(XessResult, Arc<Generation>, bool)> = None;

        if missing.is_empty() {
            let order = crate::dlss::input_order();
            moves = Moves::of(
                &named,
                &stated,
                order,
                |t| crate::resource::host_side(t).is_some(),
                |t| crate::resource::alias_of(t).is_some(),
            );
            moves.go(list, &named, order);
            let color = host[0].unwrap();
            let depth = host[1];
            let vectors = host[2].unwrap();
            let exposure = host[3];
            // Compare XeSS reconstruction without the title's FidelityFX reactive mask.
            static NO_RESPONSIVE_MASK: OnceLock<bool> = OnceLock::new();
            let omit_mask = crate::perf_flags::env_bool_default_off(
                &NO_RESPONSIVE_MASK, "XIAOHU_XESS_NO_RESPONSIVE_MASK", "omit XeSS responsive mask",
            );
            let reactive = host[4].filter(|_| !omit_mask);
            let out = host[OUTPUT].unwrap();
            // The title names no mask: one of ours, whose textures are there
            // before the context is made for it.
            let own = if reactive.is_none() && !omit_mask {
                crate::upscale_mask::xess_mask(title.render)
            } else {
                None
            };

            let desired_flags = map_init_flags(ctx_flags, exposure.is_some(), reactive.is_some() || own.is_some());
            let ratio = title.render[0] as f32 / title.upscale[0].max(1) as f32;
            let desired_quality = quality_for_ratio(ratio);

            let safe_jitter = sanitize_jitter(title.jitter);
            let mv_scale = sanitize_mv_scale(title.vectors_scale);
            let exp_mult = exposure_multiplier_for_pre_exposure(title.pre_exposure);

            let mut inner = ctx.inner.lock().unwrap_or_else(|e| e.into_inner());
            let made_for = (inner.generation.init_flags, inner.generation.output, inner.generation.asked);
            let needs_reinit = needs_reinit(made_for, (desired_flags, title.upscale, desired_quality));
            let asked_key = (title.upscale, desired_flags, desired_quality);
            let now_frame = crate::frame::current();
            let mut reinitialized = false;
            if needs_reinit && should_attempt_reinit(inner.refused, asked_key, now_frame) {
                match make_generation(loaded, title.render, title.upscale, desired_flags, desired_quality) {
                    Ok(gen_new) => {
                        inner.generation = gen_new;
                        inner.last_mv_scale = None;
                        inner.last_exp_mult = None;
                        inner.refused = None;
                        reinitialized = true;
                    }
                    Err(no) => {
                        REFUSED.fetch_add(1, Relaxed);
                        inner.refused = Some((asked_key, now_frame.saturating_add(REINIT_RETRY_FRAMES).max(1)));
                        tracing::warn!(
                            reason = %no.why,
                            retry_frames = REINIT_RETRY_FRAMES,
                            "XeSS: re-init refused; keeping previous context until retry"
                        );
                    }
                }
            }

            let generation = inner.generation.clone();
            let set_velocity = (inner.last_mv_scale != Some(mv_scale)).then_some(mv_scale);
            let set_exp_mult = (inner.last_exp_mult != Some(exp_mult)).then_some(exp_mult);
            inner.last_mv_scale = Some(mv_scale);
            inner.last_exp_mult = Some(exp_mult);
            drop(inner);

            // (With the switch off no time passes: only a missed dispatch counts.)
            let now_us = if crate::dlss::history_gap() { crate::host::now_us() } else { 0 };
            let reset = ctx.history.needs_reset_at(
                dispatch_id,
                title.reset != 0
                    || force_reset
                    || (reinitialized && crate::dlss::upscaler_reset_enabled()),
                now_us,
            );
            list.leave_mesh();
            crate::barriers::drop_covered::opaque(list);
            crate::barriers::dirty_stages::mark_all(list);
            let safe_pre_exp = if title.pre_exposure.is_finite() && title.pre_exposure > 0.0 {
                title.pre_exposure
            } else {
                1.0
            };
            let sanitized_color =
                crate::upscale_sanitize::record(list, state, color, title.render, safe_pre_exp, "XeSS");
            let color_raw = sanitized_color.as_ref().map_or(color.as_raw(), Interface::as_raw);
            let own_mask = own.map(|own| {
                own.record(
                    list,
                    state,
                    &crate::upscale_mask::Inputs {
                        depth,
                        vectors,
                        scale: mv_scale,
                        plain: ctx_flags & (FFX_DEPTH_INVERTED | FFX_DISPLAY_RESOLUTION_MV | FFX_MV_JITTERED)
                            == FFX_DEPTH_INVERTED,
                        follows: !reset,
                    },
                )
            });
            let mask = reactive.or(own_mask.as_ref().map(crate::upscale_mask::Mask::texture));
            let exec = SdkExecute(XessD3d12ExecuteParams {
                color_texture: color_raw,
                velocity_texture: vectors.as_raw(),
                depth_texture: depth.map_or(std::ptr::null_mut(), Interface::as_raw),
                exposure_scale_texture: if generation.init_flags & XESS_INIT_FLAG_EXPOSURE_SCALE_TEXTURE != 0 {
                    exposure.map_or(std::ptr::null_mut(), Interface::as_raw)
                } else {
                    std::ptr::null_mut()
                },
                responsive_pixel_mask_texture: if generation.init_flags & XESS_INIT_FLAG_RESPONSIVE_PIXEL_MASK != 0 {
                    mask.map_or(std::ptr::null_mut(), Interface::as_raw)
                } else {
                    std::ptr::null_mut()
                },
                output_texture: out.as_raw(),
                jitter_offset_x: safe_jitter[0],
                jitter_offset_y: safe_jitter[1],
                exposure_scale: 1.0,
                reset_history: u32::from(reset),
                input_width: title.render[0],
                input_height: title.render[1],
                ..Default::default()
            });

            crate::cardzones::own(list, CARD_UPSCALING);
            let api = generation.api;
            let ctx_raw = generation.ctx;
            let list_raw = list.list.as_raw() as usize;
            let res = try_sdk(move || {
                let exec = exec;
                let h = ctx_raw as XessContextHandle;
                // SAFETY: live XeSS context on SDK thread, open host command list, live host resources.
                unsafe {
                    if let Some([vx, vy]) = set_velocity
                        && let Some(set_v) = api.set_velocity_scale
                    {
                        let _ = set_v(h, vx, vy);
                    }
                    if let Some(m) = set_exp_mult
                        && let Some(set_e) = api.set_exposure_multiplier
                    {
                        let _ = set_e(h, m);
                    }
                    (api.d3d12_execute)(h, list_raw as *mut c_void, &exec.0)
                }
            })
            .unwrap_or_else(|why| {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!(why, "XeSS: SDK worker unavailable during execute (said once)");
                }
                -1000
            });
            drop(sanitized_color);
            ctx.history.ran_at(dispatch_id, res == XESS_RESULT_SUCCESS, now_us);

            static FIRST: AtomicBool = AtomicBool::new(false);
            if !FIRST.swap(true, Relaxed) {
                tracing::info!(
                    render = format_args!("{}x{}", title.render[0], title.render[1]),
                    output = format_args!("{}x{}", title.upscale[0], title.upscale[1]),
                    quality = generation.quality.label(),
                    init_flags = format_args!("{:#x}", generation.init_flags),
                    jitter = format_args!("{:.4} {:.4}", safe_jitter[0], safe_jitter[1]),
                    mv_scale = format_args!("{:.4} {:.4}", mv_scale[0], mv_scale[1]),
                    pre_exposure = title.pre_exposure,
                    exp_mult,
                    has_exposure = exposure.is_some(),
                    omit_mask,
                    has_reactive = reactive.is_some(),
                    own_mask = mask.is_some() && reactive.is_none(),
                    result = %result_text(res),
                    "XeSS: first upscaler dispatch recorded"
                );
            }
            result = Some((res, generation, reset));
        } else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    missing = ?missing,
                    "XeSS: a dispatch recorded nothing; a required resource has no host copy (said once; counted)"
                );
            }
        }

        let Some((res, generation, reset)) = result else { return };
        state.after_foreign(list);
        list.hold(Box::new(generation));
        let restore = |output: bool| {
            for &(i, from, to) in moves.list().iter().rev().filter(|m| (m.0 == OUTPUT) == output) {
                crate::barriers::title_transition(list, named[i] as usize, u32::MAX, to, from);
            }
        };
        // The inputs before frame generation copies depth and motion vectors:
        // the layout they are moved to holds a shader's read, not a copy.
        restore(false);

        if res == XESS_RESULT_SUCCESS {
            EVALUATED.fetch_add(1, Relaxed);
            ctx.failed.store(0, Relaxed);
            REFUSED_RUN.works();
            code = ffx::OK;
            // (Sharpening takes the output in unordered access: put back after.)
            if let Some(out) = host[OUTPUT] {
                crate::sharpen::record(list, state, out.as_raw(), ctx_flags & FFX_HDR != 0);
            }
            restore(true);
            crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth: named[1],
                    vectors: named[2],
                    render: title.render,
                    upscale: title.upscale,
                    vectors_scale: title.vectors_scale,
                    jitter: title.jitter,
                    reset,
                    planes: title.planes,
                    fov: title.fov,
                    depth_inverted: ctx_flags & FFX_DEPTH_INVERTED != 0,
                    vectors_jittered: ctx_flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx_flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
            );
        } else {
            restore(true);
            once_failed(res);
            if hand_over_after_failure(&ctx.failed, tries_again) {
                REFUSED_RUN.refuse(for_good(res), crate::host::now_us());
                tracing::warn!(
                    result = %result_text(res),
                    "XeSS: no picture for {FAILED_MOST} frames in a row; another upscaler takes over (XIAOHU_XESS_TRY_AGAIN)"
                );
            }
        }
        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
    });

    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
    }
    code
}

/// The XeSS part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "XeSS {:.2} dispatched, {:.2} failed, {:.2} skipped; since the start {} contexts made, {} destroyed, {} refused",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        REFUSED.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_making_puts_xess_aside_until_the_next_change_and_not_for_the_run() {
        let run = RunRefusal::new();
        assert!(!run.stands());
        run.refuse(false, 1_000);
        assert!(run.stands());
        // The frame reset that puts another upscaler in its place comes at once.
        run.try_again(1_000 + REFUSED_AGAIN_US - 1);
        assert!(run.stands());
        run.try_again(1_000 + REFUSED_AGAIN_US);
        assert!(!run.stands());
        // Failure after failure, with no picture between them: for the run.
        for _ in 1..REFUSED_MOST {
            assert!(!run.stands());
            run.refuse(false, 0);
            run.try_again(u64::MAX);
        }
        assert!(run.stands());

        // A picture between them starts the count anew.
        let run = RunRefusal::new();
        for _ in 0..REFUSED_MOST * 2 {
            run.refuse(false, 0);
            run.try_again(u64::MAX);
            assert!(!run.stands());
            run.works();
        }
        // A card that cannot do it is not asked again.
        run.refuse(true, 0);
        run.works();
        run.try_again(u64::MAX);
        assert!(run.stands());
    }

    #[test]
    fn execute_handover_is_opt_out_and_counts_consecutive_failures() {
        for again in [false, true] {
            let failed = AtomicU32::new(0);
            for _ in 1..FAILED_MOST {
                assert!(!hand_over_after_failure(&failed, || again));
            }
            failed.store(0, Relaxed); // a successful dispatch
            for n in 1..=FAILED_MOST + 1 {
                assert_eq!(hand_over_after_failure(&failed, || again), again && n == FAILED_MOST);
            }
        }
    }

    #[test]
    fn concurrent_retries_cannot_clear_a_new_permanent_refusal() {
        let run = RunRefusal::new();
        run.refuse(false, 0);
        let start = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    start.wait();
                    run.try_again(REFUSED_AGAIN_US);
                });
            }
            start.wait();
            run.refuse(true, REFUSED_AGAIN_US);
        });
        assert!(run.stands());
    }

    #[test]
    fn a_context_without_memory_is_asked_for_twice_and_an_unsupported_one_once() {
        let run = |again, results: [XessResult; 2]| {
            let calls = std::cell::Cell::new(0usize);
            let between = std::cell::Cell::new(0u32);
            let made = made_or_again(
                || {
                    let result = results[calls.get()];
                    calls.set(calls.get() + 1);
                    if result == XESS_RESULT_SUCCESS { Ok(()) } else { Err(NotMade::call("xessD3D12Init", result)) }
                },
                again,
                |_| between.set(between.get() + 1),
            );
            (made.map_err(|no| no.lasting), calls.get(), between.get())
        };
        let short = XESS_RESULT_ERROR_DEVICE_OUT_OF_MEMORY;
        assert_eq!(run(true, [XESS_RESULT_SUCCESS, short]), (Ok(()), 1, 0));
        assert_eq!(run(true, [short, XESS_RESULT_SUCCESS]), (Ok(()), 2, 1));
        assert_eq!(run(true, [short, short]), (Err(false), 2, 1));
        assert_eq!(run(false, [short, XESS_RESULT_SUCCESS]), (Err(false), 1, 0));
        assert_eq!(run(true, [XESS_RESULT_ERROR_UNSUPPORTED_DEVICE, XESS_RESULT_SUCCESS]), (Err(true), 1, 0));
    }

    #[test]
    fn a_context_made_with_a_lower_setting_is_kept() {
        let output = [1920, 1080];
        // Native was asked for a render size just below the output, and the
        // context was made for the next setting down (`Generation::quality`).
        let made = (0x102, output, XessQualitySetting::Aa);
        assert!(!needs_reinit(made, (0x102, output, quality_for_ratio(1888.0 / 1920.0))));
        assert!(needs_reinit(made, (0x102, output, XessQualitySetting::Quality)));
        assert!(needs_reinit(made, (0x10A, output, XessQualitySetting::Aa)));
        assert!(needs_reinit(made, (0x102, [2560, 1440], XessQualitySetting::Aa)));
    }

    #[test]
    fn quality_mapping_matches_xiaohu_scale_presets() {
        assert_eq!(quality_for_ratio(1.0), XessQualitySetting::Aa);
        assert_eq!(quality_for_ratio(0.98), XessQualitySetting::Aa);
        assert_eq!(quality_for_ratio(0.77), XessQualitySetting::UltraQuality);
        assert_eq!(quality_for_ratio(1968.0 / 2560.0), XessQualitySetting::UltraQuality);
        assert_eq!(quality_for_ratio(2.0 / 3.0), XessQualitySetting::Quality);
        assert_eq!(quality_for_ratio(0.58), XessQualitySetting::Balanced);
        assert_eq!(quality_for_ratio(0.5), XessQualitySetting::Performance);
        assert_eq!(quality_for_ratio(1.0 / 3.0), XessQualitySetting::UltraPerformance);
    }

    #[test]
    fn init_flags_translate_ffx_conventions_cleanly() {
        // HDR + inverted depth + jittered MV + auto exposure + reactive mask.
        let ffx = FFX_HDR | FFX_DEPTH_INVERTED | FFX_MV_JITTERED | FFX_AUTO_EXPOSURE;
        let flags = map_init_flags(ffx, true, true);
        assert_eq!(flags & XESS_INIT_FLAG_LDR_INPUT_COLOR, 0);
        assert_ne!(flags & XESS_INIT_FLAG_INVERTED_DEPTH, 0);
        assert_ne!(flags & XESS_INIT_FLAG_JITTERED_MV, 0);
        assert_ne!(flags & XESS_INIT_FLAG_ENABLE_AUTOEXPOSURE, 0);
        assert_eq!(flags & XESS_INIT_FLAG_EXPOSURE_SCALE_TEXTURE, 0);
        assert_ne!(flags & XESS_INIT_FLAG_RESPONSIVE_PIXEL_MASK, 0);

        // LDR + display-res MV + explicit exposure texture, no reactive mask.
        let ffx2 = FFX_DISPLAY_RESOLUTION_MV;
        let flags2 = map_init_flags(ffx2, true, false);
        assert_ne!(flags2 & XESS_INIT_FLAG_LDR_INPUT_COLOR, 0);
        assert_ne!(flags2 & XESS_INIT_FLAG_HIGH_RES_MV, 0);
        assert_ne!(flags2 & XESS_INIT_FLAG_EXPOSURE_SCALE_TEXTURE, 0);
        assert_eq!(flags2 & XESS_INIT_FLAG_ENABLE_AUTOEXPOSURE, 0);
        assert_eq!(flags2 & XESS_INIT_FLAG_RESPONSIVE_PIXEL_MASK, 0);

        // Missing exposure texture forces auto-exposure even without FFX_AUTO_EXPOSURE.
        let flags3 = map_init_flags(FFX_HDR, false, false);
        assert_ne!(flags3 & XESS_INIT_FLAG_ENABLE_AUTOEXPOSURE, 0);
        assert_eq!(flags3 & XESS_INIT_FLAG_EXPOSURE_SCALE_TEXTURE, 0);
    }

    #[test]
    fn pre_exposure_multiplier_inverts_positive_finite_values() {
        assert!((exposure_multiplier_for_pre_exposure(2.0) - 0.5).abs() < 1e-6);
        assert!((exposure_multiplier_for_pre_exposure(1.0) - 1.0).abs() < 1e-6);
        assert_eq!(exposure_multiplier_for_pre_exposure(0.0), 1.0);
        assert_eq!(exposure_multiplier_for_pre_exposure(-1.0), 1.0);
        assert_eq!(exposure_multiplier_for_pre_exposure(f32::NAN), 1.0);
        assert_eq!(exposure_multiplier_for_pre_exposure(f32::INFINITY), 1.0);
    }

    #[test]
    fn backend_label_distinguishes_intel_xefx_from_cross_vendor() {
        let zero = XessVersion { major: 0, minor: 0, patch: 0, reserved: 0 };
        assert_eq!(backend_path_label(zero, false), "cross-vendor SM 6.4 / DP4a");
        assert_eq!(
            backend_path_label(zero, true),
            "Intel native (XeFX version n/a)"
        );
        assert_eq!(
            backend_path_label(XessVersion { major: 2, minor: 1, patch: 0, reserved: 0 }, true),
            "Intel XeFX 2.1.0"
        );
    }

    #[test]
    fn resolve_dll_finds_direct_xess_and_bin_layouts() {
        let root = std::env::temp_dir().join(format!("xiaohu_xess_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let xess = root.join("xess");
        std::fs::create_dir_all(&xess).unwrap();
        assert_eq!(resolve_dll_in_dir(&root, XESS_DLL), None);
        std::fs::write(xess.join(XESS_DLL), b"").unwrap();
        assert_eq!(resolve_dll_in_dir(&root, XESS_DLL), Some(xess.clone()));
        assert_eq!(resolve_dll_in_dir(&xess, XESS_DLL), Some(xess));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn try_sdk_returns_err_instead_of_panicking_on_spawn_or_worker_failure() {
        let cell = OnceLock::new();
        let lock = Mutex::new(());
        let err = try_sdk_with(
            &cell,
            &lock,
            || Err(std::io::Error::new(std::io::ErrorKind::OutOfMemory, "no thread")),
            || 7u32,
        );
        assert!(err.is_err());
        assert!(cell.get().is_none(), "spawn failure must stay retriable");

        // Dropped receiver simulates a stopped worker without panicking.
        let (dead_tx, dead_rx) = mpsc::channel::<SdkJob>();
        drop(dead_rx);
        let dead_err = try_sdk_with(&cell, &lock, || Ok(dead_tx), || 9u32);
        assert!(dead_err.is_err());

        // Healthy worker executes the closure and returns Ok.
        let ok_cell = OnceLock::new();
        let ok = try_sdk_with(&ok_cell, &lock, spawn_sdk_worker, || 42u32);
        assert_eq!(ok, Ok(42));
    }

    #[test]
    fn reinit_refusal_retries_after_cooldown_and_allows_different_keys() {
        let key_a = ([1920, 1080], 0u32, XessQualitySetting::Balanced);
        let key_b = ([2560, 1440], 0u32, XessQualitySetting::Balanced);
        assert!(should_attempt_reinit(None, key_a, 10));
        let refused = Some((key_a, 10 + REINIT_RETRY_FRAMES));
        assert!(!should_attempt_reinit(refused, key_a, 10));
        assert!(!should_attempt_reinit(refused, key_a, 10 + REINIT_RETRY_FRAMES - 1));
        assert!(should_attempt_reinit(refused, key_a, 10 + REINIT_RETRY_FRAMES));
        assert!(should_attempt_reinit(refused, key_b, 10), "different key is not blocked");
    }
}
