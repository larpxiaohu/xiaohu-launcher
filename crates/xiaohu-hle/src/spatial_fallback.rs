//! Diagnostic and fallback detour for the title's spatial audio endpoint
//! initializer (`xiaohu_game::hooks::SpatialAudioInit`, `0x1E7_F580` on 1.0.2.1).
//!
//! On setups where the default playback device is a virtual audio router (such
//! as SteelSeries GG Sonar) or rejects `ISpatialAudioClient`, the title's
//! initializer returns 0, leaving `manager+0x52C == 0` and running completely
//! silent.
//!
//! A successful default initialization clears any previous warning streak and
//! logs the success without probing the endpoint.
//!
//! A default device that has worked in this session and fails once is not left
//! at once: the title's device thread (title+0x1DA8740) tears down, waits 100 ms
//! and calls the initializer again for as long as it returns 0. For the first
//! 2 s the failure is handed back to that loop. After a fallback the default
//! device is looked at again after 5, 15 and 60 s, and once it answers the title
//! is told what Windows tells it at a change of device, so it opens its sound
//! anew (`XIAOHU_AUDIO_RETRY`, on; `0` leaves the device at its first failure and
//! does not look again). While another program holds the default device for itself
//! alone, every read-only question says it is ready: a look then tries to open it
//! beside that program, and goes on every 15 s until it is free
//! (`XIAOHU_AUDIO_HELD`, on).
//!
//! The title sets its headphones flag when ANY active output is a headset or
//! headphones, and then gives a default device of six channels two. Such a
//! speaker set gets the flag cleared (`XIAOHU_AUDIO_51`, on).
//!
//! Failure path (`ret == 0`, not left to the title):
//! 1. Probes the failed `IMMDevice` and reports changes or periodic counts,
//!    naming the failing read-only COM step and `HRESULT` when
//!    `Activate(ISpatialAudioClient)`, `GetSupportedAudioObjectFormatEnumerator`,
//!    `GetCount`, `GetFormat(0)`, or `IsAudioObjectFormatSupported` fails, or
//!    gives the error of the stream itself (`ActivateSpatialAudioStream`) when all
//!    read-only probes succeed (`hresult = unavailable` where no stream was asked
//!    for).
//! 2. If the device passed `Activate(ISpatialAudioClient)` and reported
//!    `GetCount() > 0`, retries once on the same device with `*force_stereo = 1`
//!    (restoring the previous byte on failure).
//! 3. Otherwise enumerates active render endpoints, ranks working spatial
//!    physical endpoints (headphones/headsets, speakers, other physical outputs,
//!    then unknown, then virtual ones) and retries the
//!    title's initializer on each viable candidate until one succeeds. The title
//!    gets it inside our own device object, so that its streams are watched as
//!    those of the default device are (`XIAOHU_AUDIO_STAND_IN_WATCH`, on).

use std::cmp::Reverse;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Signature of the title's spatial audio initializer (`0x1E7_F580` on 1.0.2.1).
///
/// Register layout verified from disassembly:
/// - `rcx`: `this`
/// - `rdx`: `IMMDevice*`
/// - `r8d`: `headphones` flag (`0` or `1`)
/// - `r9d`: `device_changed` flag (`0` or `1`)
/// - `[rsp+0x28]`: `config` pointer
/// - `eax`: `1` on success, `0` on failure
pub type SpatialInitFn =
    unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, *const c_void) -> u32;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static FORCE_STEREO_ADDR: AtomicUsize = AtomicUsize::new(0);

/// Installs the detour for [`xiaohu_game::hooks::SpatialAudioInit`] before any
/// title thread runs.
///
/// # Safety
/// `base` is the mapped title image matching `spec`, and no title thread is
/// running yet.
pub unsafe fn install(
    base: usize,
    spec: &xiaohu_game::hooks::SpatialAudioInit,
) -> Result<(), xiaohu_loader::DetourError> {
    FORCE_STEREO_ADDR.store(base + spec.force_stereo_rva, Ordering::Release);
    // SAFETY: caller guarantees `base` matches `spec` and no title code runs yet.
    unsafe {
        xiaohu_loader::detour(
            base + spec.init.rva,
            spec.init.entry,
            spec.init.rip_relative,
            hook_spatial_init as *const () as usize,
            &ORIGINAL,
        )
    }
}

/// How long a default device that has worked is left to the title's own loop.
const TITLE_TRIES: Duration = Duration::from_secs(2);
/// When the default device is looked at again after a fallback.
const LOOKS: [Duration; 3] = [Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(60)];
/// How often a default device another program holds is looked at.
const HELD_LOOK: Duration = Duration::from_secs(15);
/// `AUDCLNT_E_DEVICE_IN_USE`: another program holds the device for itself alone.
const DEVICE_IN_USE: u32 = 0x8889_000A;
/// How long an initialization counts as the answer to our own request.
const ASK_HOLDS: Duration = Duration::from_secs(5);

/// `XIAOHU_AUDIO_RETRY` (default on).
fn audio_retry() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::asked_either("XIAOHU_AUDIO_RETRY", "VICTORY_AUDIO_RETRY").unwrap_or(true))
}

/// `XIAOHU_AUDIO_51` (default on).
fn audio_51() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::asked_either("XIAOHU_AUDIO_51", "VICTORY_AUDIO_51").unwrap_or(true))
}

/// `XIAOHU_AUDIO_HELD` (default on).
fn audio_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_AUDIO_HELD", "VICTORY_AUDIO_HELD").unwrap_or(true)
    })
}

/// `XIAOHU_AUDIO_STAND_IN_WATCH` (default on).
fn stand_in_watch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either(
            "XIAOHU_AUDIO_STAND_IN_WATCH",
            "VICTORY_AUDIO_STAND_IN_WATCH",
        )
        .unwrap_or(true)
    })
}

/// What to do about a failed initialization of the default device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnFailure {
    /// Hand the 0 back; the title tries again in 100 ms.
    TitleTries { first: bool },
    /// Look for another device now.
    Recover,
}

/// What a look at the default device came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    /// Another program holds it: look again after [`HELD_LOOK`].
    Held,
    /// Not worth an interruption now.
    Leave,
    /// Have the title open its sound anew.
    Ask,
}

/// How the default playback device has done in this session.
struct DefaultDevice {
    /// It has been set up once.
    worked: bool,
    failing_since: Option<Instant>,
    /// Failures handed back to the title since `failing_since`.
    tries: u32,
    /// When we last asked the title to open its sound anew.
    asked: Option<Instant>,
    /// Looks used up; only a working default device or a change that was not
    /// ours gives them back, so a device that only seems ready cannot cut the
    /// sound for ever.
    looks: usize,
    /// Counts the outcomes, so a watcher of an older one ends.
    outcome: u64,
}

impl DefaultDevice {
    const fn new() -> Self {
        Self { worked: false, failing_since: None, tries: 0, asked: None, looks: 0, outcome: 0 }
    }

    fn failed(&mut self, now: Instant) -> OnFailure {
        self.outcome += 1;
        if self.asked.take().is_some_and(|at| now.saturating_duration_since(at) < ASK_HOLDS) {
            // Another device played until we asked: back to it at once.
            return OnFailure::Recover;
        }
        self.looks = 0;
        if !self.worked {
            return OnFailure::Recover;
        }
        let since = *self.failing_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= TITLE_TRIES {
            return OnFailure::Recover;
        }
        self.tries += 1;
        OnFailure::TitleTries { first: self.tries == 1 }
    }

    /// The default device plays. Returns how many failures the title got over.
    fn works(&mut self) -> u32 {
        let tries = self.tries;
        *self = Self { worked: true, outcome: self.outcome + 1, ..Self::new() };
        tries
    }

    /// Another device plays in its place. Returns the outcome to watch.
    fn fell_back(&mut self) -> u64 {
        self.failing_since = None;
        self.tries = 0;
        self.outcome += 1;
        self.outcome
    }

    /// When to look next, counted from the fallback `outcome`.
    fn next_look(&self, outcome: u64) -> Option<Duration> {
        if self.outcome != outcome {
            return None;
        }
        LOOKS.get(self.looks).copied()
    }

    /// One look. A device that is `held` cannot be opened however ready it seems,
    /// so nothing is interrupted, and the look is not used up: it costs no sound.
    fn look(&mut self, ready: bool, held: bool, was_ready: bool) -> Look {
        if held {
            return Look::Held;
        }
        self.looks += 1;
        if self.worth_asking(ready, was_ready) {
            Look::Ask
        } else {
            Look::Leave
        }
    }

    /// Whether a default device that is `ready` is worth an interruption. One that
    /// never worked and was as ready when it failed would only fail again.
    fn worth_asking(&self, ready: bool, was_ready: bool) -> bool {
        ready && (self.worked || !was_ready)
    }
}

/// The headphones flag for the default device: cleared for six channels that are
/// no headphones. The title gives 2 channels with the flag and 6 without; for any
/// other count the flag stays (7 and more are the same either way, 3 to 5 would
/// get a layout of twelve).
fn default_headphones_flag(flag: u32, form_factor: Option<u32>, channels: Option<u16>) -> u32 {
    match (form_factor, channels) {
        (Some(3 | 5) | None, _) => flag,
        (Some(_), Some(6)) => flag & !0xFF,
        _ => flag,
    }
}

/// Summary of an active render endpoint used by the pure candidate selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateInfo {
    /// Enumeration index in the `IMMDeviceCollection`.
    pub index: usize,
    /// Endpoint ID (`IMMDevice::GetId`), if readable.
    pub id: Option<String>,
    /// Friendly name (`PKEY_Device_FriendlyName`), if readable.
    pub friendly_name: Option<String>,
    /// `EndpointFormFactor` (`PKEY_AudioEndpoint_FormFactor`), if readable.
    pub form_factor: Option<u32>,
    /// Bus the device sits on (`PKEY_Device_EnumeratorName`), if readable.
    pub bus: Option<String>,
    /// Whether `Activate(ISpatialAudioClient)` and format enumeration succeeded.
    pub spatial_ok: bool,
    /// Number of formats returned by `IAudioFormatEnumerator::GetCount`.
    pub format_count: u32,
}

/// Priority tier for Windows `EndpointFormFactor` values.
///
/// Lower values are preferred:
/// - `0`: `Headphones` (3), `Headset` (5)
/// - `1`: `Speakers` (1)
/// - `2`: Other known physical outputs (`LineLevel` 2, `Handset` 6,
///   `UnknownDigitalPassthrough` 7, `SPDIF` 8, `DigitalAudioDisplayDevice` 9)
/// - `3`: `RemoteNetworkDevice` (0), `UnknownFormFactor` (10) or unreadable
pub fn form_factor_rank(form_factor: Option<u32>) -> u8 {
    match form_factor {
        Some(3 | 5) => 0,
        Some(1) => 1,
        Some(2 | 6 | 7 | 8 | 9) => 2,
        _ => 3,
    }
}

/// Whether an endpoint is made by a program (VR software, audio routers, virtual
/// cables): Windows lists those under the bus `ROOT`, while they may call
/// themselves headphones. The name decides only where the bus cannot be read.
pub fn is_virtual_endpoint(bus: Option<&str>, name: Option<&str>) -> bool {
    match bus {
        Some(bus) => bus.eq_ignore_ascii_case("ROOT"),
        None => name.is_some_and(|n| n.to_ascii_lowercase().contains("virtual")),
    }
}

/// Maps `EndpointFormFactor` to the title's `headphones` argument (`r8d`),
/// preserving `original_headphones` when the form factor is unknown/unreadable.
pub fn headphones_flag_for_form_factor(form_factor: Option<u32>, original_headphones: u32) -> u32 {
    match form_factor {
        Some(3 | 5) => 1,
        Some(1 | 2 | 7 | 8 | 9) => 0,
        _ => original_headphones,
    }
}

/// Filters and orders active render endpoint candidates for spatial fallback.
///
/// Skips:
/// - the already-failed default endpoint ID (if known)
/// - any endpoint that failed `ISpatialAudioClient` activation or reported 0
///   supported audio object formats
///
/// Orders viable endpoints by:
/// 1. Virtual endpoints last ([`is_virtual_endpoint`]), then form factor tier
///    (`Headphones`/`Headset` -> `Speakers` -> other outputs -> unknown)
/// 2. Higher supported spatial format count first
/// 3. Original enumeration index as a deterministic tie-breaker
pub fn rank_fallback_candidates(
    candidates: &[CandidateInfo],
    failed_id: Option<&str>,
) -> Vec<usize> {
    let mut viable: Vec<&CandidateInfo> = candidates
        .iter()
        .filter(|c| c.spatial_ok && c.format_count > 0)
        .filter(|c| match (failed_id, c.id.as_deref()) {
            (Some(bad), Some(id)) => !id.eq_ignore_ascii_case(bad),
            _ => true,
        })
        .collect();
    viable.sort_by_key(|c| {
        (
            is_virtual_endpoint(c.bus.as_deref(), c.friendly_name.as_deref()),
            form_factor_rank(c.form_factor),
            Reverse(c.format_count),
            c.index,
        )
    });
    viable.into_iter().map(|c| c.index).collect()
}

/// Temporarily sets `*force_stereo_ptr = 1` when it is currently `0`, runs
/// `call`, and restores the previous byte if `call` fails (`ret & 0xFF == 0`).
///
/// Returns `0` without calling `call` if `force_stereo_ptr` is null or already
/// non-zero.
///
/// # Safety
/// If non-null, `force_stereo_ptr` must point to a valid, writable `u8`.
pub unsafe fn retry_with_force_stereo<F>(force_stereo_ptr: *mut u8, call: F) -> u32
where
    F: FnOnce() -> u32,
{
    if force_stereo_ptr.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `force_stereo_ptr` is valid and writable.
    let prev = unsafe { force_stereo_ptr.read_volatile() };
    if prev != 0 {
        return 0;
    }
    // SAFETY: as above.
    unsafe { force_stereo_ptr.write_volatile(1) };
    let ret = call();
    if ret & 0xFF == 0 {
        // SAFETY: as above.
        unsafe { force_stereo_ptr.write_volatile(prev) };
    }
    ret
}

unsafe extern "system" fn hook_spatial_init(
    this: *mut c_void,
    device: *mut c_void,
    headphones: u32,
    device_changed: u32,
    config: *const c_void,
) -> u32 {
    let orig_addr = ORIGINAL.load(Ordering::Acquire);
    if orig_addr == 0 {
        return 0;
    }
    // SAFETY: `ORIGINAL` holds the trampoline created by `xiaohu_loader::detour`
    // for `SpatialInitFn`.
    let orig: SpatialInitFn = unsafe { std::mem::transmute(orig_addr) };

    let _hitch = xiaohu_gpu::hitch_audio();
    #[cfg(windows)]
    // SAFETY: `device` is the title's live `IMMDevice*`, or null.
    let flag = unsafe { win_probe::flag_for_default(device, headphones) };
    #[cfg(windows)]
    // An older one is no answer to this call.
    let _ = crate::modules::wasapi::take_stream_error();
    #[cfg(not(windows))]
    let flag = headphones;
    // Fast path (99% of users): run the title's initializer untouched.
    // SAFETY: forwarding the title's arguments to the original function.
    let mut ret = unsafe { orig(this, device, flag, device_changed, config) };
    if ret & 0xFF == 0 && flag != headphones {
        // SAFETY: as above; the original frees what a failed try had made.
        ret = unsafe { orig(this, device, headphones, device_changed, config) };
    }
    #[cfg(windows)]
    let ret = win_probe::DEFAULT_WARNINGS.finish_init(ret);
    if ret & 0xFF != 0 {
        #[cfg(windows)]
        win_probe::default_works();
        // Said each time (the start, and each change of playback device): a
        // report of missing sounds otherwise cannot tell this path from the
        // fallback below (#3794).
        let force_stereo_ptr = FORCE_STEREO_ADDR.load(Ordering::Acquire) as *const u8;
        // SAFETY: the title's own flag byte in its mapped image, or null.
        let force_stereo = (!force_stereo_ptr.is_null()).then(|| unsafe { force_stereo_ptr.read_volatile() });
        // Both are bytes to the title; the rest of the registers is left over.
        tracing::info!(
            headphones = flag & 0xFF,
            device_changed = device_changed & 0xFF,
            force_stereo = ?force_stereo,
            "audio: the title set up its spatial output on the default endpoint (no fallback)"
        );
        return ret;
    }

    #[cfg(windows)]
    if win_probe::title_tries_again() {
        return 0;
    }

    // Failure path: guard against any panic unwinding across the FFI boundary.
    #[cfg(windows)]
    {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: inside the title's audio init call with valid arguments.
            unsafe { recover_spatial_init(orig, this, device, headphones, device_changed, config) }
        })) {
            Ok(recovered) => {
                win_probe::after_recovery(&recovered);
                win_probe::DEFAULT_WARNINGS.finish_init(recovered.ret)
            }
            Err(_) => {
                tracing::warn!("audio: panic during spatial audio fallback recovery");
                0
            }
        }
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// Outcome of the read-only `ISpatialAudioClient` diagnostic probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpatialStep {
    ActivateFailed(u32),
    EnumeratorFailed(u32),
    GetCountFailed(u32),
    EmptyFormats,
    GetFormatFailed(u32),
    FormatUnsupported(u32),
    PostFormatStage { format_count: u32 },
}

impl SpatialStep {
    /// Returns `(failing_step, optional_hresult, spatial_format_count)`.
    /// `None` for `optional_hresult` means all read-only COM probes succeeded and
    /// failure occurred in a later unprobed stage (e.g. `ActivateSpatialAudioStream`).
    fn summary(&self) -> (&'static str, Option<u32>, u32) {
        match *self {
            Self::ActivateFailed(hr) => ("Activate(ISpatialAudioClient)", Some(hr), 0),
            Self::EnumeratorFailed(hr) => ("GetSupportedAudioObjectFormatEnumerator", Some(hr), 0),
            Self::GetCountFailed(hr) => ("IAudioFormatEnumerator::GetCount", Some(hr), 0),
            Self::EmptyFormats => ("IAudioFormatEnumerator::GetCount(0)", None, 0),
            Self::GetFormatFailed(hr) => ("IAudioFormatEnumerator::GetFormat(0)", Some(hr), 0),
            Self::FormatUnsupported(hr) => ("ISpatialAudioClient::IsAudioObjectFormatSupported", Some(hr), 0),
            Self::PostFormatStage { format_count } => (
                "ActivateSpatialAudioStream or post-format setup (exact step/HRESULT unavailable)",
                None,
                format_count,
            ),
        }
    }

    /// [`Self::summary`] with the error of the stream the title asked for, which
    /// says more than that every question before it was answered well.
    fn summary_with(&self, stream_error: Option<u32>) -> (&'static str, Option<u32>, u32) {
        match (*self, stream_error) {
            (Self::PostFormatStage { format_count }, Some(hr)) => (
                "ISpatialAudioClient::ActivateSpatialAudioStream",
                Some(hr),
                format_count,
            ),
            _ => self.summary(),
        }
    }

    fn ready(&self) -> bool {
        matches!(self, Self::PostFormatStage { format_count } if *format_count > 0)
    }

    fn format_count(&self) -> u32 {
        match *self {
            Self::PostFormatStage { format_count } => format_count,
            _ => 0,
        }
    }
}

#[cfg(windows)]
mod win_probe {
    use std::ffi::c_void;
    use std::mem::ManuallyDrop;
    use std::sync::{Mutex, MutexGuard, OnceLock};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::Media::Audio::{
        AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioClient, IMMDevice, IMMDeviceEnumerator, ISpatialAudioClient,
        MMDeviceEnumerator, eConsole, eRender,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, STGM_READ,
    };
    use windows::Win32::System::Variant::{VT_LPWSTR, VT_UI4};
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::core::{GUID, Interface};

    use super::{
        CandidateInfo, DEVICE_IN_USE, DefaultDevice, FORCE_STEREO_ADDR, HELD_LOOK, Look, OnFailure,
        SpatialInitFn, SpatialStep, audio_51, audio_held, audio_retry, default_headphones_flag,
        headphones_flag_for_form_factor, rank_fallback_candidates, retry_with_force_stereo,
        stand_in_watch,
    };

    /// `PKEY_Device_FriendlyName`.
    const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };

    /// `PKEY_Device_EnumeratorName`: `HDAUDIO`, `USB`, ..., `ROOT` for a virtual one.
    const PKEY_DEVICE_ENUMERATOR_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 24,
    };

    /// `PKEY_AudioEndpoint_FormFactor`.
    const PKEY_AUDIO_ENDPOINT_FORM_FACTOR: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e),
        pid: 0,
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct MixFormatInfo {
        channels: u16,
        sample_rate: u32,
        bits_per_sample: u16,
        format_tag: u16,
    }

    #[derive(Clone, PartialEq, Eq)]
    struct DeviceProbe {
        id: Option<String>,
        friendly_name: Option<String>,
        form_factor: Option<u32>,
        bus: Option<String>,
        mix_format: Option<MixFormatInfo>,
        spatial: SpatialStep,
        /// The error of the stream the title asked this device for.
        stream_error: Option<u32>,
        /// Another program holds it for itself alone.
        held: bool,
    }

    struct LastWarning {
        probe: DeviceProbe,
        emitted_at: Instant,
        pending: u32,
    }

    #[derive(Default)]
    pub(super) struct FailureWarnings(OnceLock<Mutex<Option<LastWarning>>>);

    pub(super) static DEFAULT_WARNINGS: FailureWarnings = FailureWarnings(OnceLock::new());

    impl FailureWarnings {
        fn count(&self, probe: &DeviceProbe, now: Instant) -> Option<u32> {
            let state = self.0.get_or_init(Mutex::default);
            let mut state = state.lock().unwrap_or_else(|err| err.into_inner());
            if let Some(last) = state.as_mut()
                && last.probe == *probe
            {
                last.pending = last.pending.saturating_add(1);
                if now.saturating_duration_since(last.emitted_at) < Duration::from_secs(30) {
                    return None;
                }
                last.emitted_at = now;
                return Some(std::mem::take(&mut last.pending));
            }
            *state = Some(LastWarning {
                probe: probe.clone(),
                emitted_at: now,
                pending: 0,
            });
            Some(1)
        }

        pub(super) fn finish_init(&self, result: u32) -> u32 {
            if result & 0xFF != 0
                && let Some(state) = self.0.get()
            {
                state.lock().unwrap_or_else(|err| err.into_inner()).take();
            }
            result
        }
    }

    static DEFAULT: Mutex<DefaultDevice> = Mutex::new(DefaultDevice::new());

    fn default_device() -> MutexGuard<'static, DefaultDevice> {
        DEFAULT.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// The default device was set up.
    pub(super) fn default_works() {
        let tries = default_device().works();
        if tries > 0 {
            tracing::info!(tries, "audio: the default playback device answers again after the title's own tries");
        }
    }

    /// The default device failed: whether the title shall try it again itself.
    pub(super) fn title_tries_again() -> bool {
        if !audio_retry() {
            return false;
        }
        let what = default_device().failed(Instant::now());
        if what == (OnFailure::TitleTries { first: true }) {
            tracing::info!(
                "audio: the default playback device failed; the title tries it again for 2 s (XIAOHU_AUDIO_RETRY)"
            );
        }
        what != OnFailure::Recover
    }

    /// The headphones flag to use for the default device ([`default_headphones_flag`]).
    ///
    /// # Safety
    /// `device` is a live `IMMDevice*` or null.
    pub(super) unsafe fn flag_for_default(device: *mut c_void, flag: u32) -> u32 {
        if flag & 0xFF == 0 || device.is_null() || !audio_51() {
            return flag;
        }
        // SAFETY: the caller's reference stays the caller's: never released here.
        let device: ManuallyDrop<IMMDevice> = ManuallyDrop::new(unsafe { IMMDevice::from_raw(device) });
        // SAFETY: a valid interface, as above.
        let (form_factor, mix) = unsafe { (read_props(&device).form_factor, read_mix_format(&device)) };
        let channels = mix.map(|m| m.channels);
        let new = default_headphones_flag(flag, form_factor, channels);
        if new != flag {
            tracing::info!(
                ?channels,
                ?form_factor,
                "audio: the default device is a 5.1 speaker set: it keeps its six channels although a headset is active too (XIAOHU_AUDIO_51)"
            );
        }
        new
    }

    /// How [`recover_spatial_init`] ended.
    #[derive(Default)]
    pub(super) struct Recovered {
        pub(super) ret: u32,
        /// Set when another device than the default one plays now.
        fallback: Option<Fallback>,
    }

    struct Fallback {
        id: Option<String>,
        /// The default device passed every probe and failed all the same, and not
        /// because another program held it.
        default_was_ready: bool,
    }

    /// Notes how the recovery ended and has the default device looked at again if
    /// another one plays in its place.
    pub(super) fn after_recovery(recovered: &Recovered) {
        if recovered.ret & 0xFF == 0 {
            return;
        }
        let Some(fallback) = &recovered.fallback else {
            default_device().works();
            return;
        };
        let outcome = default_device().fell_back();
        if !audio_retry() {
            return;
        }
        // The title registered for changes of device on this thread, just before
        // it called the initializer.
        let Some(callback) = crate::modules::wasapi::registered_here() else {
            return;
        };
        let (id, was_ready) = (fallback.id.clone(), fallback.default_was_ready);
        let spawned = std::thread::Builder::new()
            .name("xiaohu-sound-look".into())
            .spawn(move || {
                // SAFETY: paired with `CoUninitialize`, on this thread of ours.
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok() {
                    look_at_default(outcome, callback, id.as_deref(), was_ready);
                    // SAFETY: as above; every interface is dropped.
                    unsafe { CoUninitialize() };
                }
            });
        if let Err(err) = spawned {
            tracing::warn!("audio: no thread to look at the default playback device again: {err}");
        }
    }

    /// Looks at the default device at the times of `LOOKS` and has the title open
    /// its sound anew when it is ready. Ends with the next outcome. Needs COM.
    fn look_at_default(outcome: u64, callback: usize, used: Option<&str>, mut was_ready: bool) {
        let start = Instant::now();
        // Set once the device was found held: the times of `LOOKS` are over then.
        let mut later: Option<Duration> = None;
        loop {
            // Its own statement: the lock must not stay over the wait.
            let next = default_device().next_look(outcome);
            let Some(at) = next.map(|at| later.unwrap_or(at)) else {
                return;
            };
            let left = at.saturating_sub(start.elapsed());
            if !left.is_zero() {
                // In steps, so a watcher whose outcome is over does not stay.
                std::thread::sleep(left.min(Duration::from_secs(1)));
                continue;
            }
            // SAFETY: COM is set up on this thread.
            let probe = unsafe {
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .and_then(|e| e.GetDefaultAudioEndpoint(eRender, eConsole))
                    .ok()
                    .map(|device| {
                        let probe = probe_device(&device);
                        let held = audio_held()
                            && probe.spatial.ready()
                            && probe.id.as_deref() != used
                            && held_by_another(&device);
                        (probe, held)
                    })
            };
            let (probe, held) = probe.map_or((None, false), |(probe, held)| (Some(probe), held));
            if let Some(probe) = &probe
                && probe.id.is_some()
                && probe.id.as_deref() == used
            {
                // The device in use is the default one now.
                return;
            }
            let ready = probe.as_ref().is_some_and(|p| p.spatial.ready());
            let look = {
                let mut state = default_device();
                if state.outcome != outcome {
                    return;
                }
                let look = state.look(ready, held, was_ready);
                if look == Look::Ask {
                    state.asked = Some(Instant::now());
                }
                look
            };
            if look == Look::Held && later.is_none() {
                say_held(probe.as_ref().and_then(|p| p.friendly_name.as_deref()));
            }
            if look == Look::Held || later.is_some() {
                later = Some(start.elapsed() + HELD_LOOK);
            }
            if look == Look::Held {
                // It failed for that, not for a fault of its own.
                was_ready = false;
            }
            if look != Look::Ask {
                continue;
            }
            let (name, id) = probe.map(|p| (p.friendly_name, p.id)).unwrap_or_default();
            if crate::modules::wasapi::tell_default_changed(callback, id.as_deref().unwrap_or_default()) {
                tracing::info!(
                    endpoint = name.as_deref().unwrap_or("<unknown>"),
                    after_s = at.as_secs(),
                    "audio: the default playback device is ready again; the title is asked to go back to it (XIAOHU_AUDIO_RETRY)"
                );
            } else {
                // The title is at it already.
                default_device().asked = None;
            }
        }
    }

    fn warn_default_failure(probe: &DeviceProbe) {
        let Some(attempts) = DEFAULT_WARNINGS.count(probe, Instant::now()) else {
            return;
        };
        let (failing_step, hr, fmt_count) = probe.spatial.summary_with(probe.stream_error);
        let mix_desc = match probe.mix_format {
            Some(m) => format!(
                "{}ch {}Hz {}bit tag=0x{:04x}",
                m.channels, m.sample_rate, m.bits_per_sample, m.format_tag
            ),
            None => "unavailable".to_string(),
        };
        let hr_desc = match hr {
            Some(code) => format!("0x{code:08x}"),
            None => "unavailable".to_string(),
        };
        tracing::warn!(
            endpoint = probe.friendly_name.as_deref().unwrap_or("<unknown>"),
            endpoint_id = probe.id.as_deref().unwrap_or("<unknown>"),
            form_factor = ?probe.form_factor,
            mix_format = %mix_desc,
            failing_step,
            hresult = %hr_desc,
            spatial_formats = fmt_count,
            attempts_since_report = attempts,
            "audio: spatial init failed on default endpoint"
        );
        if probe.held || hr == Some(DEVICE_IN_USE) {
            say_held(probe.friendly_name.as_deref());
        }
    }

    fn say_held(endpoint: Option<&str>) {
        tracing::warn!(
            endpoint = endpoint.unwrap_or("<unknown>"),
            "audio: another program holds the default playback device for itself alone (exclusive mode); close it, or switch exclusive use off for this device in Windows, and the game's sound can go there"
        );
    }

    /// Whether another program holds the device for itself alone: only an attempt
    /// to open it tells. Nothing is played, and it is closed again at once.
    ///
    /// # Safety
    /// `device` must be a valid COM `IMMDevice` interface pointer.
    unsafe fn held_by_another(device: &IMMDevice) -> bool {
        // SAFETY: a client of our own; the format is freed after its last use.
        unsafe {
            let Ok(client) = device.Activate::<IAudioClient>(CLSCTX_ALL, None) else {
                return false;
            };
            let Ok(format) = client.GetMixFormat() else {
                return false;
            };
            if format.is_null() {
                return false;
            }
            let opened = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 0, 0, format, None);
            CoTaskMemFree(Some(format as *const c_void));
            opened.is_err_and(|err| err.code() == AUDCLNT_E_DEVICE_IN_USE)
        }
    }

    #[derive(Default)]
    struct DeviceProps {
        friendly_name: Option<String>,
        form_factor: Option<u32>,
        bus: Option<String>,
    }

    /// # Safety
    /// `store` must be a valid COM interface.
    unsafe fn read_text(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
        // SAFETY: `val` is an initialized PROPVARIANT returned by `GetValue`,
        // read by its type and cleared.
        unsafe {
            let mut val = store.GetValue(key).ok()?;
            let mut text = None;
            let inner = &val.Anonymous.Anonymous;
            if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                text = inner.Anonymous.pwszVal.to_string().ok();
            }
            let _ = PropVariantClear(&mut val);
            text
        }
    }

    /// # Safety
    /// `device` must be a valid COM `IMMDevice` interface pointer.
    unsafe fn read_props(device: &IMMDevice) -> DeviceProps {
        let mut props = DeviceProps::default();
        // SAFETY: read-only property store; PROPVARIANTs cleared after reading.
        if let Ok(store) = unsafe { device.OpenPropertyStore(STGM_READ) } {
            // SAFETY: the store just opened.
            unsafe {
                props.friendly_name = read_text(&store, &PKEY_DEVICE_FRIENDLY_NAME);
                props.bus = read_text(&store, &PKEY_DEVICE_ENUMERATOR_NAME);
            }
            if let Ok(mut val) = unsafe { store.GetValue(&PKEY_AUDIO_ENDPOINT_FORM_FACTOR) } {
                // SAFETY: `val` is an initialized PROPVARIANT returned by `GetValue`.
                unsafe {
                    let inner = &val.Anonymous.Anonymous;
                    if inner.vt == VT_UI4 {
                        props.form_factor = Some(inner.Anonymous.ulVal);
                    }
                    let _ = PropVariantClear(&mut val);
                }
            }
        }

        props
    }

    /// # Safety
    /// `device` must be a valid COM `IMMDevice` interface pointer.
    unsafe fn read_mix_format(device: &IMMDevice) -> Option<MixFormatInfo> {
        // SAFETY: `GetMixFormat` allocates with CoTaskMemAlloc; freed immediately.
        unsafe {
            device
                .Activate::<IAudioClient>(CLSCTX_ALL, None)
                .ok()
                .and_then(|client| client.GetMixFormat().ok())
                .and_then(|fmt| {
                    if fmt.is_null() {
                        return None;
                    }
                    let info = MixFormatInfo {
                        channels: (*fmt).nChannels,
                        sample_rate: (*fmt).nSamplesPerSec,
                        bits_per_sample: (*fmt).wBitsPerSample,
                        format_tag: (*fmt).wFormatTag,
                    };
                    CoTaskMemFree(Some(fmt as *const c_void));
                    Some(info)
                })
        }
    }

    /// Probes an `IMMDevice` for diagnostics and spatial capability.
    ///
    /// # Safety
    /// `device` must be a valid COM `IMMDevice` interface pointer.
    unsafe fn probe_device(device: &IMMDevice) -> DeviceProbe {
        // SAFETY: valid COM interface; `GetId` allocates with CoTaskMemAlloc.
        let id = unsafe {
            device.GetId().ok().map(|pwstr| {
                let s = pwstr.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pwstr.0 as *const c_void));
                s
            })
        };
        // SAFETY: a valid interface, by this function's contract.
        let (props, mix_format) = unsafe { (read_props(device), read_mix_format(device)) };

        // SAFETY: probing ISpatialAudioClient on the endpoint.
        let spatial = unsafe {
            match device.Activate::<ISpatialAudioClient>(CLSCTX_ALL, None) {
                Err(e) => SpatialStep::ActivateFailed(e.code().0 as u32),
                Ok(client) => match client.GetSupportedAudioObjectFormatEnumerator() {
                    Err(e) => SpatialStep::EnumeratorFailed(e.code().0 as u32),
                    Ok(enumerator) => match enumerator.GetCount() {
                        Err(e) => SpatialStep::GetCountFailed(e.code().0 as u32),
                        Ok(0) => SpatialStep::EmptyFormats,
                        Ok(format_count) => match enumerator.GetFormat(0) {
                            Err(e) => SpatialStep::GetFormatFailed(e.code().0 as u32),
                            Ok(fmt) => {
                                let support = if fmt.is_null() {
                                    Err(windows::core::Error::from(
                                        windows::Win32::Foundation::E_POINTER,
                                    ))
                                } else {
                                    // `GetFormat` returns a pointer owned by `enumerator` (do not CoTaskMemFree).
                                    client.IsAudioObjectFormatSupported(fmt)
                                };
                                match support {
                                    Err(e) => SpatialStep::FormatUnsupported(e.code().0 as u32),
                                    Ok(()) => SpatialStep::PostFormatStage { format_count },
                                }
                            }
                        },
                    },
                },
            }
        };

        DeviceProbe {
            id,
            friendly_name: props.friendly_name,
            form_factor: props.form_factor,
            bus: props.bus,
            mix_format,
            spatial,
            stream_error: None,
            held: false,
        }
    }

    /// A default device that did not come back at once.
    struct FailedDefault {
        id: Option<String>,
        /// [`Fallback::default_was_ready`].
        was_ready: bool,
    }

    /// Says why the default device failed and tries it once more in stereo, unless
    /// another program holds it: then no stream of ours can open it, and the title
    /// would be left in stereo if the other let go just then.
    ///
    /// # Safety
    /// `device` is a live `IMMDevice*`, the rest what the title gave its
    /// initializer; `force_stereo_ptr` as for [`retry_with_force_stereo`].
    unsafe fn recover_default(
        orig: SpatialInitFn,
        this: *mut c_void,
        device: *mut c_void,
        headphones: u32,
        device_changed: u32,
        config: *const c_void,
        force_stereo_ptr: *mut u8,
    ) -> Result<u32, FailedDefault> {
        // SAFETY: `device` is a live `IMMDevice*` owned by the caller;
        // `ManuallyDrop` guarantees we never call `Release` on it.
        let borrowed: ManuallyDrop<IMMDevice> =
            ManuallyDrop::new(unsafe { IMMDevice::from_raw(device) });
        // SAFETY: a valid interface, as above.
        let mut probe = unsafe { probe_device(&borrowed) };
        probe.stream_error = crate::modules::wasapi::take_stream_error();
        // The error of a spatial stream need not say so, an ordinary one's does.
        // SAFETY: a valid interface, as above.
        probe.held = audio_held()
            && probe.spatial.ready()
            && (probe.stream_error == Some(DEVICE_IN_USE) || unsafe { held_by_another(&borrowed) });
        warn_default_failure(&probe);

        if probe.spatial.ready() && !probe.held {
            // SAFETY: the title's own arguments, and its flag byte or null.
            let ret = unsafe {
                retry_with_force_stereo(force_stereo_ptr, || {
                    orig(this, device, headphones, device_changed, config)
                })
            };
            if ret & 0xFF != 0 {
                tracing::info!(
                    endpoint = probe.friendly_name.as_deref().unwrap_or("<unknown>"),
                    "audio: recovered spatial audio on default endpoint with force_stereo=1"
                );
                return Ok(ret);
            }
        }
        Err(FailedDefault {
            was_ready: probe.spatial.ready() && !probe.held,
            id: probe.id,
        })
    }

    /// Diagnoses the failed default endpoint and attempts recovery via
    /// force-stereo retry and active physical endpoint fallback.
    ///
    /// # Safety
    /// Called from `hook_spatial_init` with the title's live arguments.
    pub(super) unsafe fn recover_spatial_init(
        orig: SpatialInitFn,
        this: *mut c_void,
        device: *mut c_void,
        headphones: u32,
        device_changed: u32,
        config: *const c_void,
    ) -> Recovered {
        let force_stereo_ptr = FORCE_STEREO_ADDR.load(Ordering::Acquire) as *mut u8;
        let mut failed_id: Option<String> = None;
        let mut default_was_ready = false;

        // (a) Probe the failed device without altering the title's COM refcount.
        if !device.is_null() {
            // (b) Same-device stereo retry if ISpatialAudioClient itself works.
            // SAFETY: the title's live arguments, by this function's contract.
            let tried = unsafe {
                recover_default(
                    orig,
                    this,
                    device,
                    headphones,
                    device_changed,
                    config,
                    force_stereo_ptr,
                )
            };
            match tried {
                Ok(ret) => {
                    return Recovered {
                        ret,
                        fallback: None,
                    };
                }
                Err(failed) => {
                    default_was_ready = failed.was_ready;
                    failed_id = failed.id;
                }
            }
        } else {
            tracing::warn!("audio: spatial init failed with null IMMDevice");
        }

        // (c) Enumerate active render endpoints and try viable spatial fallbacks.
        let Ok(enumerator) = (unsafe {
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        }) else {
            tracing::warn!("audio: spatial fallback could not create IMMDeviceEnumerator");
            return Recovered::default();
        };
        let Ok(collection) =
            (unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) })
        else {
            tracing::warn!("audio: spatial fallback could not enumerate active render endpoints");
            return Recovered::default();
        };
        let count = unsafe { collection.GetCount() }.unwrap_or(0);
        if count == 0 {
            return Recovered::default();
        }

        let mut devices: Vec<Option<IMMDevice>> = Vec::with_capacity(count as usize);
        let mut candidates: Vec<CandidateInfo> = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(dev) = (unsafe { collection.Item(i) }) else {
                devices.push(None);
                continue;
            };
            let probe = unsafe { probe_device(&dev) };
            let index = devices.len();
            candidates.push(CandidateInfo {
                index,
                id: probe.id,
                friendly_name: probe.friendly_name,
                form_factor: probe.form_factor,
                bus: probe.bus,
                spatial_ok: probe.spatial.ready(),
                format_count: probe.spatial.format_count(),
            });
            devices.push(Some(dev));
        }

        let order = rank_fallback_candidates(&candidates, failed_id.as_deref());
        for idx in order {
            let Some(dev) = devices.get(idx).and_then(|d| d.as_ref()) else {
                continue;
            };
            let Some(info) = candidates.iter().find(|c| c.index == idx) else {
                continue;
            };
            let fallback_headphones =
                headphones_flag_for_form_factor(info.form_factor, headphones);
            // SAFETY: `dev` stays alive for the duration of `orig`, and so does
            // this; if the title retains it, COM AddRef owns its reference.
            let given = unsafe {
                crate::modules::wasapi::StandInDevice::new(
                    dev.as_raw(),
                    info.friendly_name.as_deref(),
                    stand_in_watch(),
                )
            };
            let raw = given.as_raw();
            // SAFETY: a live `IMMDevice*`, as above.
            let ret = unsafe { orig(this, raw, fallback_headphones, device_changed, config) };
            if ret & 0xFF != 0 {
                tracing::info!(
                    endpoint = info.friendly_name.as_deref().unwrap_or("<unknown>"),
                    endpoint_id = info.id.as_deref().unwrap_or("<unknown>"),
                    form_factor = ?info.form_factor,
                    headphones = fallback_headphones,
                    "audio: recovered spatial audio using fallback endpoint"
                );
                let fallback = Some(Fallback { id: info.id.clone(), default_was_ready });
                return Recovered { ret, fallback };
            }
            let stereo_ret = unsafe {
                retry_with_force_stereo(force_stereo_ptr, || {
                    orig(this, raw, fallback_headphones, device_changed, config)
                })
            };
            if stereo_ret & 0xFF != 0 {
                tracing::info!(
                    endpoint = info.friendly_name.as_deref().unwrap_or("<unknown>"),
                    endpoint_id = info.id.as_deref().unwrap_or("<unknown>"),
                    form_factor = ?info.form_factor,
                    headphones = fallback_headphones,
                    "audio: recovered spatial audio using fallback endpoint with force_stereo=1"
                );
                let fallback = Some(Fallback { id: info.id.clone(), default_was_ready });
                return Recovered { ret: stereo_ret, fallback };
            }
        }

        Recovered::default()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn counts_identical_warnings_and_reports_changed_probes_immediately() {
            let warnings = FailureWarnings::default();
            let start = Instant::now();
            let mut probe = DeviceProbe {
                id: Some("headset".into()),
                friendly_name: None,
                form_factor: None,
                bus: None,
                mix_format: None,
                spatial: SpatialStep::PostFormatStage { format_count: 1 },
                stream_error: None,
                held: false,
            };
            assert_eq!(warnings.count(&probe, start), Some(1));
            let before = start + Duration::from_secs(29);
            for _ in 0..99 {
                assert_eq!(warnings.count(&probe, before), None);
            }
            let next = start + Duration::from_secs(30);
            assert_eq!(warnings.count(&probe, next), Some(100));
            assert_eq!(warnings.count(&probe, next), None);
            let later = next + Duration::from_secs(60);
            assert_eq!(warnings.count(&probe, later), Some(2));
            probe.id = Some("speakers".into());
            assert_eq!(warnings.count(&probe, later), Some(1));
            probe.spatial = SpatialStep::ActivateFailed(1);
            assert_eq!(warnings.count(&probe, later), Some(1));
            probe.spatial = SpatialStep::ActivateFailed(2);
            assert_eq!(warnings.count(&probe, later), Some(1));
            probe.mix_format = Some(MixFormatInfo {
                channels: 2,
                sample_rate: 48000,
                bits_per_sample: 32,
                format_tag: 3,
            });
            assert_eq!(warnings.count(&probe, later), Some(1));
            assert_eq!(warnings.finish_init(0x100), 0x100);
            assert_eq!(warnings.count(&probe, later), None);
            assert_eq!(warnings.finish_init(0x101), 0x101);
            assert_eq!(warnings.count(&probe, later), Some(1));
        }

        /// A default device whose every read-only question is answered well, but
        /// whose spatial stream was refused with an error that says nothing.
        /// Held by another program (only an ordinary stream tells): no try in
        /// stereo, and it is worth asking for once it is free. Not held: as ever.
        #[test]
        fn a_held_default_device_is_known_when_its_stream_is_refused() {
            use std::sync::atomic::{AtomicBool, AtomicU32};
            use windows::Win32::Media::Audio::WAVEFORMATEX;
            use windows::Win32::System::Com::CoTaskMemAlloc;

            const S_OK: i32 = 0;
            const E_FAIL: i32 = 0x8000_4005_u32 as i32;
            static HELD: AtomicBool = AtomicBool::new(true);
            static TRIES: AtomicU32 = AtomicU32::new(0);

            #[repr(C)]
            struct Table([*const c_void; 9]);
            // SAFETY: functions only, never written to.
            unsafe impl Sync for Table {}
            #[repr(C)]
            struct Object(&'static Table);

            static FORMAT: WAVEFORMATEX = WAVEFORMATEX {
                wFormatTag: 3,
                nChannels: 6,
                nSamplesPerSec: 48_000,
                nAvgBytesPerSec: 1_152_000,
                nBlockAlign: 24,
                wBitsPerSample: 32,
                cbSize: 0,
            };

            extern "system" fn refs(_: *mut c_void) -> u32 {
                1
            }
            extern "system" fn ok(_: *mut c_void) -> i32 {
                S_OK
            }
            extern "system" fn fail(_: *mut c_void) -> i32 {
                E_FAIL
            }
            extern "system" fn count(_: *mut c_void, count: *mut u32) -> i32 {
                // SAFETY: the caller's local.
                unsafe { count.write(1) };
                S_OK
            }
            extern "system" fn format(
                _: *mut c_void,
                _: u32,
                out: *mut *const WAVEFORMATEX,
            ) -> i32 {
                // SAFETY: the caller's local.
                unsafe { out.write(&raw const FORMAT) };
                S_OK
            }
            extern "system" fn formats(_: *mut c_void, out: *mut *const c_void) -> i32 {
                static TABLE: Table = Table([
                    fail as *const c_void,
                    refs as *const c_void,
                    refs as *const c_void,
                    count as *const c_void,
                    format as *const c_void,
                    fail as *const c_void,
                    fail as *const c_void,
                    fail as *const c_void,
                    fail as *const c_void,
                ]);
                static FORMATS: Object = Object(&TABLE);
                // SAFETY: the caller's local.
                unsafe { out.write((&raw const FORMATS).cast()) };
                S_OK
            }
            extern "system" fn mix_format(_: *mut c_void, out: *mut *mut WAVEFORMATEX) -> i32 {
                // SAFETY: the caller frees it with `CoTaskMemFree`, as Windows says.
                unsafe {
                    let own = CoTaskMemAlloc(size_of::<WAVEFORMATEX>()).cast::<WAVEFORMATEX>();
                    if own.is_null() {
                        return E_FAIL;
                    }
                    own.write_unaligned(FORMAT);
                    out.write(own);
                }
                S_OK
            }
            extern "system" fn initialize(_: *mut c_void) -> i32 {
                if HELD.load(Ordering::Relaxed) {
                    DEVICE_IN_USE as i32
                } else {
                    S_OK
                }
            }
            extern "system" fn activate(
                _: *mut c_void,
                iid: *const GUID,
                _: u32,
                _: *const c_void,
                out: *mut *const c_void,
            ) -> i32 {
                static SPATIAL_TABLE: Table = Table([
                    fail as *const c_void,
                    refs as *const c_void,
                    refs as *const c_void,
                    fail as *const c_void,
                    fail as *const c_void,
                    fail as *const c_void,
                    formats as *const c_void,
                    fail as *const c_void,
                    ok as *const c_void,
                ]);
                static SPATIAL: Object = Object(&SPATIAL_TABLE);
                static CLIENT_TABLE: Table = Table([
                    fail as *const c_void,
                    refs as *const c_void,
                    refs as *const c_void,
                    initialize as *const c_void,
                    fail as *const c_void,
                    fail as *const c_void,
                    fail as *const c_void,
                    fail as *const c_void,
                    mix_format as *const c_void,
                ]);
                static CLIENT: Object = Object(&CLIENT_TABLE);
                // SAFETY: the caller's locals.
                unsafe {
                    let object = if *iid == ISpatialAudioClient::IID {
                        &raw const SPATIAL
                    } else if *iid == IAudioClient::IID {
                        &raw const CLIENT
                    } else {
                        return E_FAIL;
                    };
                    out.write(object.cast());
                }
                S_OK
            }
            static DEVICE_TABLE: Table = Table([
                fail as *const c_void,
                refs as *const c_void,
                refs as *const c_void,
                activate as *const c_void,
                fail as *const c_void,
                fail as *const c_void,
                fail as *const c_void,
                fail as *const c_void,
                fail as *const c_void,
            ]);
            static DEVICE: Object = Object(&DEVICE_TABLE);
            unsafe extern "system" fn title_init(
                _: *mut c_void,
                _: *mut c_void,
                _: u32,
                _: u32,
                _: *const c_void,
            ) -> u32 {
                TRIES.fetch_add(1, Ordering::Relaxed);
                0
            }

            for held in [true, false] {
                HELD.store(held, Ordering::Relaxed);
                TRIES.store(0, Ordering::Relaxed);
                let mut force_stereo = 0u8;
                // SAFETY: an object with the functions of an `IMMDevice`, an
                // initializer that reads nothing, and a local for its flag.
                let tried = unsafe {
                    recover_default(
                        title_init,
                        std::ptr::null_mut(),
                        (&raw const DEVICE).cast_mut().cast(),
                        0,
                        0,
                        std::ptr::null(),
                        &mut force_stereo,
                    )
                };
                let Err(failed) = tried else {
                    panic!("the title's initializer never succeeds here");
                };
                assert_eq!(failed.was_ready, !held);
                assert_eq!(TRIES.load(Ordering::Relaxed), u32::from(!held), "held: {held}");
                // Never worked before: only a held one is asked for when it is free.
                assert_eq!(DefaultDevice::new().worth_asking(true, failed.was_ready), held);
            }
        }

        #[test]
        fn successful_default_init_does_not_create_warning_state() {
            let warnings = FailureWarnings::default();
            assert_eq!(warnings.finish_init(1), 1);
            assert!(warnings.0.get().is_none());
        }
    }
}

#[cfg(windows)]
use win_probe::recover_spatial_init;

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(
        index: usize,
        id: &str,
        name: &str,
        form_factor: Option<u32>,
        spatial_ok: bool,
        format_count: u32,
    ) -> CandidateInfo {
        CandidateInfo {
            index,
            id: Some(id.to_string()),
            friendly_name: Some(name.to_string()),
            form_factor,
            bus: None,
            spatial_ok,
            format_count,
        }
    }

    #[test]
    fn virtual_headphones_come_after_every_real_device() {
        let mut candidates = vec![
            cand(0, "{vr}", "Headphones (Oculus Virtual Audio Device)", Some(3), true, 4),
            cand(1, "{router}", "Headphones (Some Router)", Some(3), true, 4),
            cand(2, "{hdmi}", "NVIDIA High Definition Audio", Some(9), true, 4),
            cand(3, "{speakers}", "Speakers (USB DAC)", Some(1), true, 1),
        ];
        // The first is known by its name alone, the second by its bus alone.
        candidates[1].bus = Some("ROOT".into());
        candidates[2].bus = Some("HDAUDIO".into());
        candidates[3].bus = Some("TUSBAUDIO_ENUM".into());
        assert_eq!(rank_fallback_candidates(&candidates, None), vec![3, 2, 0, 1]);
        // A virtual one is still better than silence.
        assert_eq!(rank_fallback_candidates(&candidates[..1], None), vec![0]);
        assert!(!is_virtual_endpoint(Some("USB"), Some("Virtual:X Soundbar")), "the bus decides where it is known");
        assert!(!is_virtual_endpoint(None, None));
    }

    #[test]
    fn a_default_device_that_worked_is_left_to_the_title_for_two_seconds() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut d = DefaultDevice::new();
        // At the start nothing has worked: look for another device at once.
        assert_eq!(d.failed(t0), OnFailure::Recover);
        assert_eq!(d.works(), 0);
        assert_eq!(d.failed(ms(8000)), OnFailure::TitleTries { first: true });
        assert_eq!(d.failed(ms(8110)), OnFailure::TitleTries { first: false });
        assert_eq!(d.works(), 2, "a short drop-out heals with no other device used");
        // A new drop-out has its own two seconds.
        assert_eq!(d.failed(ms(20_000)), OnFailure::TitleTries { first: true });
        assert_eq!(d.failed(ms(21_999)), OnFailure::TitleTries { first: false });
        assert_eq!(d.failed(ms(22_000)), OnFailure::Recover);
        assert_eq!(d.failed(ms(22_100)), OnFailure::Recover, "with no other device the search goes on");
    }

    #[test]
    fn the_default_device_is_looked_at_three_times_and_no_more() {
        let t0 = Instant::now();
        let mut d = DefaultDevice::new();
        d.works();
        d.failed(t0);
        let first = d.fell_back();
        assert_eq!(d.next_look(first), Some(LOOKS[0]));
        // It looked ready, was asked for and failed: straight back, no two seconds.
        d.looks += 1;
        d.asked = Some(t0);
        assert_eq!(d.failed(t0 + Duration::from_millis(300)), OnFailure::Recover);
        let second = d.fell_back();
        assert_eq!(d.next_look(first), None, "the older watcher ends");
        assert_eq!(d.next_look(second), Some(LOOKS[1]));
        d.looks = LOOKS.len();
        assert_eq!(d.next_look(second), None);
        // A change that was not ours gives the looks back.
        assert_eq!(d.failed(t0 + Duration::from_secs(300)), OnFailure::TitleTries { first: true });
        let third = d.fell_back();
        assert_eq!(d.next_look(third), Some(LOOKS[0]));
        d.works();
        assert_eq!(d.next_look(third), None, "nothing to look for once the default device plays");
    }

    #[test]
    fn an_old_request_does_not_shorten_a_later_drop_out() {
        let t0 = Instant::now();
        let mut d = DefaultDevice::new();
        d.works();
        d.asked = Some(t0);
        assert_eq!(d.failed(t0 + ASK_HOLDS), OnFailure::TitleTries { first: true });
    }

    #[test]
    fn a_device_that_never_worked_is_asked_for_only_once_it_changed() {
        let mut d = DefaultDevice::new();
        assert!(!d.worth_asking(true, true), "as ready as when it failed");
        assert!(d.worth_asking(true, false));
        assert!(!d.worth_asking(false, false));
        d.works();
        assert!(d.worth_asking(true, true));
        assert!(!d.worth_asking(false, true));
    }

    /// Another program holds the default device: however long, the sound that
    /// plays is not interrupted, and the device is used once it is free.
    #[test]
    fn a_held_default_device_costs_no_interruption_and_is_taken_when_free() {
        let t0 = Instant::now();
        for worked in [false, true] {
            let mut d = DefaultDevice {
                worked,
                ..DefaultDevice::new()
            };
            let outcome = d.fell_back();
            for _ in 0..200 {
                assert_eq!(d.look(true, true, false), Look::Held);
            }
            assert_eq!(d.next_look(outcome), Some(LOOKS[0]), "no look is used up");
            assert_eq!(d.look(true, false, false), Look::Ask);
            assert_eq!(d.looks, 1);
            // One that only seems free cannot cut the sound for ever.
            for _ in 1..LOOKS.len() {
                d.asked = Some(t0);
                assert_eq!(d.failed(t0), OnFailure::Recover);
                d.fell_back();
                assert_eq!(d.look(true, false, false), Look::Ask);
            }
            d.asked = Some(t0);
            d.failed(t0);
            let last = d.fell_back();
            assert_eq!(d.next_look(last), None);
        }
        let mut d = DefaultDevice::new();
        assert_eq!(
            d.look(true, false, true),
            Look::Leave,
            "as ready as when it failed"
        );
        assert_eq!(d.look(false, false, false), Look::Leave);
    }

    #[test]
    fn the_log_names_the_error_of_the_stream_itself() {
        let ready = SpatialStep::PostFormatStage { format_count: 4 };
        let (step, hr, count) = ready.summary_with(Some(DEVICE_IN_USE));
        assert!(step.ends_with("ActivateSpatialAudioStream"));
        assert_eq!((hr, count), (Some(DEVICE_IN_USE), 4));
        assert_eq!(ready.summary_with(None), ready.summary());
        // A question that failed before the stream comes first.
        let early = SpatialStep::ActivateFailed(1);
        assert_eq!(early.summary_with(Some(DEVICE_IN_USE)), early.summary());
    }

    #[test]
    fn only_a_speaker_set_of_six_channels_loses_the_headphones_flag() {
        assert_eq!(default_headphones_flag(1, Some(1), Some(6)), 0);
        assert_eq!(default_headphones_flag(1, Some(9), Some(6)), 0, "a receiver by HDMI");
        assert_eq!(default_headphones_flag(0xAB01, Some(1), Some(6)) & 0xFF, 0, "the title reads the low byte");
        assert_eq!(default_headphones_flag(0, Some(1), Some(6)), 0);
        assert_eq!(default_headphones_flag(1, Some(3), Some(6)), 1);
        assert_eq!(default_headphones_flag(1, Some(5), Some(6)), 1);
        assert_eq!(default_headphones_flag(1, None, Some(6)), 1);
        assert_eq!(default_headphones_flag(1, Some(1), Some(2)), 1);
        assert_eq!(default_headphones_flag(1, Some(1), Some(4)), 1);
        assert_eq!(default_headphones_flag(1, Some(1), Some(8)), 1);
        assert_eq!(default_headphones_flag(1, Some(1), None), 1);
    }

    #[test]
    fn skips_failed_virtual_sonar_and_ranks_physical_endpoints_first() {
        let candidates = vec![
            // Default virtual Sonar endpoint that failed.
            cand(0, "{sonar-game}", "SteelSeries Sonar - Gaming", Some(10), true, 4),
            // Broken virtual cable (no spatial support).
            cand(1, "{vb-cable}", "CABLE Input (VB-Audio)", Some(10), false, 0),
            // Unknown virtual endpoint that supports spatial.
            cand(2, "{sonar-chat}", "SteelSeries Sonar - Chat", Some(10), true, 8),
            // HDMI monitor audio.
            cand(3, "{hdmi}", "NVIDIA High Definition Audio", Some(9), true, 4),
            // Desktop speakers.
            cand(4, "{speakers}", "Speakers (Realtek Audio)", Some(1), true, 2),
            // Physical headset (highest priority).
            cand(5, "{headset}", "Headphones (Arctis Nova Pro)", Some(3), true, 2),
            // Endpoint with 0 formats must be excluded.
            cand(6, "{empty}", "Empty Spatial", Some(5), true, 0),
        ];

        let order = rank_fallback_candidates(&candidates, Some("{SONAR-GAME}"));
        assert_eq!(order, vec![5, 4, 3, 2]);
    }

    #[test]
    fn ties_within_same_form_factor_prefer_higher_format_count_then_index() {
        let candidates = vec![
            cand(0, "{hp-a}", "Headphones A", Some(3), true, 2),
            cand(1, "{hp-b}", "Headset B", Some(5), true, 6),
            cand(2, "{hp-c}", "Headphones C", Some(3), true, 6),
        ];
        let order = rank_fallback_candidates(&candidates, None);
        assert_eq!(order, vec![1, 2, 0]);
    }

    #[test]
    fn headphones_flag_matches_form_factor_or_preserves_original() {
        assert_eq!(headphones_flag_for_form_factor(Some(3), 0), 1);
        assert_eq!(headphones_flag_for_form_factor(Some(5), 0), 1);
        assert_eq!(headphones_flag_for_form_factor(Some(1), 1), 0);
        assert_eq!(headphones_flag_for_form_factor(Some(9), 1), 0);
        assert_eq!(headphones_flag_for_form_factor(Some(10), 1), 1);
        assert_eq!(headphones_flag_for_form_factor(None, 0), 0);
    }

    #[test]
    fn force_stereo_retry_restores_on_failure_and_keeps_on_success() {
        let mut flag: u8 = 0;

        // Failed retry must restore flag back to 0.
        let r_fail = unsafe {
            retry_with_force_stereo(&mut flag, || {
                assert_eq!(flag, 1);
                0
            })
        };
        assert_eq!(r_fail, 0);
        assert_eq!(flag, 0);

        // Successful retry returns non-zero and keeps flag at 1.
        let r_ok = unsafe {
            retry_with_force_stereo(&mut flag, || {
                assert_eq!(flag, 1);
                1
            })
        };
        assert_eq!(r_ok, 1);
        assert_eq!(flag, 1);

        // When flag is already non-zero, retry is skipped.
        let mut called = false;
        let r_skip = unsafe {
            retry_with_force_stereo(&mut flag, || {
                called = true;
                1
            })
        };
        assert_eq!(r_skip, 0);
        assert!(!called);
        assert_eq!(flag, 1);

        // Null pointer is a safe no-op.
        let r_null = unsafe { retry_with_force_stereo(std::ptr::null_mut(), || 1) };
        assert_eq!(r_null, 0);
    }

    #[test]
    fn spatial_step_summary_never_reports_fake_zero_hresult_for_post_format_stage() {
        assert_eq!(
            SpatialStep::ActivateFailed(0x8889_0008).summary(),
            ("Activate(ISpatialAudioClient)", Some(0x8889_0008), 0)
        );
        assert_eq!(
            SpatialStep::GetFormatFailed(0x8007_0057).summary(),
            ("IAudioFormatEnumerator::GetFormat(0)", Some(0x8007_0057), 0)
        );
        assert_eq!(
            SpatialStep::FormatUnsupported(0x8889_0008).summary(),
            ("ISpatialAudioClient::IsAudioObjectFormatSupported", Some(0x8889_0008), 0)
        );
        assert_eq!(
            SpatialStep::EmptyFormats.summary(),
            ("IAudioFormatEnumerator::GetCount(0)", None, 0)
        );
        let (step, hr, count) = SpatialStep::PostFormatStage { format_count: 4 }.summary();
        assert_eq!(hr, None);
        assert_eq!(count, 4);
        assert!(step.contains("unavailable"));
        assert!(SpatialStep::PostFormatStage { format_count: 4 }.ready());
        assert!(!SpatialStep::EmptyFormats.ready());
    }
}
