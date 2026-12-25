//! AMD Radeon Anti-Lag 2 (DirectX 12): driver-paced latency reduction on AMD
//! Radeon GPUs (`VendorId == 0x1002`), gated behind `XIAOHU_ANTILAG2=1` (off by
//! default on all GPUs).
//!
//! Implemented directly from AMD's official GPUOpen Anti-Lag 2.0 SDK header
//! (`ffx_antilag2_dx12.h`):
//!
//! - On an AMD hardware adapter when `XIAOHU_ANTILAG2=1`, looks up the driver
//!   library ALREADY loaded into the process by the host D3D12 device via
//!   `GetModuleHandleA("amdxc64.dll")` (never `LoadLibrary*`, never loaded from
//!   the search path or the program folder).
//! - Obtains `IAmdExtAntiLagApi` (`{44085fbe-e839-40c5-bf38-0ebc5ab4d0a6}`) via
//!   the driver's exported `AmdExtD3DCreateInterface` factory and validates the
//!   returned COM pointer, vtable pointer, and required vtable slots before
//!   issuing the initial `APIData_v1` (`eMode = 2`, disabled) handshake.
//! - Calls `Update(enabled, maxFPS)` once per game tick right before the title
//!   samples input (`apps/xiaohu/src/hooks.rs::ingame_ticking`, the same point
//!   as NVIDIA Reflex's pre-tick sleep, per the Anti-Lag 2 SDK README). Passes
//!   the frame rate asked for (`crate::frame::asked_fps()`, `0` when uncapped)
//!   so Anti-Lag 2 and Xiaohu's present-side FPS cap pacer do not fight.
//! - When Xiaohu's own frame-generation presenter (`crate::dlssfg`) is active,
//!   calls `MarkEndOfFrameRendering` after rendering/interpolation command lists
//!   are submitted and `SetFrameGenFrameType(interpolated)` right before each
//!   `IDXGISwapChain::Present` call (`true` for generated frames, `false` for
//!   real frames).
//! - Any failure (library not loaded, export missing, factory error, null
//!   pointer/vtable, or any non-`S_OK`/`S_FALSE` return code at runtime) turns
//!   the feature off for the rest of the run with a single log line and
//!   releases the COM interface cleanly.
//! - On NVIDIA, Intel, software adapters, or when `XIAOHU_ANTILAG2` is not set:
//!   zero library probes and zero driver calls.
//!
//! Interface definitions, GUID, struct layouts, and call protocol follow
//! AMD's Anti-Lag 2.0 SDK (`ffx_antilag2_dx12.h`), which carries this notice:
//!
//! Copyright (c) 2024 Advanced Micro Devices, Inc. All rights reserved.
//! SPDX-License-Identifier: MIT
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//! The above copyright notice and this permission notice shall be included in
//! all copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
//! THE SOFTWARE.

use std::ffi::{CStr, c_char, c_void};
use std::mem::{offset_of, size_of};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::core::Interface;

/// PCI vendor ID for AMD Radeon adapters.
pub const PCI_VENDOR_AMD: u32 = 0x1002;

/// Win32 COM success codes referenced by `ffx_antilag2_dx12.h`.
pub const S_OK: i32 = 0;
pub const S_FALSE: i32 = 1;

/// `APIData_v1::eMode` values (`ffx_antilag2_dx12.h:134, 187`).
pub const MODE_ENABLED: u32 = 1;
pub const MODE_DISABLED: u32 = 2;

/// `APIData_v2::Flags` bit masks (`ffx_antilag2_dx12.h:98-110`, MSVC little-endian bitfield).
pub const FLAG_SIGNAL_FG_FRAME_TYPE: u32 = 1 << 2;
pub const FLAG_IS_INTERPOLATED_FRAME: u32 = 1 << 3;
#[allow(dead_code)]
pub const FLAG_SIGNAL_GET_USER_INPUT_IDX: u32 = 1 << 4;
pub const FLAG_SIGNAL_END_OF_FRAME_IDX: u32 = 1 << 5;

/// Win32 `GUID` / `IID` (`#[repr(C)]`, 16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

/// `MIDL_INTERFACE("44085fbe-e839-40c5-bf38-0ebc5ab4d0a6")` (`ffx_antilag2_dx12.h:65`).
pub const IID_IAMD_EXT_ANTI_LAG_API: Guid = Guid {
    data1: 0x4408_5fbe,
    data2: 0xe839,
    data3: 0x40c5,
    data4: [0xbf, 0x38, 0x0e, 0xbc, 0x5a, 0xb4, 0xd0, 0xa6],
};

/// `IAmdExtAntiLagApi` COM vtable (`ffx_antilag2_dx12.h:65-70`).
///
/// Inherits `IUnknown` (slots 0..=2) followed by `UpdateAntiLagState` (slot 3).
/// Slots are `Option<fn>` so null function pointers are detected safely before
/// any indirect call.
#[repr(C)]
pub struct IAmdExtAntiLagApiVtbl {
    pub query_interface:
        Option<unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32>,
    pub add_ref: Option<unsafe extern "system" fn(*mut c_void) -> u32>,
    pub release: Option<unsafe extern "system" fn(*mut c_void) -> u32>,
    pub update_anti_lag_state: Option<unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32>,
}

/// COM object header for `IAmdExtAntiLagApi`.
#[repr(C)]
pub struct IAmdExtAntiLagApi {
    pub vtbl: *const IAmdExtAntiLagApiVtbl,
}

/// `typedef HRESULT(__cdecl* PFNAmdExtD3DCreateInterface)(IUnknown* pOuter, REFIID riid, void** ppvObject)`
/// (`ffx_antilag2_dx12.h:124`).
pub type PfnAmdExtD3DCreateInterface =
    unsafe extern "C" fn(p_outer: *mut c_void, riid: *const Guid, ppv_object: *mut *mut c_void) -> i32;

/// `AMD::AntiLag2DX12::APIData_v1` (`ffx_antilag2_dx12.h:82-91`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ApiDataV1 {
    pub ui_size: u32,
    pub ui_version: u32,
    pub e_mode: u32,
    pub s_control_str: *const c_char,
    pub ui_control_str_length: u32,
    pub max_fps: u32,
}

/// `AMD::AntiLag2DX12::APIData_v2` (`ffx_antilag2_dx12.h:94-114`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ApiDataV2 {
    pub ui_size: u32,
    pub ui_version: u32,
    pub flags: u32,
    pub ii_frame_idx: u64,
    pub uii_reserved: [u64; 19],
}

// Compile-time ABI verification matching `ffx_antilag2_dx12.h` static_asserts on x86_64.
const _: () = {
    assert!(size_of::<Guid>() == 16);

    assert!(size_of::<ApiDataV1>() == 32);
    assert!(offset_of!(ApiDataV1, ui_size) == 0);
    assert!(offset_of!(ApiDataV1, ui_version) == 4);
    assert!(offset_of!(ApiDataV1, e_mode) == 8);
    assert!(offset_of!(ApiDataV1, s_control_str) == 16);
    assert!(offset_of!(ApiDataV1, ui_control_str_length) == 24);
    assert!(offset_of!(ApiDataV1, max_fps) == 28);

    assert!(size_of::<ApiDataV2>() == 176);
    assert!(offset_of!(ApiDataV2, ui_size) == 0);
    assert!(offset_of!(ApiDataV2, ui_version) == 4);
    assert!(offset_of!(ApiDataV2, flags) == 8);
    assert!(offset_of!(ApiDataV2, ii_frame_idx) == 16);
    assert!(offset_of!(ApiDataV2, uii_reserved) == 24);

    assert!(size_of::<IAmdExtAntiLagApiVtbl>() == 4 * size_of::<usize>());
    assert!(offset_of!(IAmdExtAntiLagApiVtbl, query_interface) == 0);
    assert!(offset_of!(IAmdExtAntiLagApiVtbl, add_ref) == size_of::<usize>());
    assert!(offset_of!(IAmdExtAntiLagApiVtbl, release) == 2 * size_of::<usize>());
    assert!(offset_of!(IAmdExtAntiLagApiVtbl, update_anti_lag_state) == 3 * size_of::<usize>());
};

/// Abstraction over Win32 module and export lookup so unit tests can inject
/// fake factories and verify every failure path without touching `amdxc64.dll`.
pub(crate) trait DriverLoader {
    /// Looks up a driver DLL that is ALREADY loaded in this process.
    /// Must NEVER call `LoadLibrary*`.
    fn get_loaded_module(&self, name: &CStr) -> *mut c_void;

    /// Looks up `AmdExtD3DCreateInterface` from `module`, returning `None` if
    /// missing.
    fn get_create_interface(
        &self,
        module: *mut c_void,
        symbol: &CStr,
    ) -> Option<PfnAmdExtD3DCreateInterface>;
}

struct Win32DriverLoader;

impl DriverLoader for Win32DriverLoader {
    fn get_loaded_module(&self, name: &CStr) -> *mut c_void {
        // SAFETY: `name` is a valid NUL-terminated ASCII C string.
        // `GetModuleHandleA` only returns an already-loaded module handle and
        // never loads any library from disk or the search path.
        unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleA(name.as_ptr().cast()) }
    }

    fn get_create_interface(
        &self,
        module: *mut c_void,
        symbol: &CStr,
    ) -> Option<PfnAmdExtD3DCreateInterface> {
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is non-null (returned by `GetModuleHandleA`) and
        // `symbol` is a valid NUL-terminated ASCII C string. `GetProcAddress`
        // returns `Option<FARPROC>`, so null is rejected by `?` before the
        // function-pointer transmute.
        let proc = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetProcAddress(module, symbol.as_ptr().cast())
        }?;
        // SAFETY: `proc` is verified non-null above and resolves AMD's
        // `AmdExtD3DCreateInterface` (`__cdecl`, 3 params, returns `HRESULT`).
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, PfnAmdExtD3DCreateInterface>(
                proc,
            )
        })
    }
}

/// Startup outcome of the Anti-Lag 2 gate and initialization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartOutcome {
    /// Active on an AMD hardware adapter.
    On,
    /// Not requested (`XIAOHU_ANTILAG2` unset or disabled).
    OffNotAsked,
    /// Requested, but unavailable for the given reason.
    NotAvailable(String),
}

impl StartOutcome {
    /// Single startup log line:
    /// `Anti-Lag 2: on` / `Anti-Lag 2: off (not asked for)` / `Anti-Lag 2: not available (<reason>)`.
    pub fn log_line(&self) -> String {
        match self {
            StartOutcome::On => "Anti-Lag 2: on".to_owned(),
            StartOutcome::OffNotAsked => "Anti-Lag 2: off (not asked for)".to_owned(),
            StartOutcome::NotAvailable(reason) => format!("Anti-Lag 2: not available ({reason})"),
        }
    }
}

/// Parses `XIAOHU_ANTILAG2` / `VICTORY_ANTILAG2`. Off by default on all GPUs.
pub(crate) fn parse_env_enabled(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

fn env_enabled() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let raw = std::env::var("XIAOHU_ANTILAG2")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_ANTILAG2")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        parse_env_enabled(raw.as_deref())
    })
}

/// Converts the frame rate asked for (`crate::frame::asked_fps()`) into Anti-Lag 2's
/// `maxFPS` argument (`0` disables Anti-Lag 2's internal limiter so it does not
/// fight the title's own console frame pacing).
pub(crate) fn effective_max_fps(fps_cap: Option<f64>) -> u32 {
    fps_cap
        .filter(|fps| fps.is_finite() && *fps >= 1.0)
        .map_or(0, |fps| fps.round().clamp(1.0, 1000.0) as u32)
}

/// Releases a raw COM pointer returned by `AmdExtD3DCreateInterface` only if
/// both the pointer, its vtable pointer, and its `Release` slot are non-null.
unsafe fn safe_release(raw_api: *mut c_void) {
    if raw_api.is_null() {
        return;
    }
    let api = raw_api.cast::<IAmdExtAntiLagApi>();
    // SAFETY: caller guarantees `raw_api` came from `AmdExtD3DCreateInterface`.
    let vtbl = unsafe { (*api).vtbl };
    if vtbl.is_null() {
        return;
    }
    // SAFETY: `vtbl` is verified non-null.
    if let Some(release) = unsafe { (*vtbl).release } {
        // SAFETY: COM `IUnknown::Release` on `raw_api`.
        unsafe { release(raw_api) };
    }
}

/// Consecutive `MODE_ENABLED` v1 refusals tolerated before stopping retries
/// until Anti-Lag 2 is toggled off and back on.
const MAX_ENABLE_REFUSALS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ModeState {
    committed: (bool, u32),
    enable_refusals: u32,
    last_enable_refusal_hr: Option<i32>,
}

impl ModeState {
    const fn new() -> Self {
        Self {
            committed: (false, 0),
            enable_refusals: 0,
            last_enable_refusal_hr: None,
        }
    }

    fn capped_refusal_hr(&self) -> Option<i32> {
        (self.enable_refusals >= MAX_ENABLE_REFUSALS)
            .then_some(self.last_enable_refusal_hr)
            .flatten()
    }

    fn clear_refusals(&mut self) {
        self.enable_refusals = 0;
        self.last_enable_refusal_hr = None;
    }
}

struct ActiveInterface {
    /// Non-null COM interface whose vtable and required slots were verified at init.
    api: *mut IAmdExtAntiLagApi,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    update_anti_lag_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    /// Last `(enabled, max_fps)` committed via `APIData_v1` and bounded enable
    /// refusal tracking. Guarded by a tiny mutex so `Update` only needs a shared
    /// read lock on the outer `RwLock` while sleeping in `UpdateAntiLagState(nullptr)`.
    mode: Mutex<ModeState>,
}

// SAFETY: `IAmdExtAntiLagApi` is obtained from the free-threaded `ID3D12Device`
// and explicitly designed by AMD's SDK to be called concurrently from the update
// thread (`Update`), render thread (`MarkEndOfFrameRendering`), and presentation
// thread (`SetFrameGenFrameType`). Lifetime teardown (`Release`) is serialized
// behind the exclusive write lock of `Session::inner`.
unsafe impl Send for ActiveInterface {}
unsafe impl Sync for ActiveInterface {}

#[derive(Clone, Copy)]
struct DeviceContext {
    device: *mut c_void,
    vendor_id: u32,
    is_software: bool,
}

// SAFETY: `device` is the process-lifetime `ID3D12Device*` cleared under the
// exclusive write lock of `Session::inner` in `deinitialize()` / `on_device_lost()`
// before `Host.device` drops.
unsafe impl Send for DeviceContext {}
unsafe impl Sync for DeviceContext {}

struct SessionState {
    device: Option<DeviceContext>,
    iface: Option<ActiveInterface>,
    probed: bool,
    outcome: Option<StartOutcome>,
    disabled_reason: Option<String>,
}

impl SessionState {
    const fn new() -> Self {
        Self {
            device: None,
            iface: None,
            probed: false,
            outcome: None,
            disabled_reason: None,
        }
    }
}

/// Self-contained Anti-Lag 2 session.
///
/// The runtime uses a single global [`Session`]; unit tests instantiate their
/// own isolated `Session` instances with a fake [`DriverLoader`].
pub(crate) struct Session {
    active: AtomicBool,
    /// True only after `Update(true, ...)` has committed `APIData_v1` with
    /// `eMode = MODE_ENABLED`. Gates `APIData_v2` frame-gen markers and
    /// `paces_frames()` so no marker is ever sent while the driver is still in
    /// `MODE_DISABLED` (e.g. during loading screens before the first game tick).
    engaged: AtomicBool,
    probed: AtomicBool,
    has_iface: AtomicBool,
    disable_logged: AtomicBool,
    inner: RwLock<SessionState>,
}

impl Session {
    pub(crate) const fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            engaged: AtomicBool::new(false),
            probed: AtomicBool::new(false),
            has_iface: AtomicBool::new(false),
            disable_logged: AtomicBool::new(false),
            inner: RwLock::new(SessionState::new()),
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(crate) fn is_engaged(&self) -> bool {
        self.engaged.load(Ordering::Acquire)
    }

    fn open_interface(
        loader: &dyn DriverLoader,
        vendor_id: u32,
        is_software: bool,
        device: *mut c_void,
    ) -> Result<ActiveInterface, StartOutcome> {
        // Gate BEFORE any module or export probe:
        // Zero library probes on NVIDIA, Intel, or software adapters.
        if vendor_id != PCI_VENDOR_AMD || is_software {
            return Err(StartOutcome::NotAvailable("not an AMD card".to_owned()));
        }
        if device.is_null() {
            return Err(StartOutcome::NotAvailable("no D3D12 device".to_owned()));
        }

        // Only look up an already-loaded `amdxc64.dll` (never `LoadLibrary`).
        let module = loader.get_loaded_module(c"amdxc64.dll");
        if module.is_null() {
            return Err(StartOutcome::NotAvailable(
                "amdxc64.dll not loaded".to_owned(),
            ));
        }
        let Some(create_iface) = loader.get_create_interface(module, c"AmdExtD3DCreateInterface")
        else {
            return Err(StartOutcome::NotAvailable(
                "AmdExtD3DCreateInterface export missing".to_owned(),
            ));
        };

        let mut raw_api: *mut c_void = std::ptr::null_mut();
        // SAFETY: `device` is a live `ID3D12Device*` (`IUnknown*`), `riid` is a
        // valid `GUID`, and `raw_api` is an initialized null out-pointer.
        let hr = unsafe { create_iface(device, &IID_IAMD_EXT_ANTI_LAG_API, &mut raw_api) };
        if hr != S_OK {
            // SAFETY: releases `raw_api` only if the driver wrote a valid COM pointer.
            unsafe { safe_release(raw_api) };
            return Err(StartOutcome::NotAvailable(format!(
                "AmdExtD3DCreateInterface failed ({:#010x})",
                hr as u32
            )));
        }
        if raw_api.is_null() {
            return Err(StartOutcome::NotAvailable(
                "factory returned null interface".to_owned(),
            ));
        }

        let api = raw_api.cast::<IAmdExtAntiLagApi>();
        // SAFETY: `raw_api` is non-null and was returned with `S_OK` by AMD's factory.
        let vtbl = unsafe { (*api).vtbl };
        if vtbl.is_null() {
            return Err(StartOutcome::NotAvailable(
                "interface has null vtable".to_owned(),
            ));
        }
        // SAFETY: `vtbl` is verified non-null.
        let (release_opt, update_opt) = unsafe { ((*vtbl).release, (*vtbl).update_anti_lag_state) };
        let (Some(release), Some(update_anti_lag_state)) = (release_opt, update_opt) else {
            if let Some(release) = release_opt {
                // SAFETY: `release` slot verified non-null.
                unsafe { release(raw_api) };
            }
            return Err(StartOutcome::NotAvailable(
                "interface vtable missing required method".to_owned(),
            ));
        };

        // Handshake from `ffx_antilag2_dx12.h:131-140`: initialize with `eMode = 2` (disabled).
        let mut init_data = ApiDataV1 {
            ui_size: size_of::<ApiDataV1>() as u32,
            ui_version: 1,
            e_mode: MODE_DISABLED,
            s_control_str: std::ptr::null(),
            ui_control_str_length: 0,
            max_fps: 0,
        };
        // SAFETY: `raw_api` and `update_anti_lag_state` are verified non-null;
        // `init_data` matches `APIData_v1` (32 bytes).
        let hr = unsafe { update_anti_lag_state(raw_api, (&raw mut init_data).cast()) };
        if hr != S_OK {
            // SAFETY: `release` slot verified non-null (`ffx_antilag2_dx12.h:142-145`).
            unsafe { release(raw_api) };
            return Err(StartOutcome::NotAvailable(format!(
                "initial UpdateAntiLagState failed ({:#010x})",
                hr as u32
            )));
        }

        Ok(ActiveInterface {
            api,
            release,
            update_anti_lag_state,
            mode: Mutex::new(ModeState::new()),
        })
    }

    /// Initializes Anti-Lag 2 for `device`. Any prior interface is released
    /// first (supporting device loss / re-create cleanly).
    pub(crate) fn initialize(
        &self,
        loader: &dyn DriverLoader,
        vendor_id: u32,
        is_software: bool,
        asked: bool,
        device: *mut c_void,
    ) -> StartOutcome {
        self.deinitialize();

        let dev_ctx = DeviceContext {
            device,
            vendor_id,
            is_software,
        };

        // Gate BEFORE any module or export probe:
        // Off by default on every card when not asked for.
        if !asked {
            let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
            guard.device = Some(dev_ctx);
            guard.probed = false;
            guard.outcome = Some(StartOutcome::OffNotAsked);
            guard.disabled_reason = None;
            return StartOutcome::OffNotAsked;
        }

        match Self::open_interface(loader, vendor_id, is_software, device) {
            Ok(iface) => {
                let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
                guard.device = Some(dev_ctx);
                guard.iface = Some(iface);
                guard.probed = true;
                guard.outcome = Some(StartOutcome::On);
                guard.disabled_reason = None;
                self.disable_logged.store(false, Ordering::Relaxed);
                self.probed.store(true, Ordering::Release);
                self.has_iface.store(true, Ordering::Release);
                self.engaged.store(false, Ordering::Release);
                self.active.store(true, Ordering::Release);
                StartOutcome::On
            }
            Err(outcome) => {
                let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
                guard.device = Some(dev_ctx);
                guard.iface = None;
                guard.probed = true;
                guard.outcome = Some(outcome.clone());
                guard.disabled_reason = None;
                self.probed.store(true, Ordering::Release);
                self.has_iface.store(false, Ordering::Release);
                self.engaged.store(false, Ordering::Release);
                self.active.store(false, Ordering::Release);
                outcome
            }
        }
    }

    /// Initializes Anti-Lag 2 on demand when toggled on live in the F1 menu
    /// after starting off. Returns `Some(outcome)` on the first probe so the
    /// caller can emit the single startup log line.
    #[cold]
    pub(crate) fn ensure_initialized(&self, loader: &dyn DriverLoader) -> Option<StartOutcome> {
        let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        if guard.iface.is_some() {
            self.engaged.store(false, Ordering::Release);
            self.active.store(true, Ordering::Release);
            return None;
        }
        if guard.probed {
            return None;
        }
        let dev = guard.device?;
        guard.probed = true;
        self.probed.store(true, Ordering::Release);
        match Self::open_interface(loader, dev.vendor_id, dev.is_software, dev.device) {
            Ok(iface) => {
                guard.iface = Some(iface);
                guard.outcome = Some(StartOutcome::On);
                guard.disabled_reason = None;
                self.disable_logged.store(false, Ordering::Relaxed);
                self.has_iface.store(true, Ordering::Release);
                self.engaged.store(false, Ordering::Release);
                self.active.store(true, Ordering::Release);
                Some(StartOutcome::On)
            }
            Err(outcome) => {
                guard.outcome = Some(outcome.clone());
                self.has_iface.store(false, Ordering::Release);
                self.engaged.store(false, Ordering::Release);
                self.active.store(false, Ordering::Release);
                Some(outcome)
            }
        }
    }

    /// Live-disables Anti-Lag 2 from the F1 menu (`APIData_v1` with `eMode = 2`)
    /// while keeping the COM interface open so it can be re-enabled cleanly on
    /// a later frame without re-probing (and resetting any enable refusal cap).
    pub(crate) fn disable_live(&self) {
        self.engaged.store(false, Ordering::SeqCst);
        if !self.active.swap(false, Ordering::SeqCst) {
            return;
        }
        let guard = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        let Some(iface) = guard.iface.as_ref() else {
            return;
        };
        let mut state_err = None;
        {
            let mut mode = iface
                .mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            mode.clear_refusals();
            if mode.committed != (false, 0) {
                let mut data = ApiDataV1 {
                    ui_size: size_of::<ApiDataV1>() as u32,
                    ui_version: 1,
                    e_mode: MODE_DISABLED,
                    s_control_str: std::ptr::null(),
                    ui_control_str_length: 0,
                    max_fps: 0,
                };
                // SAFETY: `iface.api` is live for the duration of `guard`.
                let hr = unsafe { (iface.update_anti_lag_state)(iface.api.cast(), (&raw mut data).cast()) };
                if hr == S_OK {
                    mode.committed = (false, 0);
                } else {
                    state_err = Some(hr);
                }
            }
        }
        drop(guard);
        if let Some(hr) = state_err {
            self.disable_on_error("UpdateAntiLagState(disable)", hr);
        }
    }

    /// Status line for the F1 settings menu, matching `reflex::status()`.
    pub(crate) fn status(&self, wanted: bool, fallback_vendor_id: u32) -> String {
        if !wanted {
            return String::new();
        }
        let guard = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(why) = guard.disabled_reason.as_deref() {
            return xiaohu_core::i18n::format("status.not_there", &[&why]);
        }
        if let Some(StartOutcome::NotAvailable(why)) = guard.outcome.as_ref() {
            return xiaohu_core::i18n::format("status.not_there", &[why]);
        }
        if let Some(iface) = guard.iface.as_ref() {
            let capped_hr = iface
                .mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .capped_refusal_hr();
            if let Some(hr) = capped_hr {
                let why = format!("driver refused Anti-Lag 2 initialization ({:#010x})", hr as u32);
                return xiaohu_core::i18n::format("status.not_there", &[&why]);
            }
        }
        if self.active.load(Ordering::Acquire) {
            return String::new();
        }
        let non_amd = match guard.device {
            Some(dev) => dev.vendor_id != PCI_VENDOR_AMD || dev.is_software,
            None => fallback_vendor_id != 0 && fallback_vendor_id != PCI_VENDOR_AMD,
        };
        if non_amd {
            return xiaohu_core::i18n::format("status.not_there", &[&"not an AMD card"]);
        }
        xiaohu_core::i18n::text("status.reflex_next_frame").to_owned()
    }

    /// Releases the active COM interface (if any) and turns the session off.
    /// Waits for any in-flight `UpdateAntiLagState` call to return first so
    /// `Release()` never races with a driver call.
    pub(crate) fn deinitialize(&self) {
        self.engaged.store(false, Ordering::SeqCst);
        self.active.store(false, Ordering::SeqCst);
        self.probed.store(false, Ordering::SeqCst);
        self.has_iface.store(false, Ordering::SeqCst);
        let taken = {
            let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
            guard.device = None;
            guard.probed = false;
            guard.outcome = None;
            guard.disabled_reason = None;
            guard.iface.take()
        };
        if let Some(iface) = taken {
            // SAFETY: exclusive write lock guarantees no concurrent call into `iface.api`.
            unsafe { (iface.release)(iface.api.cast()) };
        }
    }

    /// Non-blocking device-loss teardown: immediately stops new calls and
    /// releases the COM interface if no thread is currently inside the driver
    /// (otherwise the exiting thread releases it once its call returns).
    pub(crate) fn on_device_lost(&self) {
        self.engaged.store(false, Ordering::SeqCst);
        self.active.store(false, Ordering::SeqCst);
        self.has_iface.store(false, Ordering::SeqCst);
        self.probed.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.inner.try_write() {
            guard.device = None;
            guard.probed = true;
            if let Some(iface) = guard.iface.take() {
                // SAFETY: exclusive write lock acquired; no call is in flight.
                unsafe { (iface.release)(iface.api.cast()) };
            }
        }
    }

    /// Releases a lingering interface after `on_device_lost` or a runtime error
    /// flipped `has_iface` to false while a call was in flight.
    fn release_if_dropped(&self) {
        if !self.has_iface.load(Ordering::SeqCst)
            && let Ok(mut guard) = self.inner.try_write()
            && !self.has_iface.load(Ordering::SeqCst)
            && let Some(iface) = guard.iface.take()
        {
            // SAFETY: exclusive write lock acquired and session dropped its interface.
            unsafe { (iface.release)(iface.api.cast()) };
        }
    }

    /// Disables Anti-Lag 2 for the rest of the run after any runtime error,
    /// logging ONE line explaining why and releasing the COM interface.
    #[cold]
    fn disable_on_error(&self, what: &str, hr: i32) {
        self.engaged.store(false, Ordering::SeqCst);
        self.active.store(false, Ordering::SeqCst);
        self.has_iface.store(false, Ordering::SeqCst);
        self.probed.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.inner.try_write() {
            guard.probed = true;
            guard.disabled_reason = Some(format!("{what} returned {:#010x}", hr as u32));
            if let Some(iface) = guard.iface.take() {
                // SAFETY: exclusive write lock acquired; no call is in flight.
                unsafe { (iface.release)(iface.api.cast()) };
            }
        }
        if !self.disable_logged.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                hresult = format_args!("{:#010x}", hr as u32),
                "Anti-Lag 2: disabled for this run ({what} returned {:#010x})",
                hr as u32
            );
        }
        // Try to release cleanly if no other call is currently blocked inside the driver.
        self.release_if_dropped();
    }

    /// Per-frame `AMD::AntiLag2DX12::Update(context, enabled, max_fps)`
    /// (`ffx_antilag2_dx12.h:172-213`).
    ///
    /// Returns `true` if the update succeeded.
    pub(crate) fn update(&self, enabled: bool, max_fps: u32) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        let guard = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        if !self.active.load(Ordering::Acquire) {
            drop(guard);
            self.release_if_dropped();
            return false;
        }
        let Some(iface) = guard.iface.as_ref() else {
            return false;
        };

        // Only send `APIData_v1` when `(enabled, max_fps)` changes (`ffx_antilag2_dx12.h:179-195`).
        // Settings updates require `S_OK` to commit; consecutive `MODE_ENABLED` refusals retry
        // up to `MAX_ENABLE_REFUSALS` times before capping retries until toggled off and back on.
        let mut state_err = None;
        let mut refused_enable = false;
        {
            let mut mode = iface
                .mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if enabled && mode.committed != (true, max_fps) && mode.capped_refusal_hr().is_some() {
                return false;
            }
            if mode.committed != (enabled, max_fps) {
                let mut data = ApiDataV1 {
                    ui_size: size_of::<ApiDataV1>() as u32,
                    ui_version: 1,
                    e_mode: if enabled { MODE_ENABLED } else { MODE_DISABLED },
                    s_control_str: std::ptr::null(),
                    ui_control_str_length: 0,
                    max_fps,
                };
                // SAFETY: `iface.api` is live for the duration of `guard`; `data` is `APIData_v1`.
                let hr = unsafe { (iface.update_anti_lag_state)(iface.api.cast(), (&raw mut data).cast()) };
                if hr == S_OK {
                    mode.committed = (enabled, max_fps);
                    if enabled {
                        mode.clear_refusals();
                    }
                    self.engaged.store(enabled, Ordering::Release);
                } else if enabled {
                    let was_capped = mode.capped_refusal_hr().is_some();
                    mode.enable_refusals = mode.enable_refusals.saturating_add(1);
                    mode.last_enable_refusal_hr = Some(hr);
                    self.engaged.store(false, Ordering::Release);
                    refused_enable = true;
                    if !was_capped && mode.enable_refusals >= MAX_ENABLE_REFUSALS {
                        tracing::warn!(
                            hresult = format_args!("{:#010x}", hr as u32),
                            attempts = mode.enable_refusals,
                            "Anti-Lag 2: driver refused MODE_ENABLED after {MAX_ENABLE_REFUSALS} attempts; stopping retries until toggled"
                        );
                    }
                } else {
                    state_err = Some(hr);
                }
            }
        }
        if refused_enable {
            return false;
        }
        if let Some(hr) = state_err {
            drop(guard);
            self.disable_on_error("UpdateAntiLagState(v1)", hr);
            return false;
        }

        // Insert the latency-reducing delay (`ffx_antilag2_dx12.h:197-207`).
        // SAFETY: `iface.api` is live for the duration of `guard`; `nullptr` triggers the frame sleep.
        let hr = unsafe { (iface.update_anti_lag_state)(iface.api.cast(), std::ptr::null_mut()) };
        drop(guard);

        if hr != S_OK && hr != S_FALSE {
            self.disable_on_error("UpdateAntiLagState(sleep)", hr);
            return false;
        }
        if !self.has_iface.load(Ordering::Acquire) {
            self.release_if_dropped();
            return false;
        }
        true
    }

    fn send_v2_flags(&self, flags: u32, what: &str) -> bool {
        if !self.active.load(Ordering::Acquire) || !self.engaged.load(Ordering::Acquire) {
            return false;
        }
        let guard = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        if !self.active.load(Ordering::Acquire) || !self.engaged.load(Ordering::Acquire) {
            drop(guard);
            self.release_if_dropped();
            return false;
        }
        let Some(iface) = guard.iface.as_ref() else {
            return false;
        };
        let mut data = ApiDataV2 {
            ui_size: size_of::<ApiDataV2>() as u32,
            ui_version: 2,
            flags,
            ii_frame_idx: 0,
            uii_reserved: [0; 19],
        };
        // SAFETY: `iface.api` is live for the duration of `guard`; `data` is `APIData_v2` (176 bytes).
        let hr = unsafe { (iface.update_anti_lag_state)(iface.api.cast(), (&raw mut data).cast()) };
        drop(guard);

        if hr != S_OK && hr != S_FALSE {
            self.disable_on_error(what, hr);
            return false;
        }
        if !self.has_iface.load(Ordering::Acquire) {
            self.release_if_dropped();
            return false;
        }
        true
    }

    /// `AMD::AntiLag2DX12::MarkEndOfFrameRendering` (`ffx_antilag2_dx12.h:234-239`).
    pub(crate) fn mark_end_of_frame_rendering(&self) -> bool {
        self.send_v2_flags(FLAG_SIGNAL_END_OF_FRAME_IDX, "MarkEndOfFrameRendering")
    }

    /// `AMD::AntiLag2DX12::SetFrameGenFrameType` (`ffx_antilag2_dx12.h:241-247`).
    pub(crate) fn set_frame_gen_frame_type(&self, interpolated: bool) -> bool {
        let mut flags = FLAG_SIGNAL_FG_FRAME_TYPE;
        if interpolated {
            flags |= FLAG_IS_INTERPOLATED_FRAME;
        }
        self.send_v2_flags(flags, "SetFrameGenFrameType")
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.deinitialize();
    }
}

static SESSION: Session = Session::new();
static WANTED: AtomicBool = AtomicBool::new(false);
static WANTED_SET: AtomicBool = AtomicBool::new(false);

fn wanted_now() -> bool {
    if WANTED_SET.load(Ordering::Acquire) {
        WANTED.load(Ordering::Acquire)
    } else {
        env_enabled()
    }
}

/// Sets whether Radeon Anti-Lag 2 is requested (called by `xiaohu-hle::settings`
/// at startup and when toggled live in the F1 menu). Off by default.
pub fn ask(on: bool) {
    WANTED.store(on, Ordering::Release);
    WANTED_SET.store(true, Ordering::Release);
}

/// Status line for the F1 settings menu, matching `reflex::status()`.
pub fn status() -> String {
    SESSION.status(wanted_now(), crate::device::adapter_vendor_id())
}

/// Lifetime guard stored inside `Host` BEFORE its `ID3D12Device` field so
/// Rust's declaration-order drop always calls `IAmdExtAntiLagApi::Release()`
/// before the D3D12 device is released.
pub(crate) struct DeviceGuard;

impl Drop for DeviceGuard {
    fn drop(&mut self) {
        SESSION.deinitialize();
    }
}

/// Initializes Anti-Lag 2 once the host D3D12 device exists and emits the
/// single startup log line (`Anti-Lag 2: on` / `off (not asked for)` /
/// `not available (<reason>)`).
pub(crate) fn on_device_created(
    device: &ID3D12Device,
    vendor_id: u32,
    is_software: bool,
) -> DeviceGuard {
    let outcome = SESSION.initialize(
        &Win32DriverLoader,
        vendor_id,
        is_software,
        wanted_now(),
        device.as_raw(),
    );
    tracing::info!("{}", outcome.log_line());
    DeviceGuard
}

/// Called when `Present` reports `DXGI_ERROR_DEVICE_REMOVED` / `DEVICE_HUNG` /
/// `DEVICE_RESET` so Anti-Lag 2 stops calling into a lost device immediately.
pub(crate) fn on_device_lost() {
    SESSION.on_device_lost();
}

/// Whether Anti-Lag 2 is currently active on this run.
pub fn is_active() -> bool {
    SESSION.is_active()
}

/// Called once per frame on the title's update thread, right before the game
/// tick polls user input (`apps/xiaohu/src/hooks.rs::ingame_ticking`).
pub fn tick_begin() {
    let wanted = wanted_now();
    if !wanted {
        if SESSION.is_active() {
            SESSION.disable_live();
        }
        return;
    }
    if !SESSION.is_active() {
        if !SESSION.probed.load(Ordering::Acquire) || SESSION.has_iface.load(Ordering::Acquire) {
            if let Some(outcome) = SESSION.ensure_initialized(&Win32DriverLoader) {
                tracing::info!("{}", outcome.log_line());
            }
        }
        if !SESSION.is_active() {
            return;
        }
    }
    let _zone = xiaohu_tracy::zone!("Anti-Lag 2: Update before the game tick");
    // The driver's own frame-rate limiter only when asked for (`XIAOHU_ANTILAG2_LIMIT=1`):
    // otherwise 0, as in the SDK's example, and this program's cap paces as always.
    let max_fps = if driver_limit_asked() { effective_max_fps(crate::frame::asked_fps()) } else { 0 };
    let before = std::time::Instant::now();
    SESSION.update(true, max_fps);
    let us = before.elapsed().as_micros() as u64;
    UPDATES.fetch_add(1, Ordering::Relaxed);
    UPDATE_US.fetch_add(us, Ordering::Relaxed);
    UPDATE_LONGEST_US.fetch_max(us, Ordering::Relaxed);
    LAST_MAX_FPS.store(u64::from(max_fps), Ordering::Relaxed);
}

/// Updates, the time spent inside them (the driver's delay) and the frame-generation
/// marks since the last line, for [`line`].
static UPDATES: AtomicU64 = AtomicU64::new(0);
static UPDATE_US: AtomicU64 = AtomicU64::new(0);
static UPDATE_LONGEST_US: AtomicU64 = AtomicU64::new(0);
static LAST_MAX_FPS: AtomicU64 = AtomicU64::new(0);
static MARKS_END: AtomicU64 = AtomicU64::new(0);
static MARKS_REAL: AtomicU64 = AtomicU64::new(0);
static MARKS_GENERATED: AtomicU64 = AtomicU64::new(0);

fn switch(name: &str, default: bool) -> bool {
    match std::env::var(name).ok().map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => true,
        Some("0" | "off" | "false" | "no") => false,
        _ => default,
    }
}

/// `XIAOHU_ANTILAG2_LIMIT=1`: the driver's limiter gets this program's frame-rate cap and
/// this program's own pacing steps aside. Off by default (the SDK's example passes 0).
fn driver_limit_asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| switch("XIAOHU_ANTILAG2_LIMIT", false))
}

/// Which frame-generation marks are sent: bit 0 the end of frame rendering, bit 1 real or
/// generated frame before each present. `XIAOHU_ANTILAG2_FG_MARKS`: `0` none (the default:
/// on a Radeon RX 9060 XT, driver 32.0.32029, sending both held every game tick for 200 ms,
/// 5 frames a second, and without them Anti-Lag 2 ran at the full rate), `1` both, `end`
/// or `type` one of them alone (to find which the driver takes amiss).
fn fg_marks() -> u8 {
    static ASKED: OnceLock<u8> = OnceLock::new();
    *ASKED.get_or_init(|| match std::env::var("XIAOHU_ANTILAG2_FG_MARKS").ok().map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes" | "both") => 3,
        Some("end") => 1,
        Some("type") => 2,
        _ => 0,
    })
}

/// Whether this program's own frame-rate pacing steps aside for the driver's limiter.
pub fn paces_frames() -> bool {
    SESSION.is_engaged() && driver_limit_asked()
}

/// One line with every periodic report while Anti-Lag 2 is active: how often the driver
/// was called before a game tick, how long it held the tick back, and the marks sent.
pub(crate) fn line() {
    let updates = UPDATES.swap(0, Ordering::Relaxed);
    let us = UPDATE_US.swap(0, Ordering::Relaxed);
    let longest = UPDATE_LONGEST_US.swap(0, Ordering::Relaxed);
    let (end, real, generated) = (
        MARKS_END.swap(0, Ordering::Relaxed),
        MARKS_REAL.swap(0, Ordering::Relaxed),
        MARKS_GENERATED.swap(0, Ordering::Relaxed),
    );
    if updates == 0 && end == 0 && real == 0 && generated == 0 {
        return;
    }
    let average = if updates == 0 { 0.0 } else { us as f64 / 1e3 / updates as f64 };
    tracing::info!(
        "  Anti-Lag 2: {updates} updates before a game tick since the last line, {average:.1} ms in the driver on average, \
         the longest {:.1} ms; limiter passed {} (XIAOHU_ANTILAG2_LIMIT={}); marks: end of frame {end}, real frame {real}, \
         generated frame {generated} (XIAOHU_ANTILAG2_FG_MARKS={})",
        longest as f64 / 1e3,
        LAST_MAX_FPS.load(Ordering::Relaxed),
        u8::from(driver_limit_asked()),
        match fg_marks() {
            0 => "0",
            1 => "end",
            2 => "type",
            _ => "1",
        },
    );
}

/// Called once per rendered frame when frame generation is active, after the
/// title's main rendering command lists have been submitted via
/// `ExecuteCommandLists` and before frame generation / `Present` runs.
pub(crate) fn mark_end_of_frame_rendering() {
    if !SESSION.is_engaged() || fg_marks() & 1 == 0 {
        return;
    }
    MARKS_END.fetch_add(1, Ordering::Relaxed);
    SESSION.mark_end_of_frame_rendering();
}

/// Called on the presentation thread immediately before `IDXGISwapChain::Present`
/// while frame generation is active (`interpolated = true` for a generated frame,
/// `false` for a real frame).
pub(crate) fn set_frame_gen_frame_type(interpolated: bool) {
    if !SESSION.is_engaged() || fg_marks() & 2 == 0 {
        return;
    }
    if interpolated { &MARKS_GENERATED } else { &MARKS_REAL }.fetch_add(1, Ordering::Relaxed);
    SESSION.set_frame_gen_frame_type(interpolated);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const PCI_VENDOR_NVIDIA: u32 = 0x10DE;
    const PCI_VENDOR_INTEL: u32 = 0x8086;
    const E_FAIL: i32 = 0x8000_4005u32 as i32;
    const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum RecordedCall {
        V1 {
            ui_size: u32,
            ui_version: u32,
            e_mode: u32,
            control_str_null: bool,
            control_str_len: u32,
            max_fps: u32,
        },
        V2 {
            ui_size: u32,
            ui_version: u32,
            flags: u32,
            frame_idx: u64,
            all_reserved_zero: bool,
        },
        SleepNull,
    }

    #[repr(C)]
    struct FakeComObject {
        vtbl: *const IAmdExtAntiLagApiVtbl,
        releases: AtomicUsize,
        next_hr: Mutex<Vec<i32>>,
        default_hr: i32,
        calls: Mutex<Vec<RecordedCall>>,
    }

    impl FakeComObject {
        fn new(vtbl: *const IAmdExtAntiLagApiVtbl, scripted_hrs: Vec<i32>) -> Box<Self> {
            Box::new(Self {
                vtbl,
                releases: AtomicUsize::new(0),
                next_hr: Mutex::new(scripted_hrs),
                default_hr: S_OK,
                calls: Mutex::new(Vec::new()),
            })
        }

        fn pop_hr(&self) -> i32 {
            let mut q = self.next_hr.lock().unwrap();
            if q.is_empty() {
                self.default_hr
            } else {
                q.remove(0)
            }
        }
    }

    unsafe extern "system" fn fake_release(this: *mut c_void) -> u32 {
        // SAFETY: `this` points to a live `FakeComObject` owned by the test.
        let obj = unsafe { &*this.cast::<FakeComObject>() };
        obj.releases.fetch_add(1, Ordering::SeqCst);
        0
    }

    unsafe extern "system" fn fake_update(this: *mut c_void, data: *mut c_void) -> i32 {
        // SAFETY: `this` points to a live `FakeComObject` owned by the test.
        let obj = unsafe { &*this.cast::<FakeComObject>() };
        let recorded = if data.is_null() {
            RecordedCall::SleepNull
        } else {
            // SAFETY: caller passes either `ApiDataV1` or `ApiDataV2` (both start with `ui_size`, `ui_version`).
            let version = unsafe { *data.cast::<u32>().add(1) };
            match version {
                1 => {
                    // SAFETY: `ApiDataV1`.
                    let v1 = unsafe { &*data.cast::<ApiDataV1>() };
                    RecordedCall::V1 {
                        ui_size: v1.ui_size,
                        ui_version: v1.ui_version,
                        e_mode: v1.e_mode,
                        control_str_null: v1.s_control_str.is_null(),
                        control_str_len: v1.ui_control_str_length,
                        max_fps: v1.max_fps,
                    }
                }
                2 => {
                    // SAFETY: `ApiDataV2`.
                    let v2 = unsafe { &*data.cast::<ApiDataV2>() };
                    RecordedCall::V2 {
                        ui_size: v2.ui_size,
                        ui_version: v2.ui_version,
                        flags: v2.flags,
                        frame_idx: v2.ii_frame_idx,
                        all_reserved_zero: v2.uii_reserved.iter().all(|&x| x == 0),
                    }
                }
                other => panic!("unexpected APIData version {other}"),
            }
        };
        obj.calls.lock().unwrap().push(recorded);
        obj.pop_hr()
    }

    static FULL_VTBL: IAmdExtAntiLagApiVtbl = IAmdExtAntiLagApiVtbl {
        query_interface: None,
        add_ref: None,
        release: Some(fake_release),
        update_anti_lag_state: Some(fake_update),
    };

    static MISSING_UPDATE_VTBL: IAmdExtAntiLagApiVtbl = IAmdExtAntiLagApiVtbl {
        query_interface: None,
        add_ref: None,
        release: Some(fake_release),
        update_anti_lag_state: None,
    };

    static MISSING_RELEASE_VTBL: IAmdExtAntiLagApiVtbl = IAmdExtAntiLagApiVtbl {
        query_interface: None,
        add_ref: None,
        release: None,
        update_anti_lag_state: Some(fake_update),
    };

    /// Test-only fake `AmdExtD3DCreateInterface` state routed via `p_outer`
    /// (since tests pass a pointer to `FakeDeviceEnv` as the `device` pointer).
    struct FakeDeviceEnv {
        factory_hr: i32,
        returned_api: *mut c_void,
        factory_calls: AtomicUsize,
        saw_expected_guid: AtomicBool,
    }

    unsafe extern "C" fn fake_create_interface(
        p_outer: *mut c_void,
        riid: *const Guid,
        ppv_object: *mut *mut c_void,
    ) -> i32 {
        assert!(!p_outer.is_null());
        assert!(!riid.is_null());
        assert!(!ppv_object.is_null());
        // SAFETY: test passes `&mut FakeDeviceEnv` as `device`.
        let env = unsafe { &*p_outer.cast::<FakeDeviceEnv>() };
        env.factory_calls.fetch_add(1, Ordering::SeqCst);
        // SAFETY: `riid` is `&IID_IAMD_EXT_ANTI_LAG_API`.
        let guid_matches = unsafe { *riid == IID_IAMD_EXT_ANTI_LAG_API };
        env.saw_expected_guid.store(guid_matches, Ordering::SeqCst);
        // SAFETY: `ppv_object` is a valid out-pointer.
        unsafe { *ppv_object = env.returned_api };
        env.factory_hr
    }

    struct FakeLoader {
        module_loaded: bool,
        export_present: bool,
        module_probes: AtomicUsize,
        export_probes: AtomicUsize,
    }

    impl FakeLoader {
        fn new(module_loaded: bool, export_present: bool) -> Self {
            Self {
                module_loaded,
                export_present,
                module_probes: AtomicUsize::new(0),
                export_probes: AtomicUsize::new(0),
            }
        }
    }

    impl DriverLoader for FakeLoader {
        fn get_loaded_module(&self, name: &CStr) -> *mut c_void {
            assert_eq!(name, c"amdxc64.dll");
            self.module_probes.fetch_add(1, Ordering::SeqCst);
            if self.module_loaded {
                0x1234usize as *mut c_void
            } else {
                std::ptr::null_mut()
            }
        }

        fn get_create_interface(
            &self,
            module: *mut c_void,
            symbol: &CStr,
        ) -> Option<PfnAmdExtD3DCreateInterface> {
            assert!(!module.is_null());
            assert_eq!(symbol, c"AmdExtD3DCreateInterface");
            self.export_probes.fetch_add(1, Ordering::SeqCst);
            self.export_present
                .then_some(fake_create_interface as PfnAmdExtD3DCreateInterface)
        }
    }

    #[test]
    fn env_switch_defaults_off_and_accepts_truthy_values() {
        assert!(!parse_env_enabled(None));
        assert!(!parse_env_enabled(Some("")));
        assert!(!parse_env_enabled(Some("0")));
        assert!(!parse_env_enabled(Some("off")));
        assert!(!parse_env_enabled(Some("false")));
        assert!(!parse_env_enabled(Some("no")));
        assert!(!parse_env_enabled(Some("2")));
        assert!(parse_env_enabled(Some("1")));
        assert!(parse_env_enabled(Some(" 1 ")));
        assert!(parse_env_enabled(Some("on")));
        assert!(parse_env_enabled(Some("TRUE")));
        assert!(parse_env_enabled(Some("Yes")));
    }

    #[test]
    fn effective_max_fps_maps_uncapped_to_zero_and_clamps_caps() {
        assert_eq!(effective_max_fps(None), 0);
        assert_eq!(effective_max_fps(Some(0.0)), 0);
        assert_eq!(effective_max_fps(Some(-30.0)), 0);
        assert_eq!(effective_max_fps(Some(f64::NAN)), 0);
        assert_eq!(effective_max_fps(Some(f64::INFINITY)), 0);
        assert_eq!(effective_max_fps(Some(30.0)), 30);
        assert_eq!(effective_max_fps(Some(59.94)), 60);
        assert_eq!(effective_max_fps(Some(120.0)), 120);
        assert_eq!(effective_max_fps(Some(1500.0)), 1000);
    }

    #[test]
    fn abi_constants_match_official_header() {
        // MIDL_INTERFACE("44085fbe-e839-40c5-bf38-0ebc5ab4d0a6")
        assert_eq!(IID_IAMD_EXT_ANTI_LAG_API.data1, 0x4408_5fbe);
        assert_eq!(IID_IAMD_EXT_ANTI_LAG_API.data2, 0xe839);
        assert_eq!(IID_IAMD_EXT_ANTI_LAG_API.data3, 0x40c5);
        assert_eq!(
            IID_IAMD_EXT_ANTI_LAG_API.data4,
            [0xbf, 0x38, 0x0e, 0xbc, 0x5a, 0xb4, 0xd0, 0xa6]
        );
        assert_eq!(FLAG_SIGNAL_FG_FRAME_TYPE, 0x04);
        assert_eq!(FLAG_IS_INTERPOLATED_FRAME, 0x08);
        assert_eq!(FLAG_SIGNAL_GET_USER_INPUT_IDX, 0x10);
        assert_eq!(FLAG_SIGNAL_END_OF_FRAME_IDX, 0x20);
    }

    #[test]
    fn gate_matrix_never_probes_non_amd_or_when_not_asked() {
        let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![S_OK]);
        let mut dev = FakeDeviceEnv {
            factory_hr: S_OK,
            returned_api: (&raw mut *fake_obj).cast(),
            factory_calls: AtomicUsize::new(0),
            saw_expected_guid: AtomicBool::new(false),
        };
        let dev_ptr = (&raw mut dev).cast::<c_void>();

        // 1. Not asked -> off on every vendor, zero probes.
        for (vendor, is_sw) in [
            (PCI_VENDOR_AMD, false),
            (PCI_VENDOR_NVIDIA, false),
            (PCI_VENDOR_INTEL, false),
            (PCI_VENDOR_AMD, true),
        ] {
            let loader = FakeLoader::new(true, true);
            let session = Session::new();
            let outcome = session.initialize(&loader, vendor, is_sw, false, dev_ptr);
            assert_eq!(outcome, StartOutcome::OffNotAsked);
            assert_eq!(outcome.log_line(), "Anti-Lag 2: off (not asked for)");
            assert!(!session.is_active());
            assert_eq!(loader.module_probes.load(Ordering::SeqCst), 0);
            assert_eq!(loader.export_probes.load(Ordering::SeqCst), 0);
            assert_eq!(dev.factory_calls.load(Ordering::SeqCst), 0);
        }

        // 2. Asked on NVIDIA, Intel, or software adapter -> not available, ZERO library probes.
        for (vendor, is_sw) in [
            (PCI_VENDOR_NVIDIA, false),
            (PCI_VENDOR_INTEL, false),
            (PCI_VENDOR_AMD, true),
            (0, false),
        ] {
            let loader = FakeLoader::new(true, true);
            let session = Session::new();
            let outcome = session.initialize(&loader, vendor, is_sw, true, dev_ptr);
            assert_eq!(
                outcome,
                StartOutcome::NotAvailable("not an AMD card".to_owned())
            );
            assert_eq!(
                outcome.log_line(),
                "Anti-Lag 2: not available (not an AMD card)"
            );
            assert!(!session.is_active());
            assert_eq!(loader.module_probes.load(Ordering::SeqCst), 0);
            assert_eq!(loader.export_probes.load(Ordering::SeqCst), 0);
            assert_eq!(dev.factory_calls.load(Ordering::SeqCst), 0);
        }

        // 3. Asked on AMD with null device -> not available, ZERO library probes.
        let loader = FakeLoader::new(true, true);
        let session = Session::new();
        let outcome = session.initialize(&loader, PCI_VENDOR_AMD, false, true, std::ptr::null_mut());
        assert_eq!(outcome, StartOutcome::NotAvailable("no D3D12 device".to_owned()));
        assert_eq!(loader.module_probes.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn failure_paths_turn_feature_off_cleanly_without_leaking_or_crashing() {
        // 1. amdxc64.dll not loaded.
        {
            let loader = FakeLoader::new(false, true);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: std::ptr::null_mut(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            let outcome =
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast());
            assert_eq!(
                outcome.log_line(),
                "Anti-Lag 2: not available (amdxc64.dll not loaded)"
            );
            assert!(!session.is_active());
            assert_eq!(loader.module_probes.load(Ordering::SeqCst), 1);
            assert_eq!(loader.export_probes.load(Ordering::SeqCst), 0);
        }

        // 2. AmdExtD3DCreateInterface export missing.
        {
            let loader = FakeLoader::new(true, false);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: std::ptr::null_mut(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            let outcome =
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast());
            assert_eq!(
                outcome.log_line(),
                "Anti-Lag 2: not available (AmdExtD3DCreateInterface export missing)"
            );
            assert!(!session.is_active());
            assert_eq!(loader.export_probes.load(Ordering::SeqCst), 1);
        }

        // 3. Factory refuses interface (E_NOINTERFACE) with null out pointer.
        {
            let loader = FakeLoader::new(true, true);
            let mut dev = FakeDeviceEnv {
                factory_hr: E_NOINTERFACE,
                returned_api: std::ptr::null_mut(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            let outcome =
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast());
            assert_eq!(
                outcome.log_line(),
                "Anti-Lag 2: not available (AmdExtD3DCreateInterface failed (0x80004002))"
            );
            assert!(!session.is_active());
            assert!(dev.saw_expected_guid.load(Ordering::SeqCst));
        }

        // 4. Factory returns error AND still wrote a non-null COM object -> must Release it.
        {
            let loader = FakeLoader::new(true, true);
            let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![]);
            let mut dev = FakeDeviceEnv {
                factory_hr: E_FAIL,
                returned_api: (&raw mut *fake_obj).cast(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            let outcome =
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast());
            assert!(matches!(outcome, StartOutcome::NotAvailable(_)));
            assert!(!session.is_active());
            assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
        }

        // 5. Factory returns S_OK with null interface pointer.
        {
            let loader = FakeLoader::new(true, true);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: std::ptr::null_mut(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            let outcome =
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast());
            assert_eq!(
                outcome.log_line(),
                "Anti-Lag 2: not available (factory returned null interface)"
            );
            assert!(!session.is_active());
        }

        // 6. Factory returns S_OK with null vtable pointer -> no crash.
        {
            let loader = FakeLoader::new(true, true);
            let mut fake_obj = FakeComObject::new(std::ptr::null(), vec![]);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: (&raw mut *fake_obj).cast(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            let outcome =
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast());
            assert_eq!(
                outcome.log_line(),
                "Anti-Lag 2: not available (interface has null vtable)"
            );
            assert!(!session.is_active());
        }

        // 7. Vtable missing `UpdateAntiLagState` -> calls `Release` and turns off.
        {
            let loader = FakeLoader::new(true, true);
            let mut fake_obj = FakeComObject::new(&MISSING_UPDATE_VTBL, vec![]);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: (&raw mut *fake_obj).cast(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            let outcome =
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast());
            assert_eq!(
                outcome.log_line(),
                "Anti-Lag 2: not available (interface vtable missing required method)"
            );
            assert!(!session.is_active());
            assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
        }

        // 8. Vtable missing `Release` -> refuses interface without crashing.
        {
            let loader = FakeLoader::new(true, true);
            let mut fake_obj = FakeComObject::new(&MISSING_RELEASE_VTBL, vec![]);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: (&raw mut *fake_obj).cast(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            let outcome =
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast());
            assert_eq!(
                outcome.log_line(),
                "Anti-Lag 2: not available (interface vtable missing required method)"
            );
            assert!(!session.is_active());
        }

        // 9. Initial `UpdateAntiLagState(eMode=2)` fails -> releases interface and turns off.
        {
            let loader = FakeLoader::new(true, true);
            let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![E_FAIL]);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: (&raw mut *fake_obj).cast(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            let outcome =
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast());
            assert_eq!(
                outcome.log_line(),
                "Anti-Lag 2: not available (initial UpdateAntiLagState failed (0x80004005))"
            );
            assert!(!session.is_active());
            assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn happy_path_protocol_state_caching_fg_markers_and_lifecycle() {
        let loader = FakeLoader::new(true, true);
        // Script: init=S_OK, enable=S_OK, sleep1=S_FALSE (also valid!), sleep2=S_OK, cap60=S_OK, sleep3=S_OK, ...
        let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![S_OK, S_OK, S_FALSE, S_OK, S_OK, S_OK]);
        let mut fake_obj2 = FakeComObject::new(&FULL_VTBL, vec![S_OK]);
        let mut dev = FakeDeviceEnv {
            factory_hr: S_OK,
            returned_api: (&raw mut *fake_obj).cast(),
            factory_calls: AtomicUsize::new(0),
            saw_expected_guid: AtomicBool::new(false),
        };
        let mut dev2 = FakeDeviceEnv {
            factory_hr: S_OK,
            returned_api: (&raw mut *fake_obj2).cast(),
            factory_calls: AtomicUsize::new(0),
            saw_expected_guid: AtomicBool::new(false),
        };

        let session = Session::new();
        // Before init: calls are silent no-ops.
        assert!(!session.update(true, 0));
        assert!(!session.mark_end_of_frame_rendering());
        assert!(!session.set_frame_gen_frame_type(true));

        let outcome =
            session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast());
        assert_eq!(outcome, StartOutcome::On);
        assert_eq!(outcome.log_line(), "Anti-Lag 2: on");
        assert!(session.is_active());
        assert!(dev.saw_expected_guid.load(Ordering::SeqCst));

        // Frame 1: enables Anti-Lag 2 (APIData_v1 eMode=1, maxFPS=0) + sleep(nullptr).
        assert!(session.update(true, 0));
        // Frame 2: same state -> MUST NOT re-send APIData_v1, only sleep(nullptr).
        assert!(session.update(true, 0));
        // Frame 3: FPS cap changes to 60 -> sends APIData_v1 (eMode=1, maxFPS=60) + sleep(nullptr).
        assert!(session.update(true, 60));
        // Frame-gen markers.
        assert!(session.mark_end_of_frame_rendering());
        assert!(session.set_frame_gen_frame_type(true));
        assert!(session.set_frame_gen_frame_type(false));

        let expected = vec![
            // Init handshake (eMode = 2, disabled)
            RecordedCall::V1 {
                ui_size: 32,
                ui_version: 1,
                e_mode: MODE_DISABLED,
                control_str_null: true,
                control_str_len: 0,
                max_fps: 0,
            },
            // Frame 1: enable + sleep
            RecordedCall::V1 {
                ui_size: 32,
                ui_version: 1,
                e_mode: MODE_ENABLED,
                control_str_null: true,
                control_str_len: 0,
                max_fps: 0,
            },
            RecordedCall::SleepNull,
            // Frame 2: sleep only (no redundant v1 state write)
            RecordedCall::SleepNull,
            // Frame 3: maxFPS changed to 60 + sleep
            RecordedCall::V1 {
                ui_size: 32,
                ui_version: 1,
                e_mode: MODE_ENABLED,
                control_str_null: true,
                control_str_len: 0,
                max_fps: 60,
            },
            RecordedCall::SleepNull,
            // MarkEndOfFrameRendering
            RecordedCall::V2 {
                ui_size: 176,
                ui_version: 2,
                flags: FLAG_SIGNAL_END_OF_FRAME_IDX,
                frame_idx: 0,
                all_reserved_zero: true,
            },
            // SetFrameGenFrameType(true)
            RecordedCall::V2 {
                ui_size: 176,
                ui_version: 2,
                flags: FLAG_SIGNAL_FG_FRAME_TYPE | FLAG_IS_INTERPOLATED_FRAME,
                frame_idx: 0,
                all_reserved_zero: true,
            },
            // SetFrameGenFrameType(false)
            RecordedCall::V2 {
                ui_size: 176,
                ui_version: 2,
                flags: FLAG_SIGNAL_FG_FRAME_TYPE,
                frame_idx: 0,
                all_reserved_zero: true,
            },
        ];
        assert_eq!(*fake_obj.calls.lock().unwrap(), expected);

        // Device re-create releases the old interface and obtains a fresh one.
        let outcome2 =
            session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev2).cast());
        assert_eq!(outcome2, StartOutcome::On);
        assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
        assert_eq!(fake_obj2.releases.load(Ordering::SeqCst), 0);

        // Dropping the session releases the second interface and prevents further calls.
        session.deinitialize();
        assert!(!session.is_active());
        assert_eq!(fake_obj2.releases.load(Ordering::SeqCst), 1);
        assert!(!session.update(true, 0));
        // Only the init v1 call occurred on `fake_obj2` (no call after deinitialize).
        assert_eq!(fake_obj2.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn runtime_error_disables_feature_releases_once_and_stops_all_further_calls() {
        // Test failure on: (a) v1 state update, (b) sleep(nullptr), (c) MarkEndOfFrameRendering, (d) SetFrameGenFrameType.
        let loader = FakeLoader::new(true, true);

        // (a) Error on v1 disable update inside `update(false, ...)`.
        {
            let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![S_OK, S_OK, S_OK, E_FAIL]);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: (&raw mut *fake_obj).cast(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            assert_eq!(
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast()),
                StartOutcome::On
            );
            assert!(session.update(true, 0));
            assert!(!session.update(false, 0));
            assert!(!session.is_active());
            assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
            // Subsequent calls must be no-ops (no more driver calls, no double release).
            let calls_at_fail = fake_obj.calls.lock().unwrap().len();
            assert!(!session.update(true, 0));
            assert!(!session.mark_end_of_frame_rendering());
            assert!(!session.set_frame_gen_frame_type(true));
            assert_eq!(fake_obj.calls.lock().unwrap().len(), calls_at_fail);
            drop(session);
            assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
        }

        // (b) Error on sleep(nullptr) inside `update()`.
        {
            let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![S_OK, S_OK, E_FAIL]);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: (&raw mut *fake_obj).cast(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            assert_eq!(
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast()),
                StartOutcome::On
            );
            assert!(!session.update(true, 0));
            assert!(!session.is_active());
            assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
        }

        // (c) Error on `MarkEndOfFrameRendering` (after Update enabled eMode=1).
        {
            let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![S_OK, S_OK, S_OK, E_FAIL]);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: (&raw mut *fake_obj).cast(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            assert_eq!(
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast()),
                StartOutcome::On
            );
            assert!(session.update(true, 0));
            assert!(!session.mark_end_of_frame_rendering());
            assert!(!session.is_active());
            assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
        }

        // (d) Error on `SetFrameGenFrameType` (after Update enabled eMode=1).
        {
            let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![S_OK, S_OK, S_OK, E_FAIL]);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: (&raw mut *fake_obj).cast(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            assert_eq!(
                session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast()),
                StartOutcome::On
            );
            assert!(session.update(true, 0));
            assert!(!session.set_frame_gen_frame_type(true));
            assert!(!session.is_active());
            assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn fg_markers_and_pacing_wait_until_first_enabled_update() {
        let loader = FakeLoader::new(true, true);
        let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![]);
        let mut dev = FakeDeviceEnv {
            factory_hr: S_OK,
            returned_api: (&raw mut *fake_obj).cast(),
            factory_calls: AtomicUsize::new(0),
            saw_expected_guid: AtomicBool::new(false),
        };
        let session = Session::new();
        assert_eq!(
            session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast()),
            StartOutcome::On
        );
        assert!(session.is_active());
        assert!(!session.is_engaged());

        // Before the first `update(true, ...)`, driver eMode is still MODE_DISABLED (2):
        // APIData_v2 frame-gen markers must NOT be sent during loading screens / menus.
        assert!(!session.mark_end_of_frame_rendering());
        assert!(!session.set_frame_gen_frame_type(true));
        assert!(!session.set_frame_gen_frame_type(false));
        assert_eq!(fake_obj.calls.lock().unwrap().len(), 1); // init APIData_v1 only

        // Once the first in-game tick commits eMode = MODE_ENABLED (1), markers flow.
        assert!(session.update(true, 0));
        assert!(session.is_engaged());
        assert!(session.mark_end_of_frame_rendering());
        assert!(session.set_frame_gen_frame_type(true));
        assert!(session.set_frame_gen_frame_type(false));
        assert_eq!(fake_obj.calls.lock().unwrap().len(), 6);

        // Disabling via update(false, 0) clears engaged and suppresses markers again.
        assert!(session.update(false, 0));
        assert!(!session.is_engaged());
        assert!(!session.mark_end_of_frame_rendering());
        assert!(!session.set_frame_gen_frame_type(false));
    }

    #[test]
    fn device_lost_disables_and_releases_cleanly() {
        let loader = FakeLoader::new(true, true);
        let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![S_OK]);
        let mut dev = FakeDeviceEnv {
            factory_hr: S_OK,
            returned_api: (&raw mut *fake_obj).cast(),
            factory_calls: AtomicUsize::new(0),
            saw_expected_guid: AtomicBool::new(false),
        };
        let session = Session::new();
        assert_eq!(
            session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast()),
            StartOutcome::On
        );
        session.on_device_lost();
        assert!(!session.is_active());
        assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
        assert!(!session.update(true, 0));
        drop(session);
        assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn live_toggle_initializes_on_demand_disables_and_reports_non_amd_status() {
        // 1. Start off on NVIDIA, then toggle on live -> zero probes, status matches Reflex's non-NVIDIA pattern.
        {
            let loader = FakeLoader::new(true, true);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: std::ptr::null_mut(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            assert_eq!(
                session.initialize(&loader, PCI_VENDOR_NVIDIA, false, false, (&raw mut dev).cast()),
                StartOutcome::OffNotAsked
            );
            assert_eq!(session.status(false, PCI_VENDOR_NVIDIA), "");
            assert!(session.status(true, PCI_VENDOR_NVIDIA).contains("not an AMD card"));
            let outcome = session.ensure_initialized(&loader);
            assert_eq!(
                outcome,
                Some(StartOutcome::NotAvailable("not an AMD card".to_owned()))
            );
            assert!(!session.is_active());
            assert_eq!(loader.module_probes.load(Ordering::SeqCst), 0);
            // Second call after probe is a no-op (does not re-log or re-probe).
            assert_eq!(session.ensure_initialized(&loader), None);
        }

        // 2. Start off on AMD, toggle on live -> probes once, enables, disables live, re-enables without re-probing.
        {
            let loader = FakeLoader::new(true, true);
            let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![]);
            let mut dev = FakeDeviceEnv {
                factory_hr: S_OK,
                returned_api: (&raw mut *fake_obj).cast(),
                factory_calls: AtomicUsize::new(0),
                saw_expected_guid: AtomicBool::new(false),
            };
            let session = Session::new();
            assert_eq!(
                session.initialize(&loader, PCI_VENDOR_AMD, false, false, (&raw mut dev).cast()),
                StartOutcome::OffNotAsked
            );
            assert_eq!(loader.module_probes.load(Ordering::SeqCst), 0);
            assert_eq!(session.ensure_initialized(&loader), Some(StartOutcome::On));
            assert!(session.is_active());
            assert_eq!(session.status(true, PCI_VENDOR_AMD), "");
            assert!(session.update(true, 0));

            // Toggle off live -> sends eMode = MODE_DISABLED, flips active off without releasing interface.
            session.disable_live();
            assert!(!session.is_active());
            assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 0);

            // Toggle back on live -> reuses existing interface without re-probing.
            assert_eq!(session.ensure_initialized(&loader), None);
            assert!(session.is_active());
            assert!(session.update(true, 60));
            assert_eq!(loader.module_probes.load(Ordering::SeqCst), 1);

            let calls = fake_obj.calls.lock().unwrap().clone();
            assert_eq!(
                calls,
                vec![
                    RecordedCall::V1 {
                        ui_size: 32,
                        ui_version: 1,
                        e_mode: MODE_DISABLED,
                        control_str_null: true,
                        control_str_len: 0,
                        max_fps: 0,
                    },
                    RecordedCall::V1 {
                        ui_size: 32,
                        ui_version: 1,
                        e_mode: MODE_ENABLED,
                        control_str_null: true,
                        control_str_len: 0,
                        max_fps: 0,
                    },
                    RecordedCall::SleepNull,
                    RecordedCall::V1 {
                        ui_size: 32,
                        ui_version: 1,
                        e_mode: MODE_DISABLED,
                        control_str_null: true,
                        control_str_len: 0,
                        max_fps: 0,
                    },
                    RecordedCall::V1 {
                        ui_size: 32,
                        ui_version: 1,
                        e_mode: MODE_ENABLED,
                        control_str_null: true,
                        control_str_len: 0,
                        max_fps: 60,
                    },
                    RecordedCall::SleepNull,
                ]
            );
            drop(session);
            assert_eq!(fake_obj.releases.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn transient_enable_refusals_retry_and_recover_on_s_ok() {
        let loader = FakeLoader::new(true, true);
        // Init=S_OK, enable#1=S_FALSE (not S_OK -> retry), enable#2=E_FAIL (retry),
        // enable#3=S_OK (commit!), sleep=S_FALSE (valid for sleep).
        let mut fake_obj = FakeComObject::new(&FULL_VTBL, vec![S_OK, S_FALSE, E_FAIL, S_OK, S_FALSE]);
        let mut dev = FakeDeviceEnv {
            factory_hr: S_OK,
            returned_api: (&raw mut *fake_obj).cast(),
            factory_calls: AtomicUsize::new(0),
            saw_expected_guid: AtomicBool::new(false),
        };
        let session = Session::new();
        assert_eq!(
            session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast()),
            StartOutcome::On
        );

        assert!(!session.update(true, 0));
        assert!(!session.is_engaged());
        assert_eq!(session.status(true, PCI_VENDOR_AMD), "");

        assert!(!session.update(true, 0));
        assert!(!session.is_engaged());
        assert_eq!(session.status(true, PCI_VENDOR_AMD), "");

        // Third attempt accepts MODE_ENABLED, clears refusal count, and runs sleep(nullptr).
        assert!(session.update(true, 0));
        assert!(session.is_engaged());
        assert_eq!(session.status(true, PCI_VENDOR_AMD), "");
        assert_eq!(fake_obj.calls.lock().unwrap().len(), 5);
    }

    #[test]
    fn consecutive_enable_refusals_cap_retries_and_toggle_resets_window() {
        let loader = FakeLoader::new(true, true);
        // Init=S_OK, 3 refused enables (E_FAIL), then after toggle off/on: S_OK + S_OK sleep.
        let mut fake_obj = FakeComObject::new(
            &FULL_VTBL,
            vec![S_OK, E_FAIL, E_FAIL, E_FAIL, S_OK, S_OK],
        );
        let mut dev = FakeDeviceEnv {
            factory_hr: S_OK,
            returned_api: (&raw mut *fake_obj).cast(),
            factory_calls: AtomicUsize::new(0),
            saw_expected_guid: AtomicBool::new(false),
        };
        let session = Session::new();
        assert_eq!(
            session.initialize(&loader, PCI_VENDOR_AMD, false, true, (&raw mut dev).cast()),
            StartOutcome::On
        );

        for _ in 0..MAX_ENABLE_REFUSALS {
            assert!(!session.update(true, 0));
        }
        let calls_at_cap = fake_obj.calls.lock().unwrap().len();
        assert_eq!(calls_at_cap, 1 + MAX_ENABLE_REFUSALS as usize);
        assert!(session.status(true, PCI_VENDOR_AMD).contains("0x80004005"));

        // Further ticks make no driver calls while capped.
        assert!(!session.update(true, 0));
        assert!(!session.update(true, 0));
        assert_eq!(fake_obj.calls.lock().unwrap().len(), calls_at_cap);

        // Toggling off and back on resets the refusal cap and gives a fresh retry window.
        session.disable_live();
        assert_eq!(session.status(false, PCI_VENDOR_AMD), "");
        assert_eq!(session.ensure_initialized(&loader), None);
        assert_eq!(session.status(true, PCI_VENDOR_AMD), "");
        assert!(session.update(true, 0));
        assert!(session.is_engaged());
    }
}
