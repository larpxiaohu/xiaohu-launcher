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
//!   to an internal clock-paced null sink so the game never freezes. A spatial
//!   stream that is asked for sound while the title's own thread stands is no
//!   stalled endpoint, and one that had worked is taken back when it plays again
//!   (`XIAOHU_AUDIO_FALLBACK` / `VICTORY_AUDIO_FALLBACK`: default `on`; `0`/`off`
//!   disables the fallback while keeping stall detection; `null` forces the null
//!   sink immediately).
//! - Counts the periods in which the title gave a working spatial stream no
//!   sound, and says so with the cause (always on, one line in 30 s at most).
//! - Test-only simulation switch `XIAOHU_AUDIO_STALL_TEST=1` (default OFF):
//!   simulates a dead, non-consuming WASAPI endpoint for bench reproduction.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, SetEvent, WaitForSingleObject,
};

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
        stand_in: false,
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
        stand_in: false,
        refs: AtomicU32::new(1),
    });
    unsafe { out.write(Box::into_raw(proxy).cast()) };
    hr
}

/// The title's `IMMNotificationClient` objects that are registered now.
static CALLBACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

thread_local! {
    /// The one registered last on this thread.
    static REGISTERED_HERE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// The title's device-change object registered last on this thread, if it still is.
pub(crate) fn registered_here() -> Option<usize> {
    REGISTERED_HERE.get().filter(|cb| lock(&CALLBACKS).contains(cb))
}

fn forget_callback(callbacks: &mut Vec<usize>, cb: usize) {
    if let Some(at) = callbacks.iter().position(|&c| c == cb) {
        callbacks.swap_remove(at);
    }
}

/// Tells the title's object `cb` that the default playback device changed, as
/// Windows does (`IMMNotificationClient::OnDefaultDeviceChanged`, slot 6). The
/// title's only sets a flag its mixer thread reads (title+0x43AD560) and ignores
/// one that comes while it opens its sound already. `false` if `cb` is no longer
/// registered. The lock is held over the call: taking the object back waits for it.
pub(crate) fn tell_default_changed(cb: usize, device_id: &str) -> bool {
    let callbacks = lock(&CALLBACKS);
    if !callbacks.contains(&cb) {
        return false;
    }
    let id: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: a registered COM object of this interface, alive while it is in the list.
    let changed: extern "system" fn(*mut Host, u32, u32, *const u16) -> HRESULT =
        unsafe { Host::method(cb as *mut Host, 6) };
    // eRender, eConsole.
    changed(cb as *mut Host, 0, 0, id.as_ptr());
    true
}

extern "system" fn enum_register_cb(this: *mut EnumeratorProxy, cb: *mut c_void) -> HRESULT {
    let _hitch = xiaohu_gpu::hitch_audio();
    let host = unsafe { (*this).host };
    let f: extern "system" fn(*mut Host, *mut c_void) -> HRESULT = unsafe { Host::method(host, 6) };
    let hr = f(host, cb);
    if hr >= 0 && !cb.is_null() {
        lock(&CALLBACKS).push(cb as usize);
        REGISTERED_HERE.set(Some(cb as usize));
    }
    hr
}

extern "system" fn enum_unregister_cb(this: *mut EnumeratorProxy, cb: *mut c_void) -> HRESULT {
    let _hitch = xiaohu_gpu::hitch_audio();
    // Before the host: from here on no call of ours reaches the object.
    forget_callback(&mut lock(&CALLBACKS), cb as usize);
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
        stand_in: false,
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
    /// Used in place of the default device ([`StandInDevice`]).
    stand_in: bool,
    refs: AtomicU32,
}

/// A device from our own list, for the title in place of a default device that
/// failed. Watched, its streams get what the title's own devices have: the stall
/// watch with the silent stand-in, and the log of lost sound.
pub(crate) struct StandInDevice {
    device: *mut c_void,
    watched: bool,
}

impl StandInDevice {
    /// # Safety
    /// `device` is a live `IMMDevice*` that outlives the returned value.
    pub(crate) unsafe fn new(device: *mut c_void, name: Option<&str>, watched: bool) -> Self {
        if !watched {
            return Self { device, watched };
        }
        let host = device.cast::<Host>();
        // SAFETY: slot 1 is `IUnknown::AddRef`; `dev_release` gives it back.
        let add_ref: extern "system" fn(*mut Host) -> u32 = unsafe { Host::method(host, 1) };
        add_ref(host);
        let proxy = Box::new(DeviceProxy {
            vtable: &DEVICE_VTABLE,
            host,
            name: name.unwrap_or("unknown").to_owned(),
            stand_in: true,
            refs: AtomicU32::new(1),
        });
        Self {
            device: Box::into_raw(proxy).cast(),
            watched,
        }
    }

    /// The `IMMDevice*` for the title, which takes a reference if it keeps it.
    pub(crate) fn as_raw(&self) -> *mut c_void {
        self.device
    }
}

impl Drop for StandInDevice {
    fn drop(&mut self) {
        if self.watched {
            dev_release(self.device.cast());
        }
    }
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
    // The test is about the default device; what takes its place shall play.
    if id == IID_ISPATIAL_AUDIO_CLIENT
        && stall_test_mode() == StallTestMode::FailActivate
        && !unsafe { (*this).stand_in }
    {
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

/// Which stream the title's running update pass was begun on. The sink can
/// change between the title's begin and its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpatialPass {
    None,
    Host,
    Null,
}

/// Whether what the title asks for within a pass, and its end, goes to the
/// host's stream: where the pass was begun. The host refuses objects outside a
/// pass of its own, and the sink can change under the title at any moment.
fn pass_reaches_host(pass: SpatialPass, null_active: bool) -> bool {
    match pass {
        SpatialPass::Host => true,
        SpatialPass::Null => false,
        SpatialPass::None => !null_active,
    }
}

/// Passes the host's stream must have served to count as one that worked: a
/// second of sound. An endpoint that never plays does not get there.
const WORKED_PASSES: u64 = 100;
/// The first wait before a stream that had worked is tried again, and the
/// longest (each try that fails doubles it).
const TAKE_BACK_FIRST: Duration = Duration::from_secs(2);
const TAKE_BACK_MAX: Duration = Duration::from_secs(60);
/// A try stops our pacing; the endpoint is back when it paced the title itself
/// for at least [`TAKE_BACK_PASSES`] of this many periods. The first can still
/// come from our last signal.
const TAKE_BACK_PERIODS: u32 = 10;
const TAKE_BACK_PASSES: u64 = 4;
/// How long a try goes on without that. A stream Windows gave up (the PC slept,
/// the device was unplugged) never plays again, only a new one does, and the
/// title opens one by itself about 240 ms after the last signal: our pacing
/// must stay away for longer than that.
const TAKE_BACK_PAUSE: Duration = Duration::from_millis(500);

/// One try, with our pacing stopped: whether the endpoint paces the title.
/// Never true once the stream is stopped or released (`stop`).
fn endpoint_paces_title(updates: &AtomicU64, stop: &AtomicBool, period: Duration) -> bool {
    let began = Instant::now();
    loop {
        let before = updates.load(Ordering::Acquire);
        std::thread::sleep(period * TAKE_BACK_PERIODS);
        if stop.load(Ordering::Acquire) {
            return false;
        }
        if updates.load(Ordering::Acquire).saturating_sub(before) >= TAKE_BACK_PASSES {
            return true;
        }
        if began.elapsed() >= TAKE_BACK_PAUSE {
            return false;
        }
    }
}

/// `XIAOHU_AUDIO_NULL_PACE` (default on).
fn null_pace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_AUDIO_NULL_PACE", "VICTORY_AUDIO_NULL_PACE")
            .unwrap_or(true)
    })
}

/// When the silent stand-in asks the title for its next period. A plain sleep of
/// one period always ends late, and whole milliseconds are not every endpoint's
/// period (512 frames at 48 kHz are 10.67 ms); here what one sleep took too long
/// the next one is shorter.
struct Pacer {
    period: Duration,
    next: Instant,
}

impl Pacer {
    /// `period` within what an endpoint has (some wireless ones 40 ms, quick ones
    /// under 5): the title gives a whole period per signal, so another pace would
    /// be another speed. Never zero, so never a busy loop.
    fn new(now: Instant, period: Duration) -> Self {
        let period = period.clamp(Duration::from_millis(2), Duration::from_millis(100));
        Self { period, next: now }
    }

    /// How long to sleep after the signal given `now`.
    fn wait(&mut self, now: Instant) -> Duration {
        self.next += self.period;
        if now.saturating_duration_since(self.next) > self.period * 2 {
            // The PC slept, or the endpoint had the title meanwhile: that time
            // is not made up for.
            self.next = now + self.period;
        }
        self.next.saturating_duration_since(now)
    }
}

/// What the watchdog of a spatial stream sees at one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpatialLook {
    Fine,
    /// The endpoint asks for sound and the title's thread does not answer.
    /// `first`: not seen before on this stream.
    TitleBehind { first: bool, stood_ms: u64 },
    Warn { stalled_ms: u64 },
    GoNull { stalled_ms: u64 },
}

/// Tells an endpoint that takes no sound from a title that gives none.
struct SpatialWatch {
    updates: u64,
    since: Instant,
    looked: Instant,
    warned: bool,
    behind_said: bool,
}

impl SpatialWatch {
    fn new(now: Instant, updates: u64) -> Self {
        Self { updates, since: now, looked: now, warned: false, behind_said: false }
    }

    /// `asked`: whether the endpoint has signalled the title's event and
    /// nobody has taken the signal.
    fn look(
        &mut self,
        now: Instant,
        updates: u64,
        mode: FallbackMode,
        asked: impl FnOnce() -> bool,
    ) -> SpatialLook {
        // Our own thread stood as long: the PC slept, or the whole process was
        // held. That time says nothing about the endpoint.
        let stood = now.saturating_duration_since(self.looked) >= Duration::from_secs(1);
        self.looked = now;
        if updates != self.updates || stood {
            self.updates = updates;
            self.since = now;
            return SpatialLook::Fine;
        }
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed < STALL_WARN_AFTER {
            return SpatialLook::Fine;
        }
        let stalled_ms = elapsed.as_millis() as u64;
        if asked() {
            self.since = now;
            let first = !std::mem::replace(&mut self.behind_said, true);
            return SpatialLook::TitleBehind { first, stood_ms: stalled_ms };
        }
        if mode == FallbackMode::OnStall && elapsed >= STALL_FALLBACK_AFTER {
            return SpatialLook::GoNull { stalled_ms };
        }
        if !std::mem::replace(&mut self.warned, true) {
            return SpatialLook::Warn { stalled_ms };
        }
        SpatialLook::Fine
    }
}

/// A handle of our own to an event of the title's. The title closes its handle
/// right after it lets go of the stream (title+0x5BB_65AC) and does not know of
/// our watchdog, which may stand between its look at `stop` and its use of the
/// event: Windows may have given the title's number to something else by then.
/// This one stays the title's event until the last of us is done with it.
struct OwnEvent(usize);

impl OwnEvent {
    fn of(title_event: usize) -> Option<Arc<Self>> {
        if title_event == 0 {
            return None;
        }
        let mut own: HANDLE = std::ptr::null_mut();
        // SAFETY: the title's live event, a handle of this process, and a local.
        let made = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                title_event as HANDLE,
                GetCurrentProcess(),
                &mut own,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        (made != 0 && !own.is_null()).then(|| Arc::new(Self(own as usize)))
    }
}

impl Drop for OwnEvent {
    fn drop(&mut self) {
        // SAFETY: made by `DuplicateHandle` in `of`, closed only here.
        unsafe { CloseHandle(self.0 as HANDLE) };
    }
}

/// What the watch of a stream may do. Without our own handle nobody can ask who
/// stands, the title or the endpoint, and the silent stand-in could not wake the
/// title at all: then Windows' stream plays, whatever was asked for.
fn mode_for_event(
    mode: FallbackMode,
    title_event: usize,
    own: &Option<Arc<OwnEvent>>,
) -> FallbackMode {
    if title_event != 0 && own.is_none() {
        FallbackMode::DetectOnly
    } else {
        mode
    }
}

/// The number of our own handle, 0 without one. Good while `event` lives.
fn own_handle(event: &Option<Arc<OwnEvent>>) -> usize {
    event.as_ref().map_or(0, |event| event.0)
}

/// Whether `event` is signalled with nobody waiting for it. The signal is put
/// back: the title's thread finds it when it comes to wait.
fn event_left_signalled(event: usize) -> bool {
    if event == 0 {
        return false;
    }
    // SAFETY: a handle of our own ([`OwnEvent`]) which the caller holds; a wait
    // without a timeout only asks.
    unsafe {
        if WaitForSingleObject(event as HANDLE, 0) != WAIT_OBJECT_0 {
            return false;
        }
        SetEvent(event as HANDLE);
    }
    true
}

/// A pass this long after the one before is a stand (sleep of the PC, a long
/// load), which the watchdog names itself: no run of lost periods.
const STAND: Duration = Duration::from_secs(10);
/// The endpoint wakes the title this unevenly at most.
const UNEVEN: Duration = Duration::from_micros(500);
/// How often the lost sound is said at most, after the first time.
const DRY_SAID_EVERY: Duration = Duration::from_secs(30);

/// Periods of the endpoint that went by without sound between two passes `gap`
/// apart. A pass may come up to a period late: two of them can lie almost two
/// periods apart with nothing lost.
fn lost_periods(gap: Duration, period: Duration) -> u32 {
    if period.is_zero() || gap >= STAND {
        return 0;
    }
    let whole = gap.saturating_sub(UNEVEN).as_nanos() / period.as_nanos();
    u32::try_from(whole).unwrap_or(u32::MAX).saturating_sub(1)
}

/// Processor time the calling thread has had, and the processor's clock, both
/// in the clock's ticks; zeros where Windows does not say.
fn thread_ticks() -> (u64, u64) {
    #[cfg(target_arch = "x86_64")]
    {
        type Query = extern "system" fn(HANDLE, *mut u64) -> i32;
        static QUERY: OnceLock<Option<usize>> = OnceLock::new();
        let Some(query) =
            *QUERY.get_or_init(|| crate::host::function("kernel32.dll", "QueryThreadCycleTime"))
        else {
            return (0, 0);
        };
        // SAFETY: `kernel32.dll!QueryThreadCycleTime` has this ABI.
        let query: Query = unsafe { std::mem::transmute(query) };
        let mut had = 0u64;
        // SAFETY: the calling thread's pseudo-handle and a local.
        if query(unsafe { windows_sys::Win32::System::Threading::GetCurrentThread() }, &mut had) == 0 {
            return (0, 0);
        }
        // SAFETY: every x86-64 processor has it.
        (had, unsafe { std::arch::x86_64::_rdtsc() })
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        (0, 0)
    }
}

/// The longest run of lost periods: the gap in us (so that the longest
/// compares highest), how much of it the title's thread ran, and whether the
/// endpoint had asked again meanwhile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DryGap {
    gap_us: u32,
    ran_us: u32,
    asked: bool,
}

impl DryGap {
    fn pack(self) -> u64 {
        let ran = (u64::from(self.ran_us) << 1) & 0xffff_ffff;
        (u64::from(self.gap_us) << 32) | ran | u64::from(self.asked)
    }

    fn unpack(v: u64) -> Self {
        Self { gap_us: (v >> 32) as u32, ran_us: (v as u32) >> 1, asked: v & 1 != 0 }
    }
}

/// Sound the endpoint did not get in time. The title's sound thread, which has
/// no time to spare, only counts; the watchdog says it. No lock between them.
#[derive(Default)]
struct DryNotes {
    holes: AtomicU32,
    lost: AtomicU32,
    longest: AtomicU64,
}

impl DryNotes {
    fn note(&self, lost: u32, gap: DryGap) {
        self.lost.fetch_add(lost, Ordering::Relaxed);
        self.longest.fetch_max(gap.pack(), Ordering::Relaxed);
        self.holes.fetch_add(1, Ordering::Release);
    }

    fn take(&self) -> Option<(u32, u32, DryGap)> {
        let holes = self.holes.swap(0, Ordering::Acquire);
        (holes > 0).then(|| {
            let lost = self.lost.swap(0, Ordering::Relaxed);
            (holes, lost, DryGap::unpack(self.longest.swap(0, Ordering::Relaxed)))
        })
    }
}

/// The title's passes on the host's stream, one after the other.
#[derive(Default)]
struct PassClock {
    last: Option<(Instant, (u64, u64))>,
}

impl PassClock {
    /// A pass begins `now`; the periods lost before it, with the gap.
    fn pass(
        &mut self,
        now: Instant,
        ticks: (u64, u64),
        period: Duration,
        asked: impl FnOnce() -> bool,
    ) -> Option<(u32, DryGap)> {
        let (before, was) = self.last.replace((now, ticks))?;
        let gap = now.saturating_duration_since(before);
        let lost = lost_periods(gap, period);
        if lost == 0 {
            return None;
        }
        let gap_us = gap.as_micros() as u32;
        let (had, clock) = (ticks.0.saturating_sub(was.0), ticks.1.saturating_sub(was.1));
        let ran_us = if clock == 0 {
            0
        } else {
            (u128::from(gap_us) * u128::from(had.min(clock)) / u128::from(clock)) as u32
        };
        Some((lost, DryGap { gap_us, ran_us, asked: asked() }))
    }
}

/// Why the title's sound thread left the endpoint without sound, as far as the
/// numbers tell.
fn dry_cause(gap: DryGap, pc_busy_percent: u32) -> &'static str {
    if gap.ran_us >= gap.gap_us / 2 {
        "the title's sound thread worked that long"
    } else if pc_busy_percent >= 90 {
        "all processors were taken"
    } else if gap.asked {
        "the title's sound thread waited for something else (its mix, a lock)"
    } else {
        "the device did not ask for sound, or the title's sound thread waited"
    }
}

/// Idle and whole time of all processors, in 100 ns.
fn processor_times() -> (u64, u64) {
    use windows_sys::Win32::Foundation::FILETIME;
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    // SAFETY: three writable locals.
    unsafe {
        windows_sys::Win32::System::Threading::GetSystemTimes(&mut idle, &mut kernel, &mut user)
    };
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    // Windows counts the idle time as kernel time too.
    (ticks(idle), ticks(kernel).saturating_add(ticks(user)))
}

fn busy_percent(before: (u64, u64), now: (u64, u64)) -> u32 {
    let (idle, whole) = (now.0.saturating_sub(before.0), now.1.saturating_sub(before.1));
    if whole == 0 { 0 } else { (whole.saturating_sub(idle) * 100 / whole) as u32 }
}

/// The watchdog's side of [`DryNotes`]: gathers, and says it at once the first
/// time and then every [`DRY_SAID_EVERY`] at most.
struct DrySayer {
    times: (u64, u64),
    /// How busy the PC was in the last two looks.
    busy: [u32; 2],
    next: Option<Instant>,
    holes: u32,
    lost: u32,
    longest: DryGap,
    longest_busy: u32,
    voices: super::audio::LateVoices,
}

impl DrySayer {
    fn new(times: (u64, u64)) -> Self {
        Self {
            times,
            busy: [0; 2],
            next: None,
            holes: 0,
            lost: 0,
            longest: DryGap::default(),
            longest_busy: 0,
            voices: super::audio::LateVoices::default(),
        }
    }

    /// Takes the notes over; whether it is time to say what was gathered.
    fn gather(
        &mut self,
        now: Instant,
        times: (u64, u64),
        notes: &DryNotes,
        voices: super::audio::LateVoices,
    ) -> bool {
        self.busy = [self.busy[1], busy_percent(self.times, times)];
        self.times = times;
        if let Some((holes, lost, longest)) = notes.take() {
            self.holes = self.holes.saturating_add(holes);
            self.lost = self.lost.saturating_add(lost);
            if longest.gap_us > self.longest.gap_us {
                self.longest = longest;
                self.longest_busy = self.busy[0].max(self.busy[1]);
            }
        }
        self.voices.add(voices);
        self.pending() && self.next.is_none_or(|next| now >= next)
    }

    fn pending(&self) -> bool {
        self.holes > 0 || self.voices.cut > 0 || self.voices.began_late > 0
    }

    fn say(&mut self, now: Instant, endpoint_name: &str, period: Duration) {
        if self.holes > 0 {
            tracing::info!(
                name = %endpoint_name,
                holes = self.holes,
                lost_ms = (period * self.lost).as_millis() as u64,
                longest_ms = self.longest.gap_us / 1000,
                ran_ms = self.longest.ran_us / 1000,
                asked_again = self.longest.asked,
                pc_busy_percent = self.longest_busy,
                cause = dry_cause(self.longest, self.longest_busy),
                "audio: the device ran dry (heard as crackle or a dropout; the longest one is described)"
            );
        }
        if self.voices.cut > 0 {
            tracing::info!(
                cut = self.voices.cut,
                longest_ms = self.voices.cut_us / 1000,
                pc_busy_percent = self.busy[0].max(self.busy[1]),
                "audio: the XMA decoder came too late and single sounds had a hole (the longest is given; XIAOHU_XMA_PRIORITY=2 puts it before other work)"
            );
        }
        if self.voices.began_late > 0 {
            tracing::info!(
                began_late = self.voices.began_late,
                longest_ms = self.voices.began_late_us / 1000,
                pc_busy_percent = self.busy[0].max(self.busy[1]),
                "audio: single sounds began late, as the XMA decoder had other work or no processor (nothing was cut, unless one goes on from another)"
            );
        }
        *self = Self { busy: self.busy, next: Some(now + DRY_SAID_EVERY), ..Self::new(self.times) };
    }
}

struct SpatialStreamState {
    endpoint_name: String,
    bytes_per_sample: u32,
    max_frames: u32,
    max_dynamic: u32,
    period_ms: u64,
    title_event: Option<Arc<OwnEvent>>,
    dummy_event: usize,
    updates: Arc<AtomicU64>,
    /// Passes the host's stream served.
    host_passes: Arc<AtomicU64>,
    pass: SpatialPass,
    /// One period of the endpoint, exactly.
    period: Duration,
    clock: PassClock,
    dry: Arc<DryNotes>,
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

#[allow(clippy::too_many_arguments)]
fn spawn_spatial_watchdog(
    endpoint_name: String,
    own_event: Option<Arc<OwnEvent>>,
    period_ms: u64,
    period: Duration,
    mode: FallbackMode,
    updates: Arc<AtomicU64>,
    dry: Arc<DryNotes>,
    host_passes: Arc<AtomicU64>,
    null_active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    let _ = std::thread::Builder::new()
        .name("xiaohu-spatial-audio-watchdog".into())
        .spawn(move || {
            // `own_event` moved in: open until this thread ends.
            let title_event = own_handle(&own_event);
            let mut watch = SpatialWatch::new(Instant::now(), updates.load(Ordering::Acquire));
            let mut sayer = DrySayer::new(processor_times());
            let pacer_period = Duration::from_millis(period_ms.clamp(5, 25));
            let mut pacer = Pacer::new(Instant::now(), period);
            let mut wait = TAKE_BACK_FIRST;
            let mut next_try = Instant::now() + wait;

            if mode == FallbackMode::ForceNull {
                null_active.store(true, Ordering::Release);
                tracing::warn!(
                    name = %endpoint_name,
                    "audio: switching WASAPI spatial stream to clock-paced null sink (forced)"
                );
            }

            while !stop.load(Ordering::Acquire) {
                if null_active.load(Ordering::Acquire) {
                    if mode == FallbackMode::OnStall
                        && title_event != 0
                        && host_passes.load(Ordering::Acquire) >= WORKED_PASSES
                        && Instant::now() >= next_try
                    {
                        // The title goes on only if the endpoint signals it now.
                        if endpoint_paces_title(&updates, &stop, pacer_period) {
                            null_active.store(false, Ordering::Release);
                            watch = SpatialWatch::new(Instant::now(), updates.load(Ordering::Acquire));
                            wait = TAKE_BACK_FIRST;
                            tracing::info!(
                                name = %endpoint_name,
                                "audio: the WASAPI endpoint plays again; the title's sound goes to it"
                            );
                            continue;
                        }
                        wait = (wait * 2).min(TAKE_BACK_MAX);
                        next_try = Instant::now() + wait;
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                    }
                    if title_event != 0 {
                        // SAFETY: our own handle to the title's event.
                        unsafe { SetEvent(title_event as HANDLE) };
                    }
                    std::thread::sleep(if null_pace() { pacer.wait(Instant::now()) } else { pacer_period });
                    continue;
                }

                std::thread::sleep(Duration::from_millis(100));
                if stop.load(Ordering::Acquire) {
                    break;
                }

                let cur = updates.load(Ordering::Acquire);
                let now = Instant::now();
                if sayer.gather(now, processor_times(), &dry, super::audio::take_late_decodes()) {
                    sayer.say(now, &endpoint_name, period);
                }
                super::dsp::say_silent_answers(now);
                super::apu::say_late_rounds(now);
                match watch.look(now, cur, mode, || event_left_signalled(title_event)) {
                    SpatialLook::Fine => {}
                    SpatialLook::TitleBehind { first, stood_ms } => {
                        if first {
                            tracing::info!(
                                name = %endpoint_name,
                                stood_ms,
                                updates = cur,
                                "audio: the WASAPI endpoint asks for sound and the title's sound thread stands; the stream is kept (said once)"
                            );
                        }
                    }
                    SpatialLook::Warn { stalled_ms } => {
                        tracing::warn!(
                            name = %endpoint_name,
                            stalled_ms,
                            updates = cur,
                            "audio: WASAPI endpoint stalled (spatial stream: 0 frames consumed / EventHandle not signaled; likely an inactive virtual or disconnected audio device — pick active speakers/headphones in Windows Sound settings)"
                        );
                    }
                    SpatialLook::GoNull { stalled_ms } => {
                        null_active.store(true, Ordering::Release);
                        next_try = now + wait;
                        tracing::warn!(
                            name = %endpoint_name,
                            stalled_ms,
                            updates = cur,
                            host_passes = host_passes.load(Ordering::Acquire),
                            "audio: switching stalled WASAPI spatial stream to clock-paced null sink (silent fallback so the game does not stall)"
                        );
                    }
                }
            }
            // What was gathered since it was last said: the stream ends here.
            let now = Instant::now();
            sayer.gather(now, processor_times(), &dry, Default::default());
            if sayer.pending() {
                sayer.say(now, &endpoint_name, period);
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

thread_local! {
    /// How the last spatial stream asked for on this thread failed.
    static STREAM_ERROR: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// The error of the spatial stream asked for last on this thread, if it failed.
/// The title keeps it to itself. Taken: the next question starts anew.
pub(crate) fn take_stream_error() -> Option<u32> {
    STREAM_ERROR.take()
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
    STREAM_ERROR.set((hr < 0).then_some(hr as u32));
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
        let own_event = OwnEvent::of(title_event);
        let mode = mode_for_event(mode, title_event, &own_event);
        let state = Arc::new(Mutex::new(SpatialStreamState {
            endpoint_name,
            bytes_per_sample,
            max_frames,
            max_dynamic,
            period_ms,
            title_event: own_event,
            dummy_event,
            updates: Arc::new(AtomicU64::new(0)),
            host_passes: Arc::new(AtomicU64::new(0)),
            pass: SpatialPass::None,
            period: Duration::from_nanos(
                u64::from(max_frames) * 1_000_000_000 / u64::from(sample_rate.max(8_000)),
            ),
            clock: PassClock::default(),
            dry: Arc::new(DryNotes::default()),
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
        if !pass_reaches_host(st.pass, st.null_active.load(Ordering::Acquire)) {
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
    // Looks its function up now, not on the first pass of the sound thread.
    let _ = thread_ticks();
    let (name, title_event, period_ms, period, mode, updates, dry, host_passes, null_active, stop) = {
        let mut st = lock(unsafe { &(*this).state });
        st.watchdog_stop.store(true, Ordering::Release);
        let stop = Arc::new(AtomicBool::new(false));
        st.watchdog_stop = Arc::clone(&stop);
        st.clock = PassClock::default();
        (
            st.endpoint_name.clone(),
            st.title_event.clone(),
            st.period_ms,
            st.period,
            st.mode,
            Arc::clone(&st.updates),
            Arc::clone(&st.dry),
            Arc::clone(&st.host_passes),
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
        spawn_spatial_watchdog(
            name, title_event, period_ms, period, mode, updates, dry, host_passes, null_active, stop,
        );
    }
    hr
}

/// `Stop` (slot 6) or `Reset` (7) of the host's stream. It was started unless
/// silence was asked for from the beginning, so it gets them behind the silent
/// stand-in too: one left running refuses the title's next `Start`. What a
/// stalled one answers does not concern the title, which had its silence.
fn halt_host_stream(host: *mut Host, slot: usize, mode: FallbackMode, null_active: bool) -> HRESULT {
    if mode == FallbackMode::ForceNull {
        return S_OK;
    }
    let _hitch = xiaohu_gpu::hitch_audio();
    let f: extern "system" fn(*mut Host) -> HRESULT = unsafe { Host::method(host, slot) };
    let hr = f(host);
    if null_active { S_OK } else { hr }
}

extern "system" fn ss_stop(this: *mut SpatialStreamProxy) -> HRESULT {
    let (mode, null_active) = {
        let st = lock(unsafe { &(*this).state });
        st.watchdog_stop.store(true, Ordering::Release);
        (st.mode, st.null_active.load(Ordering::Acquire))
    };
    halt_host_stream(unsafe { (*this).host }, 6, mode, null_active)
}

extern "system" fn ss_reset(this: *mut SpatialStreamProxy) -> HRESULT {
    let (mode, null_active) = {
        let st = lock(unsafe { &(*this).state });
        (st.mode, st.null_active.load(Ordering::Acquire))
    };
    halt_host_stream(unsafe { (*this).host }, 7, mode, null_active)
}

extern "system" fn ss_begin_updating(
    this: *mut SpatialStreamProxy,
    avail_dyn: *mut u32,
    frame_count: *mut u32,
) -> HRESULT {
    {
        let mut st = lock(unsafe { &(*this).state });
        st.updates.fetch_add(1, Ordering::Relaxed);
        if st.null_active.load(Ordering::Acquire) {
            st.pass = SpatialPass::Null;
            st.clock = PassClock::default();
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
    // Timed for the hitch line: the title holds its stream's locks over this
    // call and the one that ends the pass.
    let hr = {
        let _hitch = xiaohu_gpu::hitch_audio();
        f(host, avail_dyn, frame_count)
    };
    let mut st = lock(unsafe { &(*this).state });
    if hr >= 0 {
        st.pass = SpatialPass::Host;
        st.host_passes.fetch_add(1, Ordering::Relaxed);
        let (period, event) = (st.period, own_handle(&st.title_event));
        let lost = st.clock.pass(Instant::now(), thread_ticks(), period, || event_left_signalled(event));
        if let Some((lost, gap)) = lost {
            st.dry.note(lost, gap);
        }
    } else {
        st.pass = SpatialPass::None;
    }
    hr
}

extern "system" fn ss_end_updating(this: *mut SpatialStreamProxy) -> HRESULT {
    {
        let mut st = lock(unsafe { &(*this).state });
        let pass = std::mem::replace(&mut st.pass, SpatialPass::None);
        if !pass_reaches_host(pass, st.null_active.load(Ordering::Acquire)) {
            return S_OK;
        }
    }
    let _hitch = xiaohu_gpu::hitch_audio();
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
        if !pass_reaches_host(st.pass, st.null_active.load(Ordering::Acquire)) {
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

    /// Looks every 100 ms from `from` to `to` ms at a stream whose title makes
    /// no update; what was seen besides `Fine`, with the time.
    fn looks(
        watch: &mut SpatialWatch,
        t0: Instant,
        (from, to): (u64, u64),
        updates: u64,
        asked: bool,
    ) -> Vec<(u64, SpatialLook)> {
        (from..=to)
            .step_by(100)
            .filter_map(|ms| {
                let now = t0 + Duration::from_millis(ms);
                let look = watch.look(now, updates, FallbackMode::OnStall, || asked);
                (look != SpatialLook::Fine).then_some((ms, look))
            })
            .collect()
    }

    #[test]
    fn a_spatial_endpoint_that_asks_for_nothing_gets_the_null_sink() {
        let t0 = Instant::now();
        let mut watch = SpatialWatch::new(t0, 0);
        assert_eq!(
            looks(&mut watch, t0, (100, 2_500), 0, false),
            [
                (1_500, SpatialLook::Warn { stalled_ms: 1_500 }),
                (2_500, SpatialLook::GoNull { stalled_ms: 2_500 }),
            ]
        );
    }

    /// The title's thread stands (a long load, the end of the game) while the
    /// endpoint asks for sound: the stream is kept, however long it takes.
    /// Before, the sound was gone for the rest of the session.
    #[test]
    fn a_title_that_stands_does_not_cost_a_working_spatial_endpoint() {
        let t0 = Instant::now();
        let mut watch = SpatialWatch::new(t0, 11_651);
        let seen = looks(&mut watch, t0, (100, 20_000), 11_651, true);
        assert_eq!(seen[0], (1_500, SpatialLook::TitleBehind { first: true, stood_ms: 1_500 }));
        assert!(
            seen[1..].iter().all(|(_, look)| matches!(look, SpatialLook::TitleBehind { first: false, .. })),
            "{seen:?}"
        );
    }

    /// The hours the PC slept are not a stall of the endpoint.
    #[test]
    fn a_sleep_of_the_pc_is_not_a_stall_of_the_spatial_endpoint() {
        let t0 = Instant::now();
        let mut watch = SpatialWatch::new(t0, 500);
        assert!(looks(&mut watch, t0, (100, 1_000), 500, false).is_empty());
        let woken = 8 * 3_600_000;
        assert!(looks(&mut watch, t0, (woken, woken + 1_400), 500, false).is_empty());
        let played = t0 + Duration::from_millis(woken + 1_450);
        assert_eq!(watch.look(played, 501, FallbackMode::OnStall, || false), SpatialLook::Fine);
    }

    /// Every sleep ends 0.8 ms late, as Windows' do; the silence keeps the
    /// endpoint's time all the same.
    #[test]
    fn the_silent_stand_in_keeps_the_time_of_the_endpoint() {
        // 512, 480, 1920 and 128 frames at 48 kHz.
        for period in [
            Duration::from_nanos(10_666_667),
            Duration::from_millis(10),
            Duration::from_millis(40),
            Duration::from_nanos(2_666_667),
        ] {
            let t0 = Instant::now();
            let mut now = t0;
            let mut pacer = Pacer::new(now, period);
            for _ in 0..500 {
                now += pacer.wait(now) + Duration::from_micros(800);
            }
            let off = (now - t0).abs_diff(period * 500);
            assert!(off < Duration::from_millis(2), "{off:?} off at {period:?}");

            // Hours of sleep end in one period, not in a burst.
            now += Duration::from_secs(8 * 3_600);
            assert_eq!(pacer.wait(now), period);
        }
        assert!(Pacer::new(Instant::now(), Duration::ZERO).wait(Instant::now()) > Duration::ZERO);
    }

    #[test]
    fn the_end_of_a_spatial_pass_goes_where_it_began() {
        for null_active in [false, true] {
            assert!(pass_reaches_host(SpatialPass::Host, null_active));
            assert!(!pass_reaches_host(SpatialPass::Null, null_active));
            assert_eq!(pass_reaches_host(SpatialPass::None, null_active), !null_active);
        }
    }

    /// Passes of a title's thread that comes late by 0, 5, 9, 20 and 80 ms, at
    /// periods of 480 frames at 48 kHz, 512 at 48 kHz and 480 at 44.1 kHz.
    #[test]
    fn a_late_sound_thread_loses_the_periods_it_missed() {
        for (frames, rate) in [(480u64, 48_000u64), (512, 48_000), (480, 44_100)] {
            let period = Duration::from_nanos(frames * 1_000_000_000 / rate);
            let t0 = Instant::now();
            for (late_ms, lost) in [(0u64, 0u32), (5, 0), (9, 0), (20, 1), (80, 7)] {
                let mut clock = PassClock::default();
                assert_eq!(clock.pass(t0, (0, 0), period, || false), None, "the first pass");
                assert_eq!(clock.pass(t0 + period, (0, 0), period, || false), None);
                // Late for the third; the fourth is on time again.
                let late = Duration::from_millis(late_ms);
                let third = t0 + period * 2 + late;
                let seen = clock.pass(third, (0, 0), period, || true);
                assert_eq!(seen.map_or(0, |(lost, _)| lost), lost, "{late_ms} ms, {period:?}");
                assert_eq!(clock.pass(third + period / 2, (0, 0), period, || false), None);
            }
        }
        // Hours of sleep are no hole, and an unknown period says nothing.
        assert_eq!(lost_periods(Duration::from_secs(3_600), Duration::from_millis(10)), 0);
        assert_eq!(lost_periods(Duration::from_millis(80), Duration::ZERO), 0);
    }

    #[test]
    fn the_cause_of_a_hole_follows_the_numbers() {
        let t0 = Instant::now();
        let mut clock = PassClock::default();
        clock.pass(t0, (1_000, 50_000), Duration::from_millis(10), || false);
        // 40 ms on the clock, a quarter of it on the processor.
        let (lost, gap) = clock
            .pass(t0 + Duration::from_millis(40), (11_000, 90_000), Duration::from_millis(10), || true)
            .unwrap();
        assert_eq!((lost, gap), (2, DryGap { gap_us: 40_000, ran_us: 10_000, asked: true }));
        assert_eq!(DryGap::unpack(gap.pack()), gap);
        assert!(dry_cause(gap, 97).contains("all processors"));
        assert!(dry_cause(gap, 40).contains("waited for something else"));
        assert!(dry_cause(DryGap { asked: false, ..gap }, 40).contains("did not ask"));
        assert!(dry_cause(DryGap { ran_us: 30_000, ..gap }, 97).contains("worked that long"));
        assert_eq!(busy_percent((100, 1_000), (125, 1_100)), 75);
        assert_eq!(busy_percent((100, 1_000), (100, 1_000)), 0);
    }

    /// The first hole is said at the next look, later ones together, and the
    /// longest keeps the load of its own moment.
    #[test]
    fn holes_are_said_at_once_and_then_together() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let notes = DryNotes::default();
        let mut sayer = DrySayer::new((0, 0));
        let none = super::super::audio::LateVoices::default();
        let late = super::super::audio::LateVoices { cut: 3, cut_us: 40_000, ..none };
        assert!(!sayer.gather(at(0), (50, 100), &notes, none));
        let gap = |gap_us| DryGap { gap_us, ran_us: 0, asked: true };
        notes.note(1, gap(30_000));
        assert!(sayer.gather(at(1), (55, 200), &notes, none));
        assert_eq!((sayer.holes, sayer.lost, sayer.longest_busy), (1, 1, 95));
        sayer.say(at(1), "test", Duration::from_millis(10));
        assert!(!sayer.pending());

        notes.note(7, gap(90_000));
        notes.note(1, gap(25_000));
        assert!(!sayer.gather(at(2), (155, 300), &notes, late), "not yet");
        assert!(!sayer.gather(at(3), (155, 400), &notes, none));
        assert!(sayer.gather(at(31), (155, 500), &notes, none));
        assert_eq!((sayer.holes, sayer.lost, sayer.longest), (2, 8, gap(90_000)));
        assert_eq!(sayer.longest_busy, 95, "of the two looks at that hole");
        assert_eq!(sayer.voices, late);
    }

    #[test]
    fn asking_for_a_left_signal_leaves_it_there() {
        // SAFETY: an auto-reset event of the test's own, closed at its end.
        unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            assert!(!event.is_null());
            assert!(!event_left_signalled(0));
            assert!(!event_left_signalled(event as usize));
            SetEvent(event);
            assert!(event_left_signalled(event as usize));
            assert!(event_left_signalled(event as usize));
            assert_eq!(WaitForSingleObject(event, 0), WAIT_OBJECT_0);
            assert!(!event_left_signalled(event as usize));
            CloseHandle(event);
        }
    }

    /// A try leaves the title time to give the dead stream up by itself, and
    /// does not take back a stream the title has stopped.
    #[test]
    fn a_try_outlasts_the_wait_of_the_title_and_ends_with_the_stream() {
        let updates = AtomicU64::new(0);
        let period = Duration::from_millis(5);
        let began = Instant::now();
        assert!(!endpoint_paces_title(&updates, &AtomicBool::new(false), period));
        assert!(began.elapsed() >= Duration::from_millis(400));

        let stop = AtomicBool::new(true);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..50 {
                    updates.fetch_add(1, Ordering::Release);
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            assert!(!endpoint_paces_title(&updates, &stop, period));
        });
    }

    /// The watchdog itself, with a title thread that updates once per signal:
    /// the endpoint (here the test) stops and comes back, and so does its use.
    #[test]
    fn a_spatial_endpoint_that_plays_again_is_taken_back() {
        // SAFETY: an auto-reset event; it is not closed, so that no thread of
        // the test can signal a handle that is gone.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) } as usize;
        let updates = Arc::new(AtomicU64::new(0));
        let null_active = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let playing = Arc::new(AtomicBool::new(false));
        let title = std::thread::spawn({
            let (updates, stop) = (Arc::clone(&updates), Arc::clone(&stop));
            move || {
                while !stop.load(Ordering::Acquire) {
                    // SAFETY: the test's event.
                    if unsafe { WaitForSingleObject(event as HANDLE, 50) } == WAIT_OBJECT_0 {
                        updates.fetch_add(1, Ordering::Release);
                    }
                }
            }
        });
        let endpoint = std::thread::spawn({
            let (playing, stop) = (Arc::clone(&playing), Arc::clone(&stop));
            move || {
                while !stop.load(Ordering::Acquire) {
                    if playing.load(Ordering::Acquire) {
                        // SAFETY: the test's event.
                        unsafe { SetEvent(event as HANDLE) };
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });
        spawn_spatial_watchdog(
            "test".into(),
            OwnEvent::of(event),
            25,
            Duration::from_millis(25),
            FallbackMode::OnStall,
            Arc::clone(&updates),
            Arc::new(DryNotes::default()),
            Arc::new(AtomicU64::new(WORKED_PASSES)),
            Arc::clone(&null_active),
            Arc::clone(&stop),
        );
        let becomes = |want: bool| {
            let began = Instant::now();
            while null_active.load(Ordering::Acquire) != want {
                if began.elapsed() > Duration::from_secs(30) {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            true
        };
        let went_null = becomes(true);
        playing.store(true, Ordering::Release);
        let came_back = becomes(false);
        stop.store(true, Ordering::Release);
        title.join().unwrap();
        endpoint.join().unwrap();
        assert!(went_null && came_back, "null: {went_null}, back: {came_back}");
    }

    /// A host object of the tests: only its functions matter.
    #[repr(C)]
    struct Fake<const N: usize> {
        vtable: &'static Vtable<N>,
    }

    extern "system" fn fake_ok(_: *mut c_void) -> HRESULT {
        S_OK
    }
    extern "system" fn fake_frames(_: *mut c_void, _: *const c_void, frames: *mut u32) -> HRESULT {
        // SAFETY: the shipped code passes a local.
        unsafe { frames.write(480) };
        S_OK
    }
    extern "system" fn fake_stream(
        _: *mut c_void,
        _: *const c_void,
        _: *const c_void,
        out: *mut *mut c_void,
    ) -> HRESULT {
        static STREAM: Fake<11> = Fake {
            vtable: &Vtable([fake_ok as *const c_void; 11]),
        };
        // SAFETY: the shipped code passes a local, and nobody writes to the object.
        unsafe { out.write((&raw const STREAM).cast_mut().cast()) };
        S_OK
    }

    /// Opens a spatial stream through the shipped code, as the title does.
    fn open_stream(host: &'static Fake<11>, event: HANDLE) -> (HRESULT, *mut SpatialStreamProxy) {
        let client = Box::into_raw(Box::new(SpatialAudioClientProxy {
            vtable: &SPATIAL_CLIENT_VTABLE,
            host: (host as *const Fake<11>).cast_mut().cast(),
            name: "test".into(),
            refs: AtomicU32::new(1),
        }));
        let format = WaveFormatEx {
            format_tag: 3,
            channels: 1,
            samples_per_sec: 48_000,
            avg_bytes_per_sec: 192_000,
            block_align: 4,
            bits_per_sample: 32,
            cb_size: 0,
        };
        let mut params = SpatialActivationParams {
            object_format: &format,
            static_object_type_mask: 6,
            min_dynamic_object_count: 0,
            max_dynamic_object_count: 0,
            category: 6,
            event_handle: event,
            notify_object: std::ptr::null_mut(),
        };
        let params = PropVariant {
            vt: VT_BLOB,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            data: [
                std::mem::size_of::<SpatialActivationParams>(),
                &raw mut params as usize,
            ],
        };
        let mut stream: *mut c_void = std::ptr::null_mut();
        let hr = sac_activate_stream(
            client,
            &params,
            &IID_ISPATIAL_AUDIO_OBJECT_RENDER_STREAM,
            &mut stream,
        );
        sac_release(client);
        (hr, stream.cast())
    }

    #[test]
    fn the_error_of_a_refused_stream_is_kept_for_the_log() {
        extern "system" fn refused(
            _: *mut c_void,
            _: *const c_void,
            _: *const c_void,
            _: *mut *mut c_void,
        ) -> HRESULT {
            0x8889_000A_u32 as i32
        }
        static HOST: Fake<11> = Fake {
            vtable: &Vtable([
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_frames as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                refused as *const c_void,
            ]),
        };
        let (hr, stream) = open_stream(&HOST, std::ptr::null_mut());
        assert!(hr < 0 && stream.is_null());
        assert_eq!(take_stream_error(), Some(0x8889_000A));
        assert_eq!(take_stream_error(), None);
    }

    /// No second handle to the title's event: the stand-in could never wake the
    /// title, so it is not used, not even where it was asked for.
    #[test]
    fn without_a_handle_of_our_own_windows_stream_plays() {
        for mode in [
            FallbackMode::OnStall,
            FallbackMode::DetectOnly,
            FallbackMode::ForceNull,
        ] {
            assert_eq!(mode_for_event(mode, 0x44, &None), FallbackMode::DetectOnly);
            // A title without an event does not wait for one.
            assert_eq!(mode_for_event(mode, 0, &None), mode);
        }
        // SAFETY: an auto-reset event of the test's own, closed at its end.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        let own = OwnEvent::of(event as usize);
        assert_eq!(
            mode_for_event(FallbackMode::ForceNull, event as usize, &own),
            FallbackMode::ForceNull
        );
        // SAFETY: made above.
        unsafe { CloseHandle(event) };
    }

    /// The title closes its event while the watchdog still runs: the watchdog
    /// reaches the event it was given, not whatever has the number now.
    #[test]
    fn the_watchdog_never_uses_a_handle_the_title_closed() {
        static HOST: Fake<11> = Fake {
            vtable: &Vtable([
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_frames as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_stream as *const c_void,
            ]),
        };
        // SAFETY: an auto-reset event of the test's own.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        let test_side = OwnEvent::of(event as usize).expect("a second handle to a live event");
        let (hr, stream) = open_stream(&HOST, event);
        assert!(hr >= 0 && !stream.is_null());
        // SAFETY: the stream just made; its stand-in signals the event at once.
        unsafe {
            lock(&(*stream).state)
                .null_active
                .store(true, Ordering::Release)
        };
        // SAFETY: the title's handle, closed once.
        unsafe { CloseHandle(event) };
        assert_eq!(ss_start(stream), S_OK);
        // SAFETY: the test's own handle.
        let signalled = unsafe { WaitForSingleObject(test_side.0 as HANDLE, 10_000) };
        ss_release(stream);
        assert_eq!(signalled, WAIT_OBJECT_0);
        assert!(OwnEvent::of(0).is_none());
    }

    /// The watchdog changes the sink in the middle of the title's pass: what the
    /// title asks for until its end still goes where the pass was begun. And the
    /// host's stream is stopped and reset behind the silent stand-in too.
    #[test]
    fn a_change_of_the_sink_does_not_reach_into_a_pass() {
        static OBJECTS: AtomicU32 = AtomicU32::new(0);
        static ASKED: AtomicU32 = AtomicU32::new(0);
        static HALTS: AtomicU32 = AtomicU32::new(0);
        extern "system" fn object(_: *mut c_void, _: u32, out: *mut *mut c_void) -> HRESULT {
            OBJECTS.fetch_add(1, Ordering::Relaxed);
            // SAFETY: the caller passes a local.
            unsafe { out.write(std::ptr::null_mut()) };
            S_OK
        }
        extern "system" fn available(_: *mut c_void, out: *mut u32) -> HRESULT {
            ASKED.fetch_add(1, Ordering::Relaxed);
            // SAFETY: the caller passes a local.
            unsafe { out.write(7) };
            S_OK
        }
        extern "system" fn halt(_: *mut c_void) -> HRESULT {
            HALTS.fetch_add(1, Ordering::Relaxed);
            0x8889_0004_u32 as i32 // AUDCLNT_E_DEVICE_INVALIDATED
        }
        extern "system" fn stream(
            _: *mut c_void,
            _: *const c_void,
            _: *const c_void,
            out: *mut *mut c_void,
        ) -> HRESULT {
            static STREAM: Fake<11> = Fake {
                vtable: &Vtable([
                    fake_ok as *const c_void,
                    fake_ok as *const c_void,
                    fake_ok as *const c_void,
                    available as *const c_void,
                    fake_ok as *const c_void,
                    fake_ok as *const c_void,
                    halt as *const c_void,
                    halt as *const c_void,
                    fake_ok as *const c_void,
                    fake_ok as *const c_void,
                    object as *const c_void,
                ]),
            };
            // SAFETY: the shipped code passes a local, and nobody writes to the object.
            unsafe { out.write((&raw const STREAM).cast_mut().cast()) };
            S_OK
        }
        static HOST: Fake<11> = Fake {
            vtable: &Vtable([
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_frames as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                stream as *const c_void,
            ]),
        };
        let (hr, stream) = open_stream(&HOST, std::ptr::null_mut());
        assert!(hr >= 0 && !stream.is_null());
        // SAFETY: the stream just made, released at the end.
        let state = Arc::clone(unsafe { &(*stream).state });
        let null = |on: bool| lock(&state).null_active.store(on, Ordering::Release);
        let mut count = 0u32;
        for begun_null in [true, false] {
            null(begun_null);
            OBJECTS.store(0, Ordering::Relaxed);
            ASKED.store(0, Ordering::Relaxed);
            let none = std::ptr::null_mut();
            assert_eq!(ss_begin_updating(stream, none, none), S_OK);
            null(!begun_null);
            let mut made: *mut c_void = std::ptr::null_mut();
            assert_eq!(ss_activate_object(stream, 2, &mut made), S_OK);
            assert_eq!(ss_get_avail_dynamic(stream, &mut count), S_OK);
            let host_asked = u32::from(!begun_null);
            assert_eq!(OBJECTS.load(Ordering::Relaxed), host_asked, "begun null: {begun_null}");
            assert_eq!(ASKED.load(Ordering::Relaxed), host_asked, "begun null: {begun_null}");
            assert_eq!(made.is_null(), !begun_null);
            if !made.is_null() {
                nso_release(made.cast());
            }
            assert_eq!(ss_end_updating(stream), S_OK);
        }

        null(true);
        assert_eq!([ss_stop(stream), ss_reset(stream)], [S_OK; 2]);
        assert_eq!(HALTS.load(Ordering::Relaxed), 2);
        null(false);
        assert!(ss_stop(stream) < 0, "without the stand-in the title is told");
        // Never started, so never stopped.
        lock(&state).mode = FallbackMode::ForceNull;
        assert_eq!([ss_stop(stream), ss_reset(stream)], [S_OK; 2]);
        assert_eq!(HALTS.load(Ordering::Relaxed), 3);
        ss_release(stream);
    }

    /// A device from our own list is given to the title inside our proxies, and
    /// every reference to it is given back.
    #[test]
    fn a_stand_in_device_is_watched_like_the_default_one() {
        static REFS: AtomicU32 = AtomicU32::new(1);
        extern "system" fn add_ref(_: *mut c_void) -> u32 {
            REFS.fetch_add(1, Ordering::Relaxed) + 1
        }
        extern "system" fn release(_: *mut c_void) -> u32 {
            REFS.fetch_sub(1, Ordering::Relaxed) - 1
        }
        extern "system" fn activate(
            _: *mut c_void,
            _: *const [u8; 16],
            _: u32,
            _: *mut c_void,
            out: *mut *mut c_void,
        ) -> HRESULT {
            static CLIENT: Fake<11> = Fake {
                vtable: &Vtable([fake_ok as *const c_void; 11]),
            };
            // SAFETY: the caller passes a local, and nobody writes to the object.
            unsafe { out.write((&raw const CLIENT).cast_mut().cast()) };
            S_OK
        }
        static DEVICE: Fake<7> = Fake {
            vtable: &Vtable([
                fake_ok as *const c_void,
                add_ref as *const c_void,
                release as *const c_void,
                activate as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
                fake_ok as *const c_void,
            ]),
        };
        type Activate = extern "system" fn(
            *mut Host,
            *const [u8; 16],
            u32,
            *mut c_void,
            *mut *mut c_void,
        ) -> HRESULT;
        let host: *mut c_void = (&raw const DEVICE).cast_mut().cast();
        for watched in [true, false] {
            // SAFETY: a static object of the test's.
            let device = unsafe { StandInDevice::new(host, Some("speakers"), watched) };
            assert_eq!(device.as_raw() != host, watched);
            // As the title does: slot 3 of what it was given.
            // SAFETY: a device object with this function in slot 3.
            let open: Activate = unsafe { Host::method(device.as_raw().cast(), 3) };
            let mut client: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                open(
                    device.as_raw().cast(),
                    &IID_ISPATIAL_AUDIO_CLIENT,
                    1,
                    std::ptr::null_mut(),
                    &mut client
                ),
                S_OK
            );
            if watched {
                let client = client.cast::<SpatialAudioClientProxy>();
                // SAFETY: made by `dev_activate` above.
                unsafe {
                    assert!(std::ptr::eq((*client).vtable, &SPATIAL_CLIENT_VTABLE));
                    assert_eq!((*client).name, "speakers");
                }
                sac_release(client);
            }
            drop(device);
            assert_eq!(REFS.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn a_change_of_device_reaches_only_an_object_that_is_registered() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        extern "system" fn other(_: *mut c_void) -> HRESULT {
            E_FAIL
        }
        extern "system" fn changed(_: *mut c_void, flow: u32, role: u32, id: *const u16) -> HRESULT {
            // SAFETY: the caller passes a text of two letters that ends with 0.
            let text = unsafe { std::slice::from_raw_parts(id, 3) };
            if (flow, role) == (0, 0) && text == [u16::from(b'a'), u16::from(b'b'), 0] {
                CALLS.fetch_add(1, Ordering::Relaxed);
            }
            S_OK
        }
        static VTABLE: Vtable<8> = Vtable([
            other as *const c_void,
            other as *const c_void,
            other as *const c_void,
            other as *const c_void,
            other as *const c_void,
            other as *const c_void,
            changed as *const c_void,
            other as *const c_void,
        ]);
        #[repr(C)]
        struct Object {
            vtable: &'static Vtable<8>,
        }
        let object = Box::into_raw(Box::new(Object { vtable: &VTABLE }));
        let cb = object as usize;

        assert!(!tell_default_changed(cb, "ab"));
        lock(&CALLBACKS).push(cb);
        assert!(tell_default_changed(cb, "ab"));
        REGISTERED_HERE.set(Some(cb));
        assert_eq!(registered_here(), Some(cb));
        forget_callback(&mut lock(&CALLBACKS), cb);
        assert_eq!(registered_here(), None);
        assert!(!tell_default_changed(cb, "ab"));
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);
        // SAFETY: made by `Box::into_raw` above and no longer registered.
        drop(unsafe { Box::from_raw(object) });
    }

    #[test]
    fn spatial_activation_params_matches_windows_abi() {
        assert_eq!(std::mem::size_of::<SpatialActivationParams>(), 40);
        assert_eq!(std::mem::offset_of!(SpatialActivationParams, event_handle), 24);
    }
}
