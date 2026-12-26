//! Intel Xe Low Latency (XeLL) via `xess\libxell.dll`: Intel's counterpart to
//! NVIDIA Reflex ([`crate::reflex`]) and AMD Radeon Anti-Lag 2
//! ([`crate::antilag2`]).
//!
//! Gated behind `XIAOHU_XELL=1` (alias `VICTORY_XELL`, off by default) and
//! strictly restricted to Intel hardware GPUs (`VendorId == 0x8086`,
//! non-software). When off or on any non-Intel GPU: zero DLL probes and zero
//! runtime calls.
//!
//! Uses the exact same frame points and cross-thread frame-number handoff as
//! [`crate::reflex`]:
//! - `tick_begin` / `tick_end` around `ingame_tick` (`xellSleep` +
//!   `XELL_SIMULATION_START`, `XELL_INPUT_SAMPLE`, `XELL_SIMULATION_END`)
//! - `frame_built` on heap flip, `frame_posted` on render-thread token post
//! - `submit_begin` at origin event (`XELL_RENDERSUBMIT_START`)
//! - `present_begin` / `present_end` around present (`XELL_RENDERSUBMIT_END`,
//!   `XELL_PRESENT_START`, `XELL_PRESENT_END`)

use std::collections::VecDeque;
use std::ffi::{CStr, c_void};
use std::mem::{offset_of, size_of};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::core::Interface;

use crate::xess::PCI_VENDOR_INTEL;

const XELL_DLL: &str = "libxell.dll";

// ---------------------------------------------------------------------------
// Intel XeLL C ABI (`xell.h`, `xell_d3d12.h`, pack(8) on x64 Windows)
// ---------------------------------------------------------------------------

pub(crate) type XellContextHandle = *mut c_void;
pub(crate) type XellResult = i32;

pub(crate) const XELL_RESULT_SUCCESS: XellResult = 0;

/// `xell_latency_marker_type_t` (`xell.h`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Marker {
    SimulationStart = 0,
    SimulationEnd = 1,
    RenderSubmitStart = 2,
    RenderSubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
    InputSample = 6,
}

/// `xell_sleep_params_t` (`xell.h`, 8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct XellSleepParams {
    pub minimum_interval_us: u32,
    /// Bit 0: `bLowLatencyMode`, bit 1: `bLowLatencyBoost`, bits 2..32: reserved.
    pub flags: u32,
}

impl XellSleepParams {
    pub(crate) const fn new(minimum_interval_us: u32, low_latency_mode: bool) -> Self {
        Self {
            minimum_interval_us,
            flags: if low_latency_mode { 1 } else { 0 },
        }
    }
}

/// `xell_version_t` (`xell.h`, 8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct XellVersion {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
    pub reserved: u16,
}

impl XellVersion {
    pub(crate) fn format(self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// `xell_frame_report_t` (`xell.h`, 96 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct XellFrameReport {
    pub frame_id: u32,
    pub sim_start_ts: u64,
    pub sim_end_ts: u64,
    pub render_submit_start_ts: u64,
    pub render_submit_end_ts: u64,
    pub present_start_ts: u64,
    pub present_end_ts: u64,
    pub reserved: [u64; 5],
}

const _: () = {
    assert!(size_of::<XellSleepParams>() == 8);
    assert!(offset_of!(XellSleepParams, minimum_interval_us) == 0);
    assert!(offset_of!(XellSleepParams, flags) == 4);
    assert!(size_of::<XellVersion>() == 8);
    assert!(size_of::<XellFrameReport>() == 96);
    assert!(offset_of!(XellFrameReport, sim_start_ts) == 8);
    assert!(offset_of!(XellFrameReport, present_end_ts) == 48);
};

fn result_name(code: XellResult) -> &'static str {
    match code {
        0 => "SUCCESS",
        -1 => "ERROR_UNSUPPORTED_DEVICE",
        -2 => "ERROR_UNSUPPORTED_DRIVER",
        -3 => "ERROR_UNINITIALIZED",
        -4 => "ERROR_INVALID_ARGUMENT",
        -6 => "ERROR_DEVICE",
        -7 => "ERROR_NOT_IMPLEMENTED",
        -8 => "ERROR_INVALID_CONTEXT",
        -10 => "ERROR_UNSUPPORTED",
        -1000 => "ERROR_UNKNOWN",
        _ => "UNKNOWN_CODE",
    }
}

// ---------------------------------------------------------------------------
// Configuration & startup gating
// ---------------------------------------------------------------------------

/// Parses `XIAOHU_XELL` / `VICTORY_XELL` (off by default).
pub(crate) fn parse_env_enabled(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

fn env_enabled() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let raw = std::env::var("XIAOHU_XELL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_XELL").ok().filter(|v| !v.trim().is_empty()));
        parse_env_enabled(raw.as_deref())
    })
}

/// Converts Xiaohu's active FPS cap into XeLL's `minimumIntervalUs` (`0` = uncapped).
pub(crate) fn interval_us_for_fps_cap(fps_cap: Option<f64>) -> u32 {
    fps_cap
        .filter(|fps| fps.is_finite() && *fps >= 1.0 && *fps <= 1000.0)
        .map_or(0, |fps| (1_000_000.0 / fps).round() as u32)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartOutcome {
    On { version: String, min_interval_us: u32 },
    OffNotAsked,
    NotAvailable(String),
}

impl StartOutcome {
    pub fn log_line(&self) -> String {
        match self {
            StartOutcome::On { version, min_interval_us } => {
                format!("XeLL: on (version {version}, min_interval_us={min_interval_us})")
            }
            StartOutcome::OffNotAsked => "XeLL: off (not asked for)".to_owned(),
            StartOutcome::NotAvailable(reason) => format!("XeLL: not available ({reason})"),
        }
    }
}

// ---------------------------------------------------------------------------
// Dynamic DLL loading
// ---------------------------------------------------------------------------

struct Api {
    _module: usize,
    version: XellVersion,
    d3d12_create_context: unsafe extern "C" fn(*mut c_void, *mut XellContextHandle) -> XellResult,
    destroy_context: unsafe extern "C" fn(XellContextHandle) -> XellResult,
    set_sleep_mode: unsafe extern "C" fn(XellContextHandle, *const XellSleepParams) -> XellResult,
    sleep: unsafe extern "C" fn(XellContextHandle, u32) -> XellResult,
    add_marker_data: unsafe extern "C" fn(XellContextHandle, u32, u32) -> XellResult,
}

// SAFETY: process-lifetime loaded DLL handle and exports.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(Some(0)).collect()
}

unsafe fn proc_addr<T>(module: usize, name: &CStr) -> Option<T> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: loaded HMODULE and NUL-terminated ASCII export name.
    let f = unsafe { GetProcAddress(module as _, name.as_ptr().cast()) }?;
    // SAFETY: caller matches the C signature in `xell.h` / `xell_d3d12.h`.
    Some(unsafe { std::mem::transmute_copy(&f) })
}

fn load_api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
        let (dir, _source) = crate::xess::find_dll_dir(XELL_DLL)?;
        let dir = std::path::absolute(&dir).unwrap_or(dir);
        let path = dir.join(XELL_DLL);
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
        // SAFETY: loaded `libxell.dll` exporting Intel XeLL C API symbols.
        unsafe {
            let d3d12_create_context = proc_addr(module, c"xellD3D12CreateContext")
                .ok_or_else(|| "libxell.dll missing xellD3D12CreateContext".to_owned())?;
            let destroy_context = proc_addr(module, c"xellDestroyContext")
                .ok_or_else(|| "libxell.dll missing xellDestroyContext".to_owned())?;
            let set_sleep_mode = proc_addr(module, c"xellSetSleepMode")
                .ok_or_else(|| "libxell.dll missing xellSetSleepMode".to_owned())?;
            let sleep = proc_addr(module, c"xellSleep")
                .ok_or_else(|| "libxell.dll missing xellSleep".to_owned())?;
            let add_marker_data = proc_addr(module, c"xellAddMarkerData")
                .ok_or_else(|| "libxell.dll missing xellAddMarkerData".to_owned())?;
            let get_version =
                proc_addr::<unsafe extern "C" fn(*mut XellVersion) -> XellResult>(module, c"xellGetVersion");
            let mut version = XellVersion::default();
            if let Some(gv) = get_version {
                let _ = gv(&mut version);
            }
            Ok(Api {
                _module: module,
                version,
                d3d12_create_context,
                destroy_context,
                set_sleep_mode,
                sleep,
                add_marker_data,
            })
        }
    })
    .as_ref()
    .map_err(Clone::clone)
}

// ---------------------------------------------------------------------------
// Session & frame-ID handoff (mirrors `crate::reflex`)
// ---------------------------------------------------------------------------

struct ActiveContext {
    api: &'static Api,
    ctx: XellContextHandle,
    sleep_enabled: bool,
    last_interval_us: Mutex<u32>,
}

// SAFETY: XeLL context is used concurrently from update/render/submit threads
// per `xell_developer_guide_english.md`; destruction is serialized behind
// `RwLock::write`.
unsafe impl Send for ActiveContext {}
unsafe impl Sync for ActiveContext {}

struct Session {
    active: AtomicBool,
    disable_logged: AtomicBool,
    inner: RwLock<Option<ActiveContext>>,
}

impl Session {
    const fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            disable_logged: AtomicBool::new(false),
            inner: RwLock::new(None),
        }
    }

    fn deinitialize(&self) {
        self.active.store(false, Ordering::SeqCst);
        let taken = self.inner.write().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(active) = taken {
            // SAFETY: exclusive write lock guarantees no concurrent call into `active.ctx`.
            let _ = unsafe { (active.api.destroy_context)(active.ctx) };
        }
    }

    fn on_device_lost(&self) {
        self.active.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.inner.try_write()
            && let Some(active) = guard.take()
        {
            // SAFETY: exclusive write lock acquired.
            let _ = unsafe { (active.api.destroy_context)(active.ctx) };
        }
    }

    #[cold]
    fn disable_on_error(&self, what: &str, code: XellResult) {
        self.active.store(false, Ordering::SeqCst);
        if !self.disable_logged.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                result = code,
                name = result_name(code),
                "XeLL: disabled for this run ({what} returned {code} ({}))",
                result_name(code)
            );
        }
        if let Ok(mut guard) = self.inner.try_write()
            && let Some(active) = guard.take()
        {
            // SAFETY: exclusive write lock acquired.
            let _ = unsafe { (active.api.destroy_context)(active.ctx) };
        }
    }
}

static SESSION: Session = Session::new();

/// Pure vendor/flag gate tested without touching any DLLs.
pub(crate) fn gate_decision(asked: bool, vendor_id: u32, is_software: bool) -> Result<(), StartOutcome> {
    if !asked {
        return Err(StartOutcome::OffNotAsked);
    }
    if vendor_id != PCI_VENDOR_INTEL || is_software {
        return Err(StartOutcome::NotAvailable("not an Intel card".to_owned()));
    }
    Ok(())
}

/// Guard held by [`crate::host::Host`] so XeLL is cleanly destroyed before the
/// host D3D12 device drops.
pub(crate) struct DeviceGuard;

impl Drop for DeviceGuard {
    fn drop(&mut self) {
        SESSION.deinitialize();
    }
}

/// Initializes Intel XeLL once the host D3D12 device is created.
pub(crate) fn on_device_created(
    device: &ID3D12Device,
    vendor_id: u32,
    is_software: bool,
) -> DeviceGuard {
    SESSION.deinitialize();
    let outcome = match gate_decision(env_enabled(), vendor_id, is_software) {
        Err(out) => out,
        Ok(()) => match load_api() {
            Err(why) => StartOutcome::NotAvailable(why),
            Ok(api) => {
                let mut ctx: XellContextHandle = std::ptr::null_mut();
                // SAFETY: live host ID3D12Device and valid out-pointer.
                let res = unsafe { (api.d3d12_create_context)(device.as_raw(), &mut ctx) };
                if res != XELL_RESULT_SUCCESS || ctx.is_null() {
                    StartOutcome::NotAvailable(format!(
                        "xellD3D12CreateContext returned {res} ({})",
                        result_name(res)
                    ))
                } else {
                    let min_interval_us = interval_us_for_fps_cap(crate::frame::fps_cap_beside_clock());
                    let params = XellSleepParams::new(min_interval_us, true);
                    // SAFETY: live XeLL context and valid sleep params.
                    let sres = unsafe { (api.set_sleep_mode)(ctx, &params) };
                    let sleep_enabled = sres == XELL_RESULT_SUCCESS;
                    if !sleep_enabled {
                        tracing::warn!(
                            result = sres,
                            name = result_name(sres),
                            "XeLL: xellSetSleepMode refused; latency markers remain active"
                        );
                    }
                    let version = api.version.format();
                    *SESSION.inner.write().unwrap_or_else(PoisonError::into_inner) = Some(ActiveContext {
                        api,
                        ctx,
                        sleep_enabled,
                        last_interval_us: Mutex::new(min_interval_us),
                    });
                    SESSION.disable_logged.store(false, Ordering::Relaxed);
                    SESSION.active.store(true, Ordering::Release);
                    StartOutcome::On {
                        version,
                        min_interval_us,
                    }
                }
            }
        },
    };
    tracing::info!("{}", outcome.log_line());
    DeviceGuard
}

/// Non-blocking device-loss teardown.
pub(crate) fn on_device_lost() {
    SESSION.on_device_lost();
}

// Monotonic frame IDs (1..=u32::MAX, skipping 0) and 3-thread handoff mirroring `crate::reflex`.
static NEXT_FRAME: AtomicU32 = AtomicU32::new(1);
static TICK: AtomicU32 = AtomicU32::new(0);
static FLIPPED: AtomicU32 = AtomicU32::new(0);
static BUILT: AtomicU32 = AtomicU32::new(0);

#[derive(Default)]
struct Submitting {
    posted: VecDeque<u32>,
    current: Option<u32>,
}

const MAX_POSTED: usize = 4;

fn submitting() -> std::sync::MutexGuard<'static, Submitting> {
    static SUBMITTING: OnceLock<Mutex<Submitting>> = OnceLock::new();
    SUBMITTING
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn next_frame_id() -> u32 {
    loop {
        let id = NEXT_FRAME.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

static SLEEPS: AtomicU64 = AtomicU64::new(0);
static SLEPT_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);

fn send_marker(active: &ActiveContext, frame: u32, kind: Marker) -> Result<(), XellResult> {
    // SAFETY: live XeLL context held under shared read lock.
    let res = unsafe { (active.api.add_marker_data)(active.ctx, frame, kind as u32) };
    if res == XELL_RESULT_SUCCESS { Ok(()) } else { Err(res) }
}

/// Whether XeLL sleeps before the ticks of this run.
pub(crate) fn is_active() -> bool {
    SESSION.active.load(Ordering::Acquire)
}

/// Update thread: before the title's in-game tick (`xellSleep` + `SIMULATION_START` + `INPUT_SAMPLE`).
pub fn tick_begin() {
    if !SESSION.active.load(Ordering::Acquire) {
        return;
    }
    let guard = SESSION.inner.read().unwrap_or_else(PoisonError::into_inner);
    let Some(active) = guard.as_ref() else { return };
    let frame = next_frame_id();

    // Update minimum interval if the user changed the FPS cap live.
    if active.sleep_enabled {
        let wanted_us = interval_us_for_fps_cap(crate::frame::fps_cap_beside_clock());
        let mut last = active
            .last_interval_us
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *last != wanted_us {
            let params = XellSleepParams::new(wanted_us, true);
            // SAFETY: live XeLL context under shared read lock.
            let res = unsafe { (active.api.set_sleep_mode)(active.ctx, &params) };
            if res == XELL_RESULT_SUCCESS {
                *last = wanted_us;
            }
        }
        drop(last);

        let _zone = xiaohu_tracy::zone!("XeLL: sleep before the game tick");
        let before = Instant::now();
        // SAFETY: live XeLL context under shared read lock.
        let sres = unsafe { (active.api.sleep)(active.ctx, frame) };
        let us = before.elapsed().as_micros() as u64;
        if sres != XELL_RESULT_SUCCESS {
            drop(guard);
            SESSION.disable_on_error("xellSleep", sres);
            return;
        }
        SLEEPS.fetch_add(1, Ordering::Relaxed);
        SLEPT_US.fetch_add(us, Ordering::Relaxed);
        LONGEST_US.fetch_max(us, Ordering::Relaxed);
    }

    TICK.store(frame, Ordering::Relaxed);
    let r1 = send_marker(active, frame, Marker::SimulationStart);
    let r2 = send_marker(active, frame, Marker::InputSample);
    drop(guard);
    if let Err(code) = r1.and(r2) {
        SESSION.disable_on_error("xellAddMarkerData(sim_start)", code);
    }
}

/// Update thread: after the title's in-game tick (`SIMULATION_END`).
pub fn tick_end() {
    let frame = TICK.swap(0, Ordering::Relaxed);
    if frame == 0 || !SESSION.active.load(Ordering::Acquire) {
        return;
    }
    let guard = SESSION.inner.read().unwrap_or_else(PoisonError::into_inner);
    let Some(active) = guard.as_ref() else { return };
    let res = send_marker(active, frame, Marker::SimulationEnd);
    drop(guard);
    if let Err(code) = res {
        SESSION.disable_on_error("xellAddMarkerData(sim_end)", code);
    }
}

/// Update thread: frame heaps flipped; hands the tick's frame ID to the render thread.
pub fn frame_built() {
    let frame = TICK.load(Ordering::Relaxed);
    if frame != 0 && FLIPPED.swap(frame, Ordering::Relaxed) != frame {
        BUILT.store(frame, Ordering::Relaxed);
    }
}

/// Render thread: posts a frame's token item to the submit thread.
pub fn frame_posted(token: u64) {
    let built = BUILT.swap(0, Ordering::Relaxed);
    if token != 0 || !SESSION.active.load(Ordering::Acquire) {
        return;
    }
    let frame = if built != 0 { built } else { next_frame_id() };
    let mut sub = submitting();
    sub.posted.push_back(frame);
    while sub.posted.len() > MAX_POSTED {
        sub.posted.pop_front();
    }
}

/// Submit thread: origin event (`RENDERSUBMIT_START`).
pub(crate) fn submit_begin() {
    if !SESSION.active.load(Ordering::Acquire) {
        return;
    }
    let guard = SESSION.inner.read().unwrap_or_else(PoisonError::into_inner);
    let Some(active) = guard.as_ref() else { return };
    let frame = {
        let mut sub = submitting();
        let f = sub.posted.pop_front().unwrap_or_else(next_frame_id);
        sub.current = Some(f);
        f
    };
    let res = send_marker(active, frame, Marker::RenderSubmitStart);
    drop(guard);
    if let Err(code) = res {
        SESSION.disable_on_error("xellAddMarkerData(submit_start)", code);
    }
}

/// Present thread: before `Present` (`RENDERSUBMIT_END` + `PRESENT_START`).
pub(crate) fn present_begin() -> u32 {
    if !SESSION.active.load(Ordering::Acquire) {
        return 0;
    }
    let guard = SESSION.inner.read().unwrap_or_else(PoisonError::into_inner);
    let Some(active) = guard.as_ref() else { return 0 };
    let frame = submitting().current.take().unwrap_or_else(next_frame_id);
    let r1 = send_marker(active, frame, Marker::RenderSubmitEnd);
    let r2 = send_marker(active, frame, Marker::PresentStart);
    drop(guard);
    if let Err(code) = r1.and(r2) {
        SESSION.disable_on_error("xellAddMarkerData(present_start)", code);
        return 0;
    }
    frame
}

/// Present thread: after `Present` (`PRESENT_END`).
pub(crate) fn present_end(frame: u32) {
    if frame == 0 || !SESSION.active.load(Ordering::Acquire) {
        return;
    }
    let guard = SESSION.inner.read().unwrap_or_else(PoisonError::into_inner);
    let Some(active) = guard.as_ref() else { return };
    let res = send_marker(active, frame, Marker::PresentEnd);
    drop(guard);
    if let Err(code) = res {
        SESSION.disable_on_error("xellAddMarkerData(present_end)", code);
    }
}

/// Periodic telemetry line logged right after the frame meter line when XeLL is active.
pub(crate) fn line() {
    let sleeps = SLEEPS.swap(0, Ordering::Relaxed);
    let slept = SLEPT_US.swap(0, Ordering::Relaxed);
    let longest = LONGEST_US.swap(0, Ordering::Relaxed);
    if !SESSION.active.load(Ordering::Acquire) || sleeps == 0 {
        return;
    }
    tracing::info!(
        "  XeLL: {} sleeps before a game tick since the last line, {:.1} ms on average, the longest {:.1} ms",
        sleeps,
        slept as f64 / 1e3 / sleeps as f64,
        longest as f64 / 1e3,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_defaults_off_and_parses_truthy_values() {
        assert!(!parse_env_enabled(None));
        assert!(!parse_env_enabled(Some("")));
        assert!(!parse_env_enabled(Some("0")));
        assert!(!parse_env_enabled(Some("off")));
        assert!(!parse_env_enabled(Some("false")));
        assert!(parse_env_enabled(Some("1")));
        assert!(parse_env_enabled(Some("on")));
        assert!(parse_env_enabled(Some("TRUE")));
        assert!(parse_env_enabled(Some(" yes ")));
    }

    #[test]
    fn gate_blocks_when_off_or_non_intel_or_software() {
        assert_eq!(gate_decision(false, PCI_VENDOR_INTEL, false), Err(StartOutcome::OffNotAsked));
        assert_eq!(gate_decision(false, 0x10DE, false), Err(StartOutcome::OffNotAsked));
        assert_eq!(
            gate_decision(true, 0x10DE, false),
            Err(StartOutcome::NotAvailable("not an Intel card".to_owned()))
        );
        assert_eq!(
            gate_decision(true, 0x1002, false),
            Err(StartOutcome::NotAvailable("not an Intel card".to_owned()))
        );
        assert_eq!(
            gate_decision(true, PCI_VENDOR_INTEL, true),
            Err(StartOutcome::NotAvailable("not an Intel card".to_owned()))
        );
        assert_eq!(gate_decision(true, PCI_VENDOR_INTEL, false), Ok(()));
    }

    #[test]
    fn sleep_params_and_fps_cap_interval_encode_cleanly() {
        assert_eq!(XellSleepParams::new(0, true), XellSleepParams { minimum_interval_us: 0, flags: 1 });
        assert_eq!(XellSleepParams::new(16667, false), XellSleepParams { minimum_interval_us: 16667, flags: 0 });
        assert_eq!(interval_us_for_fps_cap(None), 0);
        assert_eq!(interval_us_for_fps_cap(Some(60.0)), 16667);
        assert_eq!(interval_us_for_fps_cap(Some(0.0)), 0);
        assert_eq!(interval_us_for_fps_cap(Some(f64::NAN)), 0);
    }
}
