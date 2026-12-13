//! WASAPI audio-endpoint observer, stall detector, and clock-paced null-sink fallback.
//!
//! Titles and middleware (FMOD, Bink) reach Windows WASAPI through COM
//! (`CoCreateInstance(CLSID_MMDeviceEnumerator)` -> `IMMDeviceEnumerator` ->
//! `IMMDevice::Activate(IID_IAudioClient)`). On PCs with inactive VR virtual
//! audio devices (e.g. Meta/Oculus Virtual Audio, Virtual Desktop Audio) or
//! disconnected HDMI audio endpoints set as the default output, the endpoint can
//! accept audio until its buffer fills and then stop consuming samples. Any
//! video or game update synchronised to the audio clock then stalls or crawls.
//!
//! This module wraps `CLSID_MMDeviceEnumerator` returned by `CoCreateInstance`:
//! - Logs the opened WASAPI endpoint's friendly name and format.
//! - Monitors whether the active `IAudioClient` consumes queued frames and logs
//!   a clear warning if it stalls for more than 1.5 seconds (always ON).
//! - Automatically switches a stalled endpoint (> 2.5 s with zero consumption)
//!   to an internal clock-paced null sink so the game never freezes
//!   (`XIAOHU_AUDIO_FALLBACK` / `VICTORY_AUDIO_FALLBACK`: default `on`; `0`/`off`
//!   disables the fallback while keeping stall detection; `null` forces the null
//!   sink immediately).
//! - Test-only simulation switch `XIAOHU_AUDIO_STALL_TEST=1` (default OFF):
//!   simulates a dead, non-consuming WASAPI endpoint for bench reproduction.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const AUDCLNT_E_BUFFER_TOO_LARGE: HRESULT = 0x8889_0006_u32 as i32;
const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
const STGM_READ: u32 = 0;
const VT_LPWSTR: u16 = 31;
const VT_BLOB: u16 = 65;

/// Stall detection threshold before logging a warning.
const STALL_WARN_AFTER: Duration = Duration::from_millis(1_500);
/// Stall duration before switching to the clock-paced null sink (when fallback is enabled).
const STALL_FALLBACK_AFTER: Duration = Duration::from_millis(2_500);

const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> [u8; 16] {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}

const IID_IUNKNOWN: [u8; 16] = guid(0x0000_0000, 0x0000, 0x0000, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const CLSID_MMDEVICE_ENUMERATOR: [u8; 16] = guid(
    0xBCDE_0395,
    0xE52F,
    0x467C,
    [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
);
const IID_IMMDEVICE_ENUMERATOR: [u8; 16] = guid(
    0xA956_64D2,
    0x9614,
    0x4F35,
    [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
);
const IID_IMMDEVICE_COLLECTION: [u8; 16] = guid(
    0x0BD7_A1BE,
    0x7A1A,
    0x44DB,
    [0x83, 0x97, 0xCC, 0x53, 0x92, 0x38, 0x7B, 0x5E],
);
const IID_IMMDEVICE: [u8; 16] = guid(
    0xD666_063F,
    0x1587,
    0x4E43,
    [0x81, 0xF1, 0xB9, 0x48, 0xE8, 0x07, 0x36, 0x3F],
);
const IID_IAUDIO_CLIENT: [u8; 16] = guid(
    0x1CB9_AD4C,
    0xDBFA,
    0x4C32,
    [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
);
const IID_IAUDIO_RENDER_CLIENT: [u8; 16] = guid(
    0xF294_ACFC,
    0x3146,
    0x4483,
    [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2],
);
const IID_IAUDIO_CLOCK: [u8; 16] = guid(
    0xCD63_314F,
    0x3FBA,
    0x4A1B,
    [0x81, 0x2C, 0xEF, 0x96, 0x35, 0x87, 0x28, 0xE7],
);
const IID_ISPATIAL_AUDIO_CLIENT: [u8; 16] = guid(
    0xBBF8_E066,
    0xAAAA,
    0x49BE,
    [0x9A, 0x4D, 0xFD, 0x2A, 0x85, 0x8E, 0xA2, 0x7F],
);
const IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM: [u8; 16] = guid(
    0xBAB5_F473,
    0xB423,
    0x477B,
    [0x85, 0xF5, 0xB5, 0xA3, 0x32, 0xA0, 0x41, 0x53],
);
const IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM_BASE: [u8; 16] = guid(
    0xFEAA_F403,
    0xC1D8,
    0x450D,
    [0xAA, 0x05, 0xE0, 0xCC, 0xEE, 0x75, 0x02, 0xA8],
);
const IID_ISPATIAL_AUDIO_OBJECT: [u8; 16] = guid(
    0xDDE2_8967,
    0x521B,
    0x46E5,
    [0x8F, 0x00, 0xBD, 0x6F, 0x2B, 0xC8, 0xAB, 0x1D],
);
const IID_ISPATIAL_AUDIO_OBJECT_BASE: [u8; 16] = guid(
    0xCCE0_B8F2,
    0x8D4D,
    0x4EFB,
    [0xA8, 0xCF, 0x3D, 0x6E, 0xCF, 0x1C, 0x30, 0xE0],
);
const PKEY_DEVICE_FRIENDLY_NAME: PropertyKey = PropertyKey {
    fmtid: guid(
        0xA45C_254E,
        0xDF1C,
        0x4EFD,
        [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
    ),
    pid: 14,
};

#[repr(C)]
struct PropertyKey {
    fmtid: [u8; 16],
    pid: u32,
}

#[repr(C)]
struct PropVariant {
    vt: u16,
    reserved1: u16,
    reserved2: u16,
    reserved3: u16,
    data: [usize; 2],
}

#[repr(C, packed)]
struct WaveFormatEx {
    format_tag: u16,
    channels: u16,
    samples_per_sec: u32,
    avg_bytes_per_sec: u32,
    block_align: u16,
    bits_per_sample: u16,
    cb_size: u16,
}

/// Exact ABI layout of `SpatialAudioObjectRenderStreamActivationParams`
/// (`#[repr(C, packed(1))]` in the Windows SDK).
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct SpatialActivationParams {
    object_format: *const WaveFormatEx,
    static_object_type_mask: u32,
    min_dynamic_object_count: u32,
    max_dynamic_object_count: u32,
    category: u32,
    event_handle: HANDLE,
    notify_object: *mut c_void,
}

/// Configured fallback policy (`XIAOHU_AUDIO_FALLBACK` / `VICTORY_AUDIO_FALLBACK`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FallbackMode {
    /// Detect stalls and switch to clock-paced null sink after [`STALL_FALLBACK_AFTER`].
    OnStall,
    /// Detect and log stalls only; never switch to the null sink.
    DetectOnly,
    /// Force the clock-paced null sink immediately on start.
    ForceNull,
}

fn parse_fallback_mode(raw: Option<&str>) -> FallbackMode {
    let Some(v) = raw.map(str::trim) else {
        return FallbackMode::OnStall;
    };
    if v.is_empty() {
        return FallbackMode::OnStall;
    }
    match v.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" | "detect" => FallbackMode::DetectOnly,
        "null" | "force" => FallbackMode::ForceNull,
        _ => FallbackMode::OnStall,
    }
}

fn fallback_mode() -> FallbackMode {
    static MODE: OnceLock<FallbackMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_AUDIO_FALLBACK")
            .or_else(|_| std::env::var("VICTORY_AUDIO_FALLBACK"))
            .ok();
        parse_fallback_mode(raw.as_deref())
    })
}

/// Test-only switch (`XIAOHU_AUDIO_STALL_TEST`, default OFF):
/// - `1` / `stall`: simulates a dead, non-consuming WASAPI / spatial stream
///   (never signals the render event or drains padding).
/// - `fail`: simulates `IMMDevice::Activate(ISpatialAudioClient)` failing with `E_FAIL`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StallTestMode {
    Off,
    Stall,
    FailActivate,
}

fn stall_test_mode() -> StallTestMode {
    static MODE: OnceLock<StallTestMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_AUDIO_STALL_TEST")
            .or_else(|_| std::env::var("VICTORY_AUDIO_STALL_TEST"))
            .ok();
        match raw.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("1" | "stall") => StallTestMode::Stall,
            Some("fail" | "fail_activate") => StallTestMode::FailActivate,
            _ => StallTestMode::Off,
        }
    })
}

fn stall_test_enabled() -> bool {
    stall_test_mode() == StallTestMode::Stall
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ============================================================================
// Pure, unit-testable stall tracker and clock-paced null audio sink
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StallAction {
    None,
    Warn { stalled_ms: u64 },
    ActivateNullSink { stalled_ms: u64 },
}

#[derive(Debug)]
struct NullSink {
    anchor: Instant,
    sample_rate: u32,
    buffer_frames: u32,
    block_align: u16,
    padding: u32,
    consumed: u64,
    scratch: Vec<u8>,
}

impl NullSink {
    fn new(now: Instant, sample_rate: u32, buffer_frames: u32, block_align: u16, initial_padding: u32, initial_consumed: u64) -> Self {
        let sample_rate = sample_rate.max(8_000);
        let buffer_frames = buffer_frames.max(480);
        let block_align = block_align.max(4);
        let bytes = (buffer_frames as usize).saturating_mul(block_align as usize);
        Self {
            anchor: now,
            sample_rate,
            buffer_frames,
            block_align,
            padding: initial_padding.min(buffer_frames),
            consumed: initial_consumed,
            scratch: vec![0u8; bytes],
        }
    }

    fn drain(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.anchor);
        let due = ((elapsed.as_nanos() * u128::from(self.sample_rate)) / 1_000_000_000) as u64;
        if due > 0 {
            let take = due.min(u64::from(self.padding)) as u32;
            self.padding -= take;
            self.consumed = self.consumed.saturating_add(due);
            // Advance anchor by the exact integer frames consumed so fractional remainder stays accurate.
            let step_ns = (u128::from(due) * 1_000_000_000) / u128::from(self.sample_rate);
            self.anchor += Duration::from_nanos(step_ns as u64);
        }
    }

    fn current_padding(&mut self, now: Instant) -> u32 {
        self.drain(now);
        self.padding
    }

    fn position(&mut self, now: Instant) -> u64 {
        self.drain(now);
        self.consumed
    }

    fn get_buffer(&mut self, now: Instant, frames: u32) -> Option<*mut u8> {
        self.drain(now);
        if u64::from(self.padding) + u64::from(frames) > u64::from(self.buffer_frames) {
            return None;
        }
        let need = (frames as usize).saturating_mul(self.block_align as usize);
        if self.scratch.len() < need {
            self.scratch.resize(need, 0);
        }
        Some(self.scratch.as_mut_ptr())
    }

    fn release_buffer(&mut self, now: Instant, frames: u32) {
        self.drain(now);
        self.padding = self.padding.saturating_add(frames).min(self.buffer_frames);
    }

    fn reset(&mut self, now: Instant) {
        self.anchor = now;
        self.padding = 0;
    }
}

#[derive(Debug)]
struct StallTracker {
    started: bool,
    started_at: Option<Instant>,
    buffer_frames: u32,
    frames_written: u64,
    frames_consumed: u64,
    last_padding: u32,
    stall_since: Option<Instant>,
    warned: bool,
    fallback_triggered: bool,
    mode: FallbackMode,
}

impl StallTracker {
    fn new(mode: FallbackMode) -> Self {
        Self {
            started: false,
            started_at: None,
            buffer_frames: 0,
            frames_written: 0,
            frames_consumed: 0,
            last_padding: 0,
            stall_since: None,
            warned: false,
            fallback_triggered: false,
            mode,
        }
    }

    fn on_start(&mut self, now: Instant) {
        self.started = true;
        self.started_at = Some(now);
        self.stall_since = None;
    }

    fn on_stop(&mut self) {
        self.started = false;
        self.stall_since = None;
    }

    fn on_reset(&mut self) {
        self.frames_written = 0;
        self.frames_consumed = 0;
        self.last_padding = 0;
        self.stall_since = None;
    }

    fn on_release_buffer(&mut self, frames: u32) {
        self.frames_written = self.frames_written.saturating_add(u64::from(frames));
    }

    /// Observes a host `GetCurrentPadding` sample and returns whether a stall
    /// warning or null-sink fallback should trigger.
    fn on_padding(&mut self, now: Instant, padding: u32) -> StallAction {
        self.last_padding = padding;
        if !self.started || self.fallback_triggered {
            return StallAction::None;
        }
        let consumed = self.frames_written.saturating_sub(u64::from(padding));
        if consumed > self.frames_consumed {
            self.frames_consumed = consumed;
            self.stall_since = None;
            return StallAction::None;
        }
        // Buffer has queued audio (or is nearly full) and consumption has not moved.
        let full_enough = self.buffer_frames > 0 && padding >= (self.buffer_frames * 3) / 4;
        if (self.frames_written > 0 && padding > 0) || full_enough {
            return self.check_stall_clock(now);
        }
        StallAction::None
    }

    /// Periodic watchdog check (covers event-driven clients blocked waiting for
    /// a dead endpoint that never signals its event handle).
    fn on_watchdog(&mut self, now: Instant, event_driven: bool) -> StallAction {
        if !self.started || self.fallback_triggered {
            return StallAction::None;
        }
        let has_pending = (self.frames_written > 0 && self.last_padding > 0)
            || (event_driven
                && self.frames_consumed == 0
                && self
                    .started_at
                    .is_some_and(|t| now.saturating_duration_since(t) >= STALL_WARN_AFTER));
        if !has_pending {
            return StallAction::None;
        }
        self.check_stall_clock(now)
    }

    fn check_stall_clock(&mut self, now: Instant) -> StallAction {
        let since = *self.stall_since.get_or_insert(now);
        let elapsed = now.saturating_duration_since(since);
        let stalled_ms = elapsed.as_millis() as u64;
        if !self.warned && elapsed >= STALL_WARN_AFTER {
            self.warned = true;
            if self.mode == FallbackMode::OnStall && elapsed >= STALL_FALLBACK_AFTER {
                self.fallback_triggered = true;
                return StallAction::ActivateNullSink { stalled_ms };
            }
            return StallAction::Warn { stalled_ms };
        }
        if self.mode == FallbackMode::OnStall && elapsed >= STALL_FALLBACK_AFTER {
            self.fallback_triggered = true;
            return StallAction::ActivateNullSink { stalled_ms };
        }
        StallAction::None
    }
}

struct AudioState {
    endpoint_name: String,
    sample_rate: u32,
    channels: u16,
    block_align: u16,
    buffer_frames: u32,
    period_ms: u64,
    event_driven: bool,
    event_handle: usize,
    tracker: StallTracker,
    null_sink: Option<NullSink>,
    /// Test-only dead-endpoint simulation (`XIAOHU_AUDIO_STALL_TEST=1`).
    sim_stall: bool,
    sim_padding: u32,
    sim_scratch: Vec<u8>,
    watchdog_stop: Arc<AtomicBool>,
}

impl AudioState {
    fn new(endpoint_name: String) -> Self {
        let mode = fallback_mode();
        Self {
            endpoint_name,
            sample_rate: 48_000,
            channels: 2,
            block_align: 8,
            buffer_frames: 4_800,
            period_ms: 10,
            event_driven: false,
            event_handle: 0,
            tracker: StallTracker::new(mode),
            null_sink: None,
            sim_stall: stall_test_enabled(),
            sim_padding: 0,
            sim_scratch: Vec::new(),
            watchdog_stop: Arc::new(AtomicBool::new(false)),
        }
    }

    fn activate_null_sink(&mut self, now: Instant, stalled_ms: u64) {
        if self.null_sink.is_some() {
            return;
        }
        let init_pad = if self.sim_stall {
            self.sim_padding
        } else {
            self.tracker.last_padding
        };
        self.null_sink = Some(NullSink::new(
            now,
            self.sample_rate,
            self.buffer_frames,
            self.block_align,
            init_pad,
            self.tracker.frames_consumed,
        ));
        tracing::warn!(
            name = %self.endpoint_name,
            stalled_ms,
            sample_rate = self.sample_rate,
            buffer_frames = self.buffer_frames,
            "audio: switched stalled WASAPI endpoint to clock-paced null audio sink (select active speakers/headphones as Windows default output for sound)"
        );
        // Immediately wake any event-driven thread blocked on the dead device.
        if self.event_handle != 0 {
            // SAFETY: handle registered by the client via `SetEventHandle`.
            unsafe { SetEvent(self.event_handle as HANDLE) };
        }
    }

    fn handle_action(&mut self, now: Instant, action: StallAction) {
        match action {
            StallAction::None => {}
            StallAction::Warn { stalled_ms } => {
                tracing::warn!(
                    name = %self.endpoint_name,
                    stalled_ms,
                    buffer_frames = self.buffer_frames,
                    padding = self.tracker.last_padding,
                    frames_written = self.tracker.frames_written,
                    frames_consumed = self.tracker.frames_consumed,
                    "audio: WASAPI endpoint stalled (consumed 0 frames; likely an inactive virtual or disconnected audio device)"
                );
            }
            StallAction::ActivateNullSink { stalled_ms } => {
                if !self.tracker.warned {
                    self.tracker.warned = true;
                    tracing::warn!(
                        name = %self.endpoint_name,
                        stalled_ms,
                        buffer_frames = self.buffer_frames,
                        padding = self.tracker.last_padding,
                        frames_written = self.tracker.frames_written,
                        frames_consumed = self.tracker.frames_consumed,
                        "audio: WASAPI endpoint stalled (consumed 0 frames; likely an inactive virtual or disconnected audio device)"
                    );
                }
                self.activate_null_sink(now, stalled_ms);
            }
        }
    }
}

/// Spawns the lightweight background watchdog + null-sink event pacer for an
/// active `AudioState`. Stops cleanly when `watchdog_stop` is set.
fn spawn_watchdog(shared: Arc<Mutex<AudioState>>, stop: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new()
        .name("xiaohu-audio-watch".into())
        .spawn(move || {
            let mut last_watch = Instant::now();
            while !stop.load(Ordering::Acquire) {
                let (in_null, started, event_handle, period_ms) = {
                    let mut st = lock(&shared);
                    let now = Instant::now();
                    if now.saturating_duration_since(last_watch) >= Duration::from_millis(250) {
                        last_watch = now;
                        let ev_driven = st.event_driven;
                        let action = st.tracker.on_watchdog(now, ev_driven);
                        st.handle_action(now, action);
                    }
                    (
                        st.null_sink.is_some(),
                        st.tracker.started,
                        st.event_handle,
                        st.period_ms.clamp(5, 25),
                    )
                };
                if in_null && started && event_handle != 0 {
                    // SAFETY: event handle registered by the client via `SetEventHandle`.
                    unsafe { SetEvent(event_handle as HANDLE) };
                    std::thread::sleep(Duration::from_millis(period_ms));
                } else {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
}

// ============================================================================
// COM helpers (matching `modules::media` conventions)
// ============================================================================

#[repr(transparent)]
struct Vtable<const N: usize>([*const c_void; N]);
// SAFETY: static COM vtables hold immutable function pointers only.
unsafe impl<const N: usize> Sync for Vtable<N> {}

#[repr(C)]
struct Host {
    vtable: *const *const c_void,
}

impl Host {
    unsafe fn method<F: Copy>(this: *mut Host, slot: usize) -> F {
        // SAFETY: valid COM object pointer and vtable slot.
        let entry = unsafe { *(*this).vtable.add(slot) };
        // SAFETY: caller supplies the exact `extern "system"` signature of `slot`.
        unsafe { std::mem::transmute_copy(&entry) }
    }

    unsafe fn release(this: *mut Host) {
        if !this.is_null() {
            // SAFETY: slot 2 is `IUnknown::Release`.
            let f: extern "system" fn(*mut Host) -> u32 = unsafe { Self::method(this, 2) };
            f(this);
        }
    }
}

/// Reads `PKEY_Device_FriendlyName` from an `IMMDevice` via `OpenPropertyStore`.
fn read_device_friendly_name(device: *mut Host) -> String {
    if device.is_null() {
        return "unknown".to_owned();
    }
    // SAFETY: slot 4 of `IMMDevice` is `OpenPropertyStore(STGM_READ, &store)`.
    let open_props: extern "system" fn(*mut Host, u32, *mut *mut Host) -> HRESULT =
        unsafe { Host::method(device, 4) };
    let mut store: *mut Host = std::ptr::null_mut();
    if open_props(device, STGM_READ, &mut store) < 0 || store.is_null() {
        return "unknown".to_owned();
    }
    let mut pv = PropVariant {
        vt: 0,
        reserved1: 0,
        reserved2: 0,
        reserved3: 0,
        data: [0; 2],
    };
    // SAFETY: slot 5 of `IPropertyStore` is `GetValue(&key, &mut pv)`.
    let get_value: extern "system" fn(*mut Host, *const PropertyKey, *mut PropVariant) -> HRESULT =
        unsafe { Host::method(store, 5) };
    let name = if get_value(store, &PKEY_DEVICE_FRIENDLY_NAME, &mut pv) >= 0
        && pv.vt == VT_LPWSTR
        && pv.data[0] != 0
    {
        let ptr = pv.data[0] as *const u16;
        let mut len = 0usize;
        // SAFETY: NUL-terminated UTF-16 string returned by Windows property store.
        while len < 512 && unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: bounded length inside the returned buffer.
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        String::from_utf16_lossy(slice)
    } else {
        "unknown".to_owned()
    };
    // Free PROPVARIANT string allocation if present.
    if pv.vt == VT_LPWSTR && pv.data[0] != 0 {
        if let Some(clear) = crate::host::function("ole32.dll", "PropVariantClear") {
            // SAFETY: host `PropVariantClear(PROPVARIANT*)`.
            let clear: extern "system" fn(*mut PropVariant) -> HRESULT =
                unsafe { std::mem::transmute(clear) };
            clear(&mut pv);
        } else if let Some(free) = crate::host::function("ole32.dll", "CoTaskMemFree") {
            // SAFETY: host `CoTaskMemFree(void*)`.
            let free: extern "system" fn(*mut c_void) = unsafe { std::mem::transmute(free) };
            free(pv.data[0] as *mut c_void);
        }
    }
    // SAFETY: releasing our temporary `IPropertyStore`.
    unsafe { Host::release(store) };
    name
}

// ============================================================================
// IMMDeviceEnumerator proxy
// ============================================================================

#[repr(C)]
struct EnumeratorProxy {
    vtable: &'static Vtable<8>,
    host: *mut Host,
    refs: AtomicU32,
}

static ENUMERATOR_VTABLE: Vtable<8> = Vtable([
    enum_qi as *const c_void,
    enum_add_ref as *const c_void,
    enum_release as *const c_void,
    enum_audio_endpoints as *const c_void,
    enum_get_default_endpoint as *const c_void,
    enum_get_device as *const c_void,
    enum_register_cb as *const c_void,
    enum_unregister_cb as *const c_void,
]);

extern "system" fn enum_qi(
    this: *mut EnumeratorProxy,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked non-null.
    let id = unsafe { *iid };
    if id == IID_IUNKNOWN || id == IID_IMMDEVICE_ENUMERATOR {
        // SAFETY: checked non-null.
        unsafe { out.write(this.cast()) };
        enum_add_ref(this);
        return S_OK;
    }
    // SAFETY: valid proxy pointer.
    let host = unsafe { (*this).host };
    let qi: extern "system" fn(*mut Host, *const [u8; 16], *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 0) };
    qi(host, iid, out)
}

extern "system" fn enum_add_ref(this: *mut EnumeratorProxy) -> u32 {
    // SAFETY: valid proxy pointer.
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "system" fn enum_release(this: *mut EnumeratorProxy) -> u32 {
    // SAFETY: valid proxy pointer.
    let left = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        // SAFETY: last reference to Box-allocated proxy.
        let proxy = unsafe { Box::from_raw(this) };
        unsafe { Host::release(proxy.host) };
    }
    left
}

extern "system" fn enum_audio_endpoints(
    this: *mut EnumeratorProxy,
    flow: u32,
    state_mask: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, u32, u32, *mut *mut Host) -> HRESULT =
        unsafe { Host::method(host, 3) };
    let mut raw: *mut Host = std::ptr::null_mut();
    let hr = f(host, flow, state_mask, &mut raw);
    if hr < 0 || raw.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
        return hr;
    }
    let proxy = Box::new(CollectionProxy {
        vtable: &COLLECTION_VTABLE,
        host: raw,
        refs: AtomicU32::new(1),
    });
    unsafe { out.write(Box::into_raw(proxy).cast()) };
    hr
}

extern "system" fn enum_get_default_endpoint(
    this: *mut EnumeratorProxy,
    flow: u32,
    role: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, u32, u32, *mut *mut Host) -> HRESULT =
        unsafe { Host::method(host, 4) };
    let _hitch = xiaohu_gpu::hitch_audio();
    let _open = xiaohu_gpu::hitch_audio_open();
    let mut raw: *mut Host = std::ptr::null_mut();
    let hr = f(host, flow, role, &mut raw);
    if hr < 0 || raw.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
        return hr;
    }
    let name = read_device_friendly_name(raw);
    tracing::info!(name = %name, flow, role, "audio: WASAPI endpoint opened");
    let proxy = Box::new(DeviceProxy {
        vtable: &DEVICE_VTABLE,
        host: raw,
        name,
        refs: AtomicU32::new(1),
    });
    unsafe { out.write(Box::into_raw(proxy).cast()) };
    hr
}

extern "system" fn enum_get_device(
    this: *mut EnumeratorProxy,
    id: *const u16,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *const u16, *mut *mut Host) -> HRESULT =
        unsafe { Host::method(host, 5) };
    let _hitch = xiaohu_gpu::hitch_audio();
    let _open = xiaohu_gpu::hitch_audio_open();
    let mut raw: *mut Host = std::ptr::null_mut();
    let hr = f(host, id, &mut raw);
    if hr < 0 || raw.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
        return hr;
    }
    let name = read_device_friendly_name(raw);
    tracing::info!(name = %name, "audio: WASAPI endpoint opened (by id)");
    let proxy = Box::new(DeviceProxy {
        vtable: &DEVICE_VTABLE,
        host: raw,
        name,
        refs: AtomicU32::new(1),
    });
    unsafe { out.write(Box::into_raw(proxy).cast()) };
    hr
}

extern "system" fn enum_register_cb(this: *mut EnumeratorProxy, cb: *mut c_void) -> HRESULT {
    let _hitch = xiaohu_gpu::hitch_audio();
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut c_void) -> HRESULT = unsafe { Host::method(host, 6) };
    f(host, cb)
}

extern "system" fn enum_unregister_cb(this: *mut EnumeratorProxy, cb: *mut c_void) -> HRESULT {
    let _hitch = xiaohu_gpu::hitch_audio();
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut c_void) -> HRESULT = unsafe { Host::method(host, 7) };
    f(host, cb)
}

// ============================================================================
// IMMDeviceCollection proxy
// ============================================================================

#[repr(C)]
struct CollectionProxy {
    vtable: &'static Vtable<5>,
    host: *mut Host,
    refs: AtomicU32,
}

static COLLECTION_VTABLE: Vtable<5> = Vtable([
    coll_qi as *const c_void,
    coll_add_ref as *const c_void,
    coll_release as *const c_void,
    coll_get_count as *const c_void,
    coll_item as *const c_void,
]);

extern "system" fn coll_qi(
    this: *mut CollectionProxy,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *iid };
    if id == IID_IUNKNOWN || id == IID_IMMDEVICE_COLLECTION {
        unsafe { out.write(this.cast()) };
        coll_add_ref(this);
        return S_OK;
    }
    let host = unsafe { (*this).host };
    let qi: extern "system" fn(*mut Host, *const [u8; 16], *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 0) };
    qi(host, iid, out)
}

extern "system" fn coll_add_ref(this: *mut CollectionProxy) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "system" fn coll_release(this: *mut CollectionProxy) -> u32 {
    let left = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        let proxy = unsafe { Box::from_raw(this) };
        unsafe { Host::release(proxy.host) };
    }
    left
}

extern "system" fn coll_get_count(this: *mut CollectionProxy, count: *mut u32) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u32) -> HRESULT = unsafe { Host::method(host, 3) };
    f(host, count)
}

extern "system" fn coll_item(
    this: *mut CollectionProxy,
    index: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, u32, *mut *mut Host) -> HRESULT =
        unsafe { Host::method(host, 4) };
    let mut raw: *mut Host = std::ptr::null_mut();
    let hr = f(host, index, &mut raw);
    if hr < 0 || raw.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
        return hr;
    }
    let name = read_device_friendly_name(raw);
    let proxy = Box::new(DeviceProxy {
        vtable: &DEVICE_VTABLE,
        host: raw,
        name,
        refs: AtomicU32::new(1),
    });
    unsafe { out.write(Box::into_raw(proxy).cast()) };
    hr
}

// ============================================================================
// IMMDevice proxy
// ============================================================================

#[repr(C)]
struct DeviceProxy {
    vtable: &'static Vtable<7>,
    host: *mut Host,
    name: String,
    refs: AtomicU32,
}

static DEVICE_VTABLE: Vtable<7> = Vtable([
    dev_qi as *const c_void,
    dev_add_ref as *const c_void,
    dev_release as *const c_void,
    dev_activate as *const c_void,
    dev_open_props as *const c_void,
    dev_get_id as *const c_void,
    dev_get_state as *const c_void,
]);

extern "system" fn dev_qi(
    this: *mut DeviceProxy,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *iid };
    if id == IID_IUNKNOWN || id == IID_IMMDEVICE {
        unsafe { out.write(this.cast()) };
        dev_add_ref(this);
        return S_OK;
    }
    let host = unsafe { (*this).host };
    let qi: extern "system" fn(*mut Host, *const [u8; 16], *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 0) };
    qi(host, iid, out)
}

extern "system" fn dev_add_ref(this: *mut DeviceProxy) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "system" fn dev_release(this: *mut DeviceProxy) -> u32 {
    let left = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        let proxy = unsafe { Box::from_raw(this) };
        unsafe { Host::release(proxy.host) };
    }
    left
}

extern "system" fn dev_activate(
    this: *mut DeviceProxy,
    iid: *const [u8; 16],
    cls_ctx: u32,
    params: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *iid };
    if id == IID_ISPATIAL_AUDIO_CLIENT && stall_test_mode() == StallTestMode::FailActivate {
        let name = unsafe { &(*this).name };
        tracing::warn!(
            name = %name,
            "audio: XIAOHU_AUDIO_STALL_TEST=fail active — failing IMMDevice::Activate(ISpatialAudioClient)"
        );
        unsafe { out.write(std::ptr::null_mut()) };
        return E_FAIL;
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *const [u8; 16], u32, *mut c_void, *mut *mut Host) -> HRESULT =
        unsafe { Host::method(host, 3) };
    let mut raw: *mut Host = std::ptr::null_mut();
    let hr = f(host, iid, cls_ctx, params, &mut raw);
    if hr < 0 || raw.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
        return hr;
    }
    if id == IID_IAUDIO_CLIENT {
        let name = unsafe { (*this).name.clone() };
        let state = Arc::new(Mutex::new(AudioState::new(name)));
        let proxy = Box::new(AudioClientProxy {
            vtable: &AUDIO_CLIENT_VTABLE,
            host: raw,
            state,
            refs: AtomicU32::new(1),
        });
        unsafe { out.write(Box::into_raw(proxy).cast()) };
    } else if id == IID_ISPATIAL_AUDIO_CLIENT {
        let name = unsafe { (*this).name.clone() };
        let proxy = Box::new(SpatialAudioClientProxy {
            vtable: &SPATIAL_CLIENT_VTABLE,
            host: raw,
            name,
            refs: AtomicU32::new(1),
        });
        unsafe { out.write(Box::into_raw(proxy).cast()) };
    } else {
        tracing::info!(
            name = %unsafe { &(*this).name },
            iid = ?id,
            "audio: IMMDevice::Activate unwrapped interface"
        );
        unsafe { out.write(raw.cast()) };
    }
    hr
}

extern "system" fn dev_open_props(
    this: *mut DeviceProxy,
    access: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, u32, *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 4) };
    f(host, access, out)
}

extern "system" fn dev_get_id(this: *mut DeviceProxy, out: *mut *mut u16) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut *mut u16) -> HRESULT =
        unsafe { Host::method(host, 5) };
    f(host, out)
}

extern "system" fn dev_get_state(this: *mut DeviceProxy, out: *mut u32) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u32) -> HRESULT = unsafe { Host::method(host, 6) };
    f(host, out)
}

// ============================================================================
// IAudioClient proxy
// ============================================================================

#[repr(C)]
struct AudioClientProxy {
    vtable: &'static Vtable<15>,
    host: *mut Host,
    state: Arc<Mutex<AudioState>>,
    refs: AtomicU32,
}

static AUDIO_CLIENT_VTABLE: Vtable<15> = Vtable([
    ac_qi as *const c_void,
    ac_add_ref as *const c_void,
    ac_release as *const c_void,
    ac_initialize as *const c_void,
    ac_get_buffer_size as *const c_void,
    ac_get_stream_latency as *const c_void,
    ac_get_current_padding as *const c_void,
    ac_is_format_supported as *const c_void,
    ac_get_mix_format as *const c_void,
    ac_get_device_period as *const c_void,
    ac_start as *const c_void,
    ac_stop as *const c_void,
    ac_reset as *const c_void,
    ac_set_event_handle as *const c_void,
    ac_get_service as *const c_void,
]);

extern "system" fn ac_qi(
    this: *mut AudioClientProxy,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *iid };
    if id == IID_IUNKNOWN || id == IID_IAUDIO_CLIENT {
        unsafe { out.write(this.cast()) };
        ac_add_ref(this);
        return S_OK;
    }
    let host = unsafe { (*this).host };
    let qi: extern "system" fn(*mut Host, *const [u8; 16], *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 0) };
    qi(host, iid, out)
}

extern "system" fn ac_add_ref(this: *mut AudioClientProxy) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "system" fn ac_release(this: *mut AudioClientProxy) -> u32 {
    let left = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        let proxy = unsafe { Box::from_raw(this) };
        {
            let st = lock(&proxy.state);
            st.watchdog_stop.store(true, Ordering::Release);
        }
        unsafe { Host::release(proxy.host) };
    }
    left
}

#[allow(clippy::too_many_arguments)]
extern "system" fn ac_initialize(
    this: *mut AudioClientProxy,
    share_mode: u32,
    stream_flags: u32,
    hns_buffer_duration: i64,
    hns_periodicity: i64,
    format: *const WaveFormatEx,
    session_guid: *const [u8; 16],
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(
        *mut Host,
        u32,
        u32,
        i64,
        i64,
        *const WaveFormatEx,
        *const [u8; 16],
    ) -> HRESULT = unsafe { Host::method(host, 3) };
    let hr = f(
        host,
        share_mode,
        stream_flags,
        hns_buffer_duration,
        hns_periodicity,
        format,
        session_guid,
    );
    if hr >= 0 {
        // Query the actual buffer size right away so stall thresholds are exact.
        let mut buf_frames = 0u32;
        let get_buf: extern "system" fn(*mut Host, *mut u32) -> HRESULT =
            unsafe { Host::method(host, 4) };
        let _ = get_buf(host, &mut buf_frames);
        let mut default_period = 0i64;
        let mut min_period = 0i64;
        let get_period: extern "system" fn(*mut Host, *mut i64, *mut i64) -> HRESULT =
            unsafe { Host::method(host, 9) };
        let _ = get_period(host, &mut default_period, &mut min_period);

        let mut st = lock(unsafe { &(*this).state });
        if !format.is_null() {
            // SAFETY: caller passed a valid `WAVEFORMATEX`.
            let fmt = unsafe { format.read_unaligned() };
            if fmt.samples_per_sec > 0 {
                st.sample_rate = fmt.samples_per_sec;
            }
            if fmt.channels > 0 {
                st.channels = fmt.channels;
            }
            if fmt.block_align > 0 {
                st.block_align = fmt.block_align;
            }
        }
        if buf_frames > 0 {
            st.buffer_frames = buf_frames;
            st.tracker.buffer_frames = buf_frames;
        }
        let period_hns = if hns_periodicity > 0 {
            hns_periodicity
        } else if default_period > 0 {
            default_period
        } else {
            100_000
        };
        st.period_ms = ((period_hns / 10_000) as u64).clamp(5, 25);
        st.event_driven = (stream_flags & AUDCLNT_STREAMFLAGS_EVENTCALLBACK) != 0;
        tracing::info!(
            name = %st.endpoint_name,
            sample_rate = st.sample_rate,
            channels = st.channels,
            block_align = st.block_align,
            buffer_frames = st.buffer_frames,
            share_mode,
            event_driven = st.event_driven,
            "audio: WASAPI client initialized"
        );
        if st.sim_stall {
            let need = (st.buffer_frames as usize).saturating_mul(st.block_align as usize);
            st.sim_scratch.resize(need, 0);
            tracing::warn!(
                name = %st.endpoint_name,
                buffer_frames = st.buffer_frames,
                "audio: XIAOHU_AUDIO_STALL_TEST=1 active — simulating a dead non-consuming WASAPI endpoint"
            );
        }
    }
    hr
}

extern "system" fn ac_get_buffer_size(this: *mut AudioClientProxy, out: *mut u32) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u32) -> HRESULT = unsafe { Host::method(host, 4) };
    let hr = f(host, out);
    if hr >= 0 && !out.is_null() {
        let frames = unsafe { *out };
        let mut st = lock(unsafe { &(*this).state });
        if frames > 0 {
            st.buffer_frames = frames;
            st.tracker.buffer_frames = frames;
        }
    }
    hr
}

extern "system" fn ac_get_stream_latency(this: *mut AudioClientProxy, out: *mut i64) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut i64) -> HRESULT = unsafe { Host::method(host, 5) };
    f(host, out)
}

extern "system" fn ac_get_current_padding(this: *mut AudioClientProxy, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    {
        let mut st = lock(unsafe { &(*this).state });
        let now = Instant::now();
        if let Some(null) = st.null_sink.as_mut() {
            unsafe { out.write(null.current_padding(now)) };
            return S_OK;
        }
        if st.sim_stall {
            let pad = st.sim_padding;
            let action = st.tracker.on_padding(now, pad);
            st.handle_action(now, action);
            if let Some(null) = st.null_sink.as_mut() {
                unsafe { out.write(null.current_padding(now)) };
            } else {
                unsafe { out.write(pad) };
            }
            return S_OK;
        }
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u32) -> HRESULT = unsafe { Host::method(host, 6) };
    let hr = f(host, out);
    if hr >= 0 {
        let pad = unsafe { *out };
        let mut st = lock(unsafe { &(*this).state });
        let now = Instant::now();
        let action = st.tracker.on_padding(now, pad);
        st.handle_action(now, action);
        if let Some(null) = st.null_sink.as_mut() {
            unsafe { out.write(null.current_padding(now)) };
        }
    }
    hr
}

extern "system" fn ac_is_format_supported(
    this: *mut AudioClientProxy,
    share_mode: u32,
    format: *const WaveFormatEx,
    closest: *mut *mut c_void,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, u32, *const WaveFormatEx, *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 7) };
    f(host, share_mode, format, closest)
}

extern "system" fn ac_get_mix_format(
    this: *mut AudioClientProxy,
    out: *mut *mut c_void,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 8) };
    f(host, out)
}

extern "system" fn ac_get_device_period(
    this: *mut AudioClientProxy,
    default_period: *mut i64,
    min_period: *mut i64,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut i64, *mut i64) -> HRESULT =
        unsafe { Host::method(host, 9) };
    f(host, default_period, min_period)
}

extern "system" fn ac_start(this: *mut AudioClientProxy) -> HRESULT {
    let (sim_stall, force_null, event_handle, shared, stop) = {
        let mut st = lock(unsafe { &(*this).state });
        let now = Instant::now();
        st.tracker.on_start(now);
        let force_null = st.tracker.mode == FallbackMode::ForceNull;
        if force_null && st.null_sink.is_none() {
            st.activate_null_sink(now, 0);
        }
        st.watchdog_stop.store(true, Ordering::Release);
        let stop = Arc::new(AtomicBool::new(false));
        st.watchdog_stop = Arc::clone(&stop);
        (
            st.sim_stall,
            force_null || st.null_sink.is_some(),
            st.event_handle,
            Arc::clone(unsafe { &(*this).state }),
            stop,
        )
    };
    spawn_watchdog(shared, stop);
    if force_null {
        return S_OK;
    }
    if sim_stall {
        // Signal once so event-driven clients fill the buffer, then stop consuming.
        if event_handle != 0 {
            unsafe { SetEvent(event_handle as HANDLE) };
        }
        return S_OK;
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host) -> HRESULT = unsafe { Host::method(host, 10) };
    f(host)
}

extern "system" fn ac_stop(this: *mut AudioClientProxy) -> HRESULT {
    let bypass = {
        let mut st = lock(unsafe { &(*this).state });
        st.tracker.on_stop();
        st.watchdog_stop.store(true, Ordering::Release);
        st.sim_stall || st.null_sink.is_some()
    };
    if bypass {
        return S_OK;
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host) -> HRESULT = unsafe { Host::method(host, 11) };
    f(host)
}

extern "system" fn ac_reset(this: *mut AudioClientProxy) -> HRESULT {
    let bypass = {
        let mut st = lock(unsafe { &(*this).state });
        let now = Instant::now();
        st.tracker.on_reset();
        st.sim_padding = 0;
        if let Some(null) = st.null_sink.as_mut() {
            null.reset(now);
        }
        st.sim_stall || st.null_sink.is_some()
    };
    if bypass {
        return S_OK;
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host) -> HRESULT = unsafe { Host::method(host, 12) };
    f(host)
}

extern "system" fn ac_set_event_handle(this: *mut AudioClientProxy, handle: HANDLE) -> HRESULT {
    {
        let mut st = lock(unsafe { &(*this).state });
        st.event_handle = handle as usize;
        if st.sim_stall || st.null_sink.is_some() {
            return S_OK;
        }
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, HANDLE) -> HRESULT = unsafe { Host::method(host, 13) };
    f(host, handle)
}

extern "system" fn ac_get_service(
    this: *mut AudioClientProxy,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *const [u8; 16], *mut *mut Host) -> HRESULT =
        unsafe { Host::method(host, 14) };
    let mut raw: *mut Host = std::ptr::null_mut();
    let hr = f(host, iid, &mut raw);
    if hr < 0 || raw.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
        return hr;
    }
    let id = unsafe { *iid };
    if id == IID_IAUDIO_RENDER_CLIENT {
        let proxy = Box::new(RenderClientProxy {
            vtable: &RENDER_CLIENT_VTABLE,
            host: raw,
            state: Arc::clone(unsafe { &(*this).state }),
            refs: AtomicU32::new(1),
        });
        unsafe { out.write(Box::into_raw(proxy).cast()) };
    } else if id == IID_IAUDIO_CLOCK {
        let proxy = Box::new(AudioClockProxy {
            vtable: &AUDIO_CLOCK_VTABLE,
            host: raw,
            state: Arc::clone(unsafe { &(*this).state }),
            refs: AtomicU32::new(1),
        });
        unsafe { out.write(Box::into_raw(proxy).cast()) };
    } else {
        unsafe { out.write(raw.cast()) };
    }
    hr
}

// ============================================================================
// IAudioRenderClient proxy
// ============================================================================

#[repr(C)]
struct RenderClientProxy {
    vtable: &'static Vtable<5>,
    host: *mut Host,
    state: Arc<Mutex<AudioState>>,
    refs: AtomicU32,
}

static RENDER_CLIENT_VTABLE: Vtable<5> = Vtable([
    rc_qi as *const c_void,
    rc_add_ref as *const c_void,
    rc_release as *const c_void,
    rc_get_buffer as *const c_void,
    rc_release_buffer as *const c_void,
]);

extern "system" fn rc_qi(
    this: *mut RenderClientProxy,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *iid };
    if id == IID_IUNKNOWN || id == IID_IAUDIO_RENDER_CLIENT {
        unsafe { out.write(this.cast()) };
        rc_add_ref(this);
        return S_OK;
    }
    let host = unsafe { (*this).host };
    let qi: extern "system" fn(*mut Host, *const [u8; 16], *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 0) };
    qi(host, iid, out)
}

extern "system" fn rc_add_ref(this: *mut RenderClientProxy) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "system" fn rc_release(this: *mut RenderClientProxy) -> u32 {
    let left = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        let proxy = unsafe { Box::from_raw(this) };
        unsafe { Host::release(proxy.host) };
    }
    left
}

extern "system" fn rc_get_buffer(
    this: *mut RenderClientProxy,
    frames: u32,
    out: *mut *mut u8,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    {
        let mut st = lock(unsafe { &(*this).state });
        let now = Instant::now();
        if let Some(null) = st.null_sink.as_mut() {
            return match null.get_buffer(now, frames) {
                Some(ptr) => {
                    unsafe { out.write(ptr) };
                    S_OK
                }
                None => {
                    unsafe { out.write(std::ptr::null_mut()) };
                    AUDCLNT_E_BUFFER_TOO_LARGE
                }
            };
        }
        if st.sim_stall {
            if u64::from(st.sim_padding) + u64::from(frames) > u64::from(st.buffer_frames) {
                unsafe { out.write(std::ptr::null_mut()) };
                return AUDCLNT_E_BUFFER_TOO_LARGE;
            }
            let need = (frames as usize).saturating_mul(st.block_align as usize);
            if st.sim_scratch.len() < need {
                st.sim_scratch.resize(need, 0);
            }
            unsafe { out.write(st.sim_scratch.as_mut_ptr()) };
            return S_OK;
        }
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, u32, *mut *mut u8) -> HRESULT =
        unsafe { Host::method(host, 3) };
    f(host, frames, out)
}

extern "system" fn rc_release_buffer(
    this: *mut RenderClientProxy,
    frames: u32,
    flags: u32,
) -> HRESULT {
    {
        let mut st = lock(unsafe { &(*this).state });
        let now = Instant::now();
        st.tracker.on_release_buffer(frames);
        if let Some(null) = st.null_sink.as_mut() {
            null.release_buffer(now, frames);
            return S_OK;
        }
        if st.sim_stall {
            st.sim_padding = st.sim_padding.saturating_add(frames).min(st.buffer_frames);
            return S_OK;
        }
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, u32, u32) -> HRESULT = unsafe { Host::method(host, 4) };
    f(host, frames, flags)
}

// ============================================================================
// IAudioClock proxy
// ============================================================================

#[repr(C)]
struct AudioClockProxy {
    vtable: &'static Vtable<6>,
    host: *mut Host,
    state: Arc<Mutex<AudioState>>,
    refs: AtomicU32,
}

static AUDIO_CLOCK_VTABLE: Vtable<6> = Vtable([
    clk_qi as *const c_void,
    clk_add_ref as *const c_void,
    clk_release as *const c_void,
    clk_get_frequency as *const c_void,
    clk_get_position as *const c_void,
    clk_get_characteristics as *const c_void,
]);

extern "system" fn clk_qi(
    this: *mut AudioClockProxy,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *iid };
    if id == IID_IUNKNOWN || id == IID_IAUDIO_CLOCK {
        unsafe { out.write(this.cast()) };
        clk_add_ref(this);
        return S_OK;
    }
    let host = unsafe { (*this).host };
    let qi: extern "system" fn(*mut Host, *const [u8; 16], *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 0) };
    qi(host, iid, out)
}

extern "system" fn clk_add_ref(this: *mut AudioClockProxy) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "system" fn clk_release(this: *mut AudioClockProxy) -> u32 {
    let left = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        let proxy = unsafe { Box::from_raw(this) };
        unsafe { Host::release(proxy.host) };
    }
    left
}

extern "system" fn clk_get_frequency(this: *mut AudioClockProxy, freq: *mut u64) -> HRESULT {
    if freq.is_null() {
        return E_POINTER;
    }
    {
        let st = lock(unsafe { &(*this).state });
        if st.sim_stall || st.null_sink.is_some() {
            unsafe { freq.write(u64::from(st.sample_rate)) };
            return S_OK;
        }
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u64) -> HRESULT = unsafe { Host::method(host, 3) };
    f(host, freq)
}

extern "system" fn clk_get_position(
    this: *mut AudioClockProxy,
    pos: *mut u64,
    qpc: *mut u64,
) -> HRESULT {
    if pos.is_null() {
        return E_POINTER;
    }
    {
        let mut st = lock(unsafe { &(*this).state });
        let now = Instant::now();
        if let Some(null) = st.null_sink.as_mut() {
            unsafe { pos.write(null.position(now)) };
            if !qpc.is_null() {
                unsafe { qpc.write(0) };
            }
            return S_OK;
        }
        if st.sim_stall {
            unsafe { pos.write(0) };
            if !qpc.is_null() {
                unsafe { qpc.write(0) };
            }
            return S_OK;
        }
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u64, *mut u64) -> HRESULT =
        unsafe { Host::method(host, 4) };
    f(host, pos, qpc)
}

extern "system" fn clk_get_characteristics(this: *mut AudioClockProxy, out: *mut u32) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u32) -> HRESULT = unsafe { Host::method(host, 5) };
    f(host, out)
}

// ============================================================================
// ISpatialAudioClient / ISpatialAudioObjectRenderStream / NullSpatialObject
// ============================================================================

struct SpatialStreamState {
    endpoint_name: String,
    bytes_per_sample: u32,
    max_frames: u32,
    max_dynamic: u32,
    period_ms: u64,
    title_event: usize,
    dummy_event: usize,
    updates: Arc<AtomicU64>,
    null_active: Arc<AtomicBool>,
    watchdog_stop: Arc<AtomicBool>,
    mode: FallbackMode,
}

impl Drop for SpatialStreamState {
    fn drop(&mut self) {
        self.watchdog_stop.store(true, Ordering::Release);
        if self.dummy_event != 0 {
            // SAFETY: handle created by `CreateEventW` in `sac_activate_stream`.
            unsafe { CloseHandle(self.dummy_event as HANDLE) };
            self.dummy_event = 0;
        }
    }
}

fn spawn_spatial_watchdog(
    endpoint_name: String,
    title_event: usize,
    period_ms: u64,
    mode: FallbackMode,
    updates: Arc<AtomicU64>,
    null_active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    let _ = std::thread::Builder::new()
        .name("xiaohu-spatial-audio-watchdog".into())
        .spawn(move || {
            let mut last_updates = updates.load(Ordering::Acquire);
            let mut stall_since = Instant::now();
            let mut warned = false;
            let pacer_period = Duration::from_millis(period_ms.clamp(5, 25));

            if mode == FallbackMode::ForceNull {
                null_active.store(true, Ordering::Release);
                tracing::warn!(
                    name = %endpoint_name,
                    "audio: switching WASAPI spatial stream to clock-paced null sink (forced)"
                );
            }

            while !stop.load(Ordering::Acquire) {
                if null_active.load(Ordering::Acquire) {
                    if title_event != 0 {
                        // SAFETY: event handle supplied by the title in activation params.
                        unsafe { SetEvent(title_event as HANDLE) };
                    }
                    std::thread::sleep(pacer_period);
                    continue;
                }

                std::thread::sleep(Duration::from_millis(100));
                if stop.load(Ordering::Acquire) {
                    break;
                }

                let cur = updates.load(Ordering::Acquire);
                if cur != last_updates {
                    last_updates = cur;
                    stall_since = Instant::now();
                    continue;
                }

                let elapsed = stall_since.elapsed();
                if !warned && elapsed >= STALL_WARN_AFTER {
                    warned = true;
                    tracing::warn!(
                        name = %endpoint_name,
                        stalled_ms = elapsed.as_millis() as u64,
                        updates = cur,
                        "audio: WASAPI endpoint stalled (spatial stream: 0 frames consumed / EventHandle not signaled; likely an inactive virtual or disconnected audio device — pick active speakers/headphones in Windows Sound settings)"
                    );
                }
                if mode == FallbackMode::OnStall && elapsed >= STALL_FALLBACK_AFTER {
                    null_active.store(true, Ordering::Release);
                    tracing::warn!(
                        name = %endpoint_name,
                        stalled_ms = elapsed.as_millis() as u64,
                        updates = cur,
                        "audio: switching stalled WASAPI spatial stream to clock-paced null sink (silent fallback so the game does not stall)"
                    );
                }
            }
        });
}

#[repr(C)]
struct SpatialAudioClientProxy {
    vtable: &'static Vtable<11>,
    host: *mut Host,
    name: String,
    refs: AtomicU32,
}

static SPATIAL_CLIENT_VTABLE: Vtable<11> = Vtable([
    sac_qi as *const c_void,
    sac_add_ref as *const c_void,
    sac_release as *const c_void,
    sac_get_static_pos as *const c_void,
    sac_get_native_mask as *const c_void,
    sac_get_max_dynamic as *const c_void,
    sac_get_format_enum as *const c_void,
    sac_get_max_frame_count as *const c_void,
    sac_is_format_supported as *const c_void,
    sac_is_stream_available as *const c_void,
    sac_activate_stream as *const c_void,
]);

extern "system" fn sac_qi(
    this: *mut SpatialAudioClientProxy,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *iid };
    if id == IID_IUNKNOWN || id == IID_ISPATIAL_AUDIO_CLIENT {
        unsafe { out.write(this.cast()) };
        sac_add_ref(this);
        return S_OK;
    }
    let host = unsafe { (*this).host };
    let qi: extern "system" fn(*mut Host, *const [u8; 16], *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 0) };
    qi(host, iid, out)
}

extern "system" fn sac_add_ref(this: *mut SpatialAudioClientProxy) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "system" fn sac_release(this: *mut SpatialAudioClientProxy) -> u32 {
    let left = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        let proxy = unsafe { Box::from_raw(this) };
        unsafe { Host::release(proxy.host) };
    }
    left
}

extern "system" fn sac_get_static_pos(
    this: *mut SpatialAudioClientProxy,
    obj_type: u32,
    x: *mut f32,
    y: *mut f32,
    z: *mut f32,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, u32, *mut f32, *mut f32, *mut f32) -> HRESULT =
        unsafe { Host::method(host, 3) };
    f(host, obj_type, x, y, z)
}

extern "system" fn sac_get_native_mask(
    this: *mut SpatialAudioClientProxy,
    mask: *mut u32,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u32) -> HRESULT = unsafe { Host::method(host, 4) };
    f(host, mask)
}

extern "system" fn sac_get_max_dynamic(
    this: *mut SpatialAudioClientProxy,
    value: *mut u32,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u32) -> HRESULT = unsafe { Host::method(host, 5) };
    f(host, value)
}

extern "system" fn sac_get_format_enum(
    this: *mut SpatialAudioClientProxy,
    out: *mut *mut c_void,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 6) };
    f(host, out)
}

extern "system" fn sac_get_max_frame_count(
    this: *mut SpatialAudioClientProxy,
    fmt: *const WaveFormatEx,
    out: *mut u32,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *const WaveFormatEx, *mut u32) -> HRESULT =
        unsafe { Host::method(host, 7) };
    f(host, fmt, out)
}

extern "system" fn sac_is_format_supported(
    this: *mut SpatialAudioClientProxy,
    fmt: *const WaveFormatEx,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *const WaveFormatEx) -> HRESULT =
        unsafe { Host::method(host, 8) };
    f(host, fmt)
}

extern "system" fn sac_is_stream_available(
    this: *mut SpatialAudioClientProxy,
    stream_uuid: *const [u8; 16],
    aux_info: *const PropVariant,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *const [u8; 16], *const PropVariant) -> HRESULT =
        unsafe { Host::method(host, 9) };
    f(host, stream_uuid, aux_info)
}

extern "system" fn sac_activate_stream(
    this: *mut SpatialAudioClientProxy,
    activation_params: *const PropVariant,
    riid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if riid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let host = unsafe { (*this).host };
    let endpoint_name = unsafe { (*this).name.clone() };
    let sim_stall = stall_test_enabled();
    let mode = fallback_mode();

    let mut sample_rate = 48_000u32;
    let mut bytes_per_sample = 4u32;
    let mut max_frames = 480u32;
    let mut max_dynamic = 0u32;
    let mut title_event = 0usize;
    let mut dummy_event = 0usize;
    let mut blob_copy: Vec<u8>;
    let local_pv: PropVariant;
    let mut pass_params = activation_params;

    if !activation_params.is_null() {
        // SAFETY: caller passed a valid `PROPVARIANT`.
        let pv = unsafe { &*activation_params };
        let cb_size = pv.data[0] as u32 as usize;
        let blob_ptr = pv.data[1] as *const u8;
        if pv.vt == VT_BLOB
            && cb_size >= std::mem::size_of::<SpatialActivationParams>()
            && !blob_ptr.is_null()
        {
            // SAFETY: checked `cb_size >= sizeof(SpatialActivationParams)`.
            let sp = unsafe { blob_ptr.cast::<SpatialActivationParams>().read_unaligned() };
            title_event = sp.event_handle as usize;
            max_dynamic = sp.max_dynamic_object_count;
            let fmt_ptr = sp.object_format;
            if !fmt_ptr.is_null() {
                // SAFETY: caller's `WAVEFORMATEX`.
                let fmt = unsafe { fmt_ptr.read_unaligned() };
                if fmt.samples_per_sec > 0 {
                    sample_rate = fmt.samples_per_sec;
                }
                if fmt.bits_per_sample >= 8 {
                    bytes_per_sample = u32::from(fmt.bits_per_sample / 8).max(2);
                }
                let mut queried = 0u32;
                let get_max: extern "system" fn(*mut Host, *const WaveFormatEx, *mut u32) -> HRESULT =
                    unsafe { Host::method(host, 7) };
                if get_max(host, fmt_ptr, &mut queried) >= 0 && queried > 0 {
                    max_frames = queried;
                }
            }
            if sim_stall && title_event != 0 {
                // Replace the title's EventHandle with a private unsignaled event so
                // Windows never wakes the title's audio render thread, faithfully
                // simulating a dead/non-consuming virtual audio endpoint.
                let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
                if !ev.is_null() {
                    dummy_event = ev as usize;
                    // SAFETY: `cb_size` bytes belong to the caller's blob.
                    blob_copy = unsafe { std::slice::from_raw_parts(blob_ptr, cb_size) }.to_vec();
                    let ev_bytes = (ev as usize).to_ne_bytes();
                    // `event_handle` is at byte offset 24 in `SpatialActivationParams` (packed(1)).
                    blob_copy[24..24 + std::mem::size_of::<usize>()].copy_from_slice(&ev_bytes);
                    local_pv = PropVariant {
                        vt: VT_BLOB,
                        reserved1: 0,
                        reserved2: 0,
                        reserved3: 0,
                        data: [cb_size, blob_copy.as_mut_ptr() as usize],
                    };
                    pass_params = &local_pv;
                }
            }
        }
    }

    let f: extern "system" fn(*mut Host, *const PropVariant, *const [u8; 16], *mut *mut Host) -> HRESULT =
        unsafe { Host::method(host, 10) };
    let _hitch = xiaohu_gpu::hitch_audio();
    let _open = xiaohu_gpu::hitch_audio_open();
    let mut raw: *mut Host = std::ptr::null_mut();
    let hr = f(host, pass_params, riid, &mut raw);
    if hr < 0 || raw.is_null() {
        if dummy_event != 0 {
            unsafe { CloseHandle(dummy_event as HANDLE) };
        }
        unsafe { out.write(std::ptr::null_mut()) };
        return hr;
    }

    let period_ms = ((u64::from(max_frames) * 1000) / u64::from(sample_rate.max(8_000))).clamp(5, 25);
    tracing::info!(
        name = %endpoint_name,
        sample_rate,
        max_frames,
        max_dynamic,
        period_ms,
        has_event = title_event != 0,
        "audio: WASAPI spatial stream activated"
    );
    if sim_stall {
        tracing::warn!(
            name = %endpoint_name,
            "audio: XIAOHU_AUDIO_STALL_TEST=1 active — withholding spatial EventHandle to simulate a dead non-consuming endpoint"
        );
    }

    let id = unsafe { *riid };
    if id == IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM
        || id == IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM_BASE
    {
        let state = Arc::new(Mutex::new(SpatialStreamState {
            endpoint_name,
            bytes_per_sample,
            max_frames,
            max_dynamic,
            period_ms,
            title_event,
            dummy_event,
            updates: Arc::new(AtomicU64::new(0)),
            null_active: Arc::new(AtomicBool::new(false)),
            watchdog_stop: Arc::new(AtomicBool::new(false)),
            mode,
        }));
        let proxy = Box::new(SpatialStreamProxy {
            vtable: &SPATIAL_STREAM_VTABLE,
            host: raw,
            state,
            refs: AtomicU32::new(1),
        });
        unsafe { out.write(Box::into_raw(proxy).cast()) };
    } else {
        if dummy_event != 0 {
            unsafe { CloseHandle(dummy_event as HANDLE) };
        }
        unsafe { out.write(raw.cast()) };
    }
    hr
}

#[repr(C)]
struct SpatialStreamProxy {
    vtable: &'static Vtable<11>,
    host: *mut Host,
    state: Arc<Mutex<SpatialStreamState>>,
    refs: AtomicU32,
}

static SPATIAL_STREAM_VTABLE: Vtable<11> = Vtable([
    ss_qi as *const c_void,
    ss_add_ref as *const c_void,
    ss_release as *const c_void,
    ss_get_avail_dynamic as *const c_void,
    ss_get_service as *const c_void,
    ss_start as *const c_void,
    ss_stop as *const c_void,
    ss_reset as *const c_void,
    ss_begin_updating as *const c_void,
    ss_end_updating as *const c_void,
    ss_activate_object as *const c_void,
]);

extern "system" fn ss_qi(
    this: *mut SpatialStreamProxy,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *iid };
    if id == IID_IUNKNOWN
        || id == IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM
        || id == IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM_BASE
    {
        unsafe { out.write(this.cast()) };
        ss_add_ref(this);
        return S_OK;
    }
    let host = unsafe { (*this).host };
    let qi: extern "system" fn(*mut Host, *const [u8; 16], *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 0) };
    qi(host, iid, out)
}

extern "system" fn ss_add_ref(this: *mut SpatialStreamProxy) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "system" fn ss_release(this: *mut SpatialStreamProxy) -> u32 {
    let left = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        let _hitch = xiaohu_gpu::hitch_audio();
        let proxy = unsafe { Box::from_raw(this) };
        {
            let st = lock(&proxy.state);
            st.watchdog_stop.store(true, Ordering::Release);
        }
        unsafe { Host::release(proxy.host) };
    }
    left
}

extern "system" fn ss_get_avail_dynamic(this: *mut SpatialStreamProxy, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    {
        let st = lock(unsafe { &(*this).state });
        if st.null_active.load(Ordering::Acquire) {
            unsafe { out.write(st.max_dynamic) };
            return S_OK;
        }
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u32) -> HRESULT = unsafe { Host::method(host, 3) };
    f(host, out)
}

extern "system" fn ss_get_service(
    this: *mut SpatialStreamProxy,
    riid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *const [u8; 16], *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 4) };
    f(host, riid, out)
}

extern "system" fn ss_start(this: *mut SpatialStreamProxy) -> HRESULT {
    let (name, title_event, period_ms, mode, updates, null_active, stop) = {
        let mut st = lock(unsafe { &(*this).state });
        st.watchdog_stop.store(true, Ordering::Release);
        let stop = Arc::new(AtomicBool::new(false));
        st.watchdog_stop = Arc::clone(&stop);
        (
            st.endpoint_name.clone(),
            st.title_event,
            st.period_ms,
            st.mode,
            Arc::clone(&st.updates),
            Arc::clone(&st.null_active),
            stop,
        )
    };
    let hr = if mode == FallbackMode::ForceNull {
        S_OK
    } else {
        let host = unsafe { (*this).host };
        let f: extern "system" fn(*mut Host) -> HRESULT = unsafe { Host::method(host, 5) };
        f(host)
    };
    if hr >= 0 {
        spawn_spatial_watchdog(name, title_event, period_ms, mode, updates, null_active, stop);
    }
    hr
}

extern "system" fn ss_stop(this: *mut SpatialStreamProxy) -> HRESULT {
    let bypass = {
        let st = lock(unsafe { &(*this).state });
        st.watchdog_stop.store(true, Ordering::Release);
        st.null_active.load(Ordering::Acquire)
    };
    if bypass {
        return S_OK;
    }
    let _hitch = xiaohu_gpu::hitch_audio();
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host) -> HRESULT = unsafe { Host::method(host, 6) };
    f(host)
}

extern "system" fn ss_reset(this: *mut SpatialStreamProxy) -> HRESULT {
    let bypass = {
        let st = lock(unsafe { &(*this).state });
        st.null_active.load(Ordering::Acquire)
    };
    if bypass {
        return S_OK;
    }
    let _hitch = xiaohu_gpu::hitch_audio();
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host) -> HRESULT = unsafe { Host::method(host, 7) };
    f(host)
}

extern "system" fn ss_begin_updating(
    this: *mut SpatialStreamProxy,
    avail_dyn: *mut u32,
    frame_count: *mut u32,
) -> HRESULT {
    {
        let st = lock(unsafe { &(*this).state });
        st.updates.fetch_add(1, Ordering::Relaxed);
        if st.null_active.load(Ordering::Acquire) {
            if !avail_dyn.is_null() {
                unsafe { avail_dyn.write(st.max_dynamic) };
            }
            if !frame_count.is_null() {
                unsafe { frame_count.write(st.max_frames) };
            }
            return S_OK;
        }
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut u32, *mut u32) -> HRESULT =
        unsafe { Host::method(host, 8) };
    f(host, avail_dyn, frame_count)
}

extern "system" fn ss_end_updating(this: *mut SpatialStreamProxy) -> HRESULT {
    {
        let st = lock(unsafe { &(*this).state });
        if st.null_active.load(Ordering::Acquire) {
            return S_OK;
        }
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host) -> HRESULT = unsafe { Host::method(host, 9) };
    f(host)
}

extern "system" fn ss_activate_object(
    this: *mut SpatialStreamProxy,
    obj_type: u32,
    out: *mut *mut c_void,
) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    {
        let st = lock(unsafe { &(*this).state });
        if st.null_active.load(Ordering::Acquire) {
            let byte_len = (st.max_frames as usize)
                .saturating_mul(st.bytes_per_sample as usize)
                .max(1920);
            let obj = Box::new(NullSpatialObject {
                vtable: &NULL_SPATIAL_OBJECT_VTABLE,
                obj_type,
                active: AtomicBool::new(true),
                buf: vec![0u8; byte_len],
                refs: AtomicU32::new(1),
            });
            unsafe { out.write(Box::into_raw(obj).cast()) };
            return S_OK;
        }
    }
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, u32, *mut *mut c_void) -> HRESULT =
        unsafe { Host::method(host, 10) };
    f(host, obj_type, out)
}

#[repr(C)]
struct NullSpatialObject {
    vtable: &'static Vtable<9>,
    obj_type: u32,
    active: AtomicBool,
    buf: Vec<u8>,
    refs: AtomicU32,
}

static NULL_SPATIAL_OBJECT_VTABLE: Vtable<9> = Vtable([
    nso_qi as *const c_void,
    nso_add_ref as *const c_void,
    nso_release as *const c_void,
    nso_get_buffer as *const c_void,
    nso_set_eos as *const c_void,
    nso_is_active as *const c_void,
    nso_get_type as *const c_void,
    nso_set_pos as *const c_void,
    nso_set_vol as *const c_void,
]);

extern "system" fn nso_qi(
    this: *mut NullSpatialObject,
    iid: *const [u8; 16],
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let id = unsafe { *iid };
    if id == IID_IUNKNOWN || id == IID_ISPATIAL_AUDIO_OBJECT || id == IID_ISPATIAL_AUDIO_OBJECT_BASE
    {
        unsafe { out.write(this.cast()) };
        nso_add_ref(this);
        return S_OK;
    }
    unsafe { out.write(std::ptr::null_mut()) };
    0x8000_4002_u32 as i32 // E_NOINTERFACE
}

extern "system" fn nso_add_ref(this: *mut NullSpatialObject) -> u32 {
    unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "system" fn nso_release(this: *mut NullSpatialObject) -> u32 {
    let left = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        let _ = unsafe { Box::from_raw(this) };
    }
    left
}

extern "system" fn nso_get_buffer(
    this: *mut NullSpatialObject,
    buf: *mut *mut u8,
    len: *mut u32,
) -> HRESULT {
    if buf.is_null() || len.is_null() {
        return E_POINTER;
    }
    let this = unsafe { &mut *this };
    unsafe {
        buf.write(this.buf.as_mut_ptr());
        len.write(this.buf.len() as u32);
    }
    S_OK
}

extern "system" fn nso_set_eos(this: *mut NullSpatialObject, _frames: u32) -> HRESULT {
    unsafe { (*this).active.store(false, Ordering::Relaxed) };
    S_OK
}

extern "system" fn nso_is_active(this: *mut NullSpatialObject, out: *mut i32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    let active = unsafe { (*this).active.load(Ordering::Relaxed) };
    unsafe { out.write(i32::from(active)) };
    S_OK
}

extern "system" fn nso_get_type(this: *mut NullSpatialObject, out: *mut u32) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    unsafe { out.write((*this).obj_type) };
    S_OK
}

extern "system" fn nso_set_pos(
    _this: *mut NullSpatialObject,
    _x: f32,
    _y: f32,
    _z: f32,
) -> HRESULT {
    S_OK
}

extern "system" fn nso_set_vol(_this: *mut NullSpatialObject, _vol: f32) -> HRESULT {
    S_OK
}

// ============================================================================
// CoCreateInstance entry point
// ============================================================================

/// Intercepts `CoCreateInstance` for `CLSID_MMDeviceEnumerator` so WASAPI
/// audio endpoints can be logged, stall-monitored, and rescued via a
/// clock-paced null sink if the Windows default audio device stops consuming.
/// Every other CLSID forwards straight to the host's `CoCreateInstance`.
pub extern "system" fn CoCreateInstance(
    rclsid: *const [u8; 16],
    outer: *mut c_void,
    cls_ctx: u32,
    riid: *const [u8; 16],
    ppv: *mut *mut c_void,
) -> HRESULT {
    static HOST_CREATE: OnceLock<Option<usize>> = OnceLock::new();
    let Some(host_fn) = *HOST_CREATE.get_or_init(|| {
        crate::host::function("ole32.dll", "CoCreateInstance")
            .or_else(|| crate::host::function("combase.dll", "CoCreateInstance"))
    }) else {
        return E_FAIL;
    };
    type HostCoCreate = extern "system" fn(
        *const [u8; 16],
        *mut c_void,
        u32,
        *const [u8; 16],
        *mut *mut c_void,
    ) -> HRESULT;
    // SAFETY: resolved directly from `ole32.dll` / `combase.dll`.
    let host_create: HostCoCreate = unsafe { std::mem::transmute(host_fn) };

    let wants_mmdev = !rclsid.is_null()
        && !riid.is_null()
        && outer.is_null()
        && unsafe { *rclsid } == CLSID_MMDEVICE_ENUMERATOR
        && unsafe { *riid } == IID_IMMDEVICE_ENUMERATOR;

    if !wants_mmdev {
        return host_create(rclsid, outer, cls_ctx, riid, ppv);
    }
    if ppv.is_null() {
        return E_POINTER;
    }
    let mut raw: *mut c_void = std::ptr::null_mut();
    let hr = host_create(rclsid, outer, cls_ctx, riid, &mut raw);
    if hr < 0 || raw.is_null() {
        unsafe { ppv.write(std::ptr::null_mut()) };
        return hr;
    }
    let proxy = Box::new(EnumeratorProxy {
        vtable: &ENUMERATOR_VTABLE,
        host: raw.cast::<Host>(),
        refs: AtomicU32::new(1),
    });
    unsafe { ppv.write(Box::into_raw(proxy).cast()) };
    hr
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "wasapi",
        dlls: &["api-ms-win-core-com-l1-1-0.dll", "ole32.dll", "combase.dll"],
        exports: vec![hle_export!(CoCreateInstance)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_mode_parses_env_values() {
        assert_eq!(parse_fallback_mode(None), FallbackMode::OnStall);
        assert_eq!(parse_fallback_mode(Some("")), FallbackMode::OnStall);
        assert_eq!(parse_fallback_mode(Some("1")), FallbackMode::OnStall);
        assert_eq!(parse_fallback_mode(Some("0")), FallbackMode::DetectOnly);
        assert_eq!(parse_fallback_mode(Some("off")), FallbackMode::DetectOnly);
        assert_eq!(parse_fallback_mode(Some("detect")), FallbackMode::DetectOnly);
        assert_eq!(parse_fallback_mode(Some("null")), FallbackMode::ForceNull);
    }

    #[test]
    fn stall_tracker_detects_non_consuming_endpoint_and_triggers_fallback() {
        let t0 = Instant::now();
        let mut tr = StallTracker::new(FallbackMode::OnStall);
        tr.buffer_frames = 4800;
        tr.on_start(t0);
        tr.on_release_buffer(4800);

        // Normal consumption resets stall timer.
        assert_eq!(tr.on_padding(t0 + Duration::from_millis(100), 4800), StallAction::None);
        assert_eq!(tr.on_padding(t0 + Duration::from_millis(200), 2400), StallAction::None);
        assert_eq!(tr.frames_consumed, 2400);

        // Refill and stall completely.
        tr.on_release_buffer(2400);
        assert_eq!(tr.on_padding(t0 + Duration::from_millis(300), 4800), StallAction::None);
        assert_eq!(tr.on_padding(t0 + Duration::from_millis(1200), 4800), StallAction::None);
        assert!(matches!(
            tr.on_padding(t0 + Duration::from_millis(1850), 4800),
            StallAction::Warn { stalled_ms } if stalled_ms >= 1500
        ));
        assert!(matches!(
            tr.on_padding(t0 + Duration::from_millis(2900), 4800),
            StallAction::ActivateNullSink { stalled_ms } if stalled_ms >= 2500
        ));
        // Once fallback triggered, no further stall actions.
        assert_eq!(tr.on_padding(t0 + Duration::from_millis(5000), 4800), StallAction::None);
    }

    #[test]
    fn stall_tracker_detect_only_warns_without_activating_null_sink() {
        let t0 = Instant::now();
        let mut tr = StallTracker::new(FallbackMode::DetectOnly);
        tr.buffer_frames = 4800;
        tr.on_start(t0);
        tr.on_release_buffer(4800);
        assert_eq!(tr.on_padding(t0, 4800), StallAction::None);
        assert!(matches!(
            tr.on_padding(t0 + Duration::from_millis(2000), 4800),
            StallAction::Warn { .. }
        ));
        assert_eq!(tr.on_padding(t0 + Duration::from_millis(5000), 4800), StallAction::None);
    }

    #[test]
    fn null_sink_drains_and_advances_clock_at_sample_rate() {
        let t0 = Instant::now();
        let mut sink = NullSink::new(t0, 48_000, 4_800, 8, 4_800, 100);
        assert_eq!(sink.current_padding(t0), 4_800);
        // After 50 ms at 48 kHz = 2400 frames drained.
        let t1 = t0 + Duration::from_millis(50);
        assert_eq!(sink.current_padding(t1), 2_400);
        assert_eq!(sink.position(t1), 2_500);
        // Writing 1000 frames succeeds and increases padding.
        assert!(sink.get_buffer(t1, 1_000).is_some());
        sink.release_buffer(t1, 1_000);
        assert_eq!(sink.current_padding(t1), 3_400);
        // Requesting more than available space fails cleanly.
        assert!(sink.get_buffer(t1, 2_000).is_none());
    }

    #[test]
    fn spatial_activation_params_matches_windows_abi() {
        assert_eq!(std::mem::size_of::<SpatialActivationParams>(), 40);
        assert_eq!(std::mem::offset_of!(SpatialActivationParams, event_handle), 24);
    }
}
