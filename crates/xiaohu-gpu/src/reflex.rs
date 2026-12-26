//! Reflex (NVIDIA's low latency mode): the driver holds the title's update
//! thread at the start of a game tick until the card can take the frame that
//! tick makes, so the frame's input is read as late as it can be and no
//! frame waits in the queue behind another.
//!
//! The driver needs two things from an application: a call in which it may
//! sleep, just before a frame's simulation reads its input, and markers that
//! say where a frame's simulation, its submission and its present begin and
//! end, each with the frame's number. The title has neither (a console has
//! no such driver), so the layer gives both from what it knows of the
//! title's frame:
//!
//! - The sleep and the simulation's markers stand around the title's
//!   in-game tick (`xiaohu_game::hooks::Hooks::ingame_tick`), on its update
//!   thread: the tick runs the job graph that reads the pads, updates the
//!   game, then waits for the render thread and builds the frame's draws.
//! - The title's submit thread begins a frame at the origin event
//!   ([`crate::frame`]), but the submission begins at the first work of the
//!   frame sent to the card ([`submit_started`]), behind the waits for the
//!   card ahead of it: a wait inside the submission would be counted as the
//!   application's submitting time, which the driver paces by. It ends after
//!   the final list is sent. Present markers bracket the swap chain call.
//!   With generation the first picture sent for this frame carries its
//!   number, not a later picture shown by the pacer.
//!
//! A frame's number is given at its tick, behind the driver's sleep (through
//! Streamline before it: its sleep takes the number), and has to stand on its
//! present, which another thread makes a tick or two later. It goes there
//! with the frame, by the three places where the title hands a frame on:
//!
//! - The update thread flips the frame heaps once in the tick, when the
//!   render thread has finished the frame before and before it is let into
//!   this one ([`frame_built`]): the tick's number waits there for the
//!   render thread. A number still waiting from an earlier flip is of a
//!   frame the render thread never began.
//! - The render thread begins a frame by posting its token item to the
//!   submit thread ([`frame_posted`], `Hooks::post_frame_token`): the
//!   number joins a queue in the items' order. With no number waiting (a
//!   frame no tick built: the loading screen) the queue gets 0. Only
//!   Streamline needs a number for it, assigned at submission.
//! - The submit thread runs that item as the origin event and takes the
//!   queue's oldest number; the present that follows carries it.
//!
//! A tick that builds no frame (a change of the game's state) marks a
//! simulation whose number no present takes.
//!
//! The calls are NVAPI's (`nvapi64.dll`): the driver's own on Windows, and
//! under Proton dxvk-nvapi's, which hands them to vkd3d-proton's low latency
//! device (`VK_NV_low_latency2`). dxvk-nvapi numbers the frames anew in the
//! order it first sees each; vkd3d-proton takes the number 0 as none,
//! expects the presents' numbers to rise, and gives each submission the
//! lowest number of a simulation start above the last present's end. Numbers
//! from one counter that only ticks draw on, first marked at their ticks and
//! presented in the ticks' order, meet all of it, also where frames of ticks
//! and frames of none mix (into and out of the loading screen). Through
//! Streamline a repeat can overtake queued ticks. [`Submitting::own_number`]
//! reserves room to renumber those frames in submission order. If a repeat
//! presents after the next tick has begun on every tick, each repeat opens
//! a new runway and renumbers the queued tick. Present IDs stay strictly
//! increasing but no longer match their tick's `SimulationStart` and `Sleep`
//! IDs. Keeping those IDs would put the presents out of order.
//!
//! The mode is asked for ([`set`]: off, on, or on with boost, which also
//! holds the card at its highest clock whatever the load) by the layer's
//! settings, at the start and from its menu while the title runs. What is
//! asked for is given to the driver by the title's thread that next comes
//! to a tick, an origin event or a present, so NVAPI is first called where
//! the host device is sure to be there, and is not loaded at all while the
//! mode stays off.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use windows::core::Interface;

pub(crate) mod band;
pub(crate) mod feed;
mod forecast;
pub(crate) mod hold;
mod learns;
pub(crate) mod rest;
pub(crate) mod start;

/// NVAPI's functions, by their numbers for `nvapi_QueryInterface`.
const INITIALIZE: u32 = 0x0150_E828;
const SET_SLEEP_MODE: u32 = 0xAC1C_A9E0;
const SLEEP: u32 = 0x852C_D1D2;
const SET_LATENCY_MARKER: u32 = 0xD998_4C05;
const GET_LATENCY: u32 = 0x1A58_7F9C;

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    /// The shortest frame the driver's sleep allows, 0 for no limit.
    minimum_interval_us: u32,
    use_markers: u8,
    use_min_queue_time: u8,
    reserved: [u8; 30],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    reserved0: u64,
    reserved: [u8; 56],
}

const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);

/// NVAPI's `NV_LATENCY_RESULT_PARAMS_V1` and its inline FrameReport.
#[repr(C)]
struct NvLatencyResult {
    version: u32,
    frame_report: [NvFrameReport; crate::slfg::abi::REFLEX_FRAME_REPORT_COUNT],
    reserved: [u8; 32],
}

#[repr(C)]
struct NvFrameReport {
    timing: FrameTiming,
    gpu_active_render_time_us: u32,
    gpu_frame_time_us: u32,
    camera_constructed_time: u64,
    cross_adapter_copy_time_us: u32,
    ai_frame_time_us: u32,
    reserved: [u8; 104],
}

type GetLatency = unsafe extern "C" fn(*mut c_void, *mut NvLatencyResult) -> i32;

const _: () = {
    assert!(size_of::<FrameTiming>() == 112);
    assert!(offset_of!(FrameTiming, frame_id) == 0);
    assert!(offset_of!(FrameTiming, input) == 8);
    assert!(offset_of!(FrameTiming, sim) == 16);
    assert!(offset_of!(FrameTiming, submit) == 32);
    assert!(offset_of!(FrameTiming, present) == 48);
    assert!(offset_of!(FrameTiming, driver) == 64);
    assert!(offset_of!(FrameTiming, os_queue) == 80);
    assert!(offset_of!(FrameTiming, gpu) == 96);
    assert!(size_of::<NvFrameReport>() == 240);
    assert!(offset_of!(NvFrameReport, timing) == 0);
    assert!(offset_of!(NvFrameReport, gpu_active_render_time_us) == 112);
    assert!(offset_of!(NvFrameReport, gpu_frame_time_us) == 116);
    assert!(offset_of!(NvFrameReport, camera_constructed_time) == 120);
    assert!(offset_of!(NvFrameReport, cross_adapter_copy_time_us) == 128);
    assert!(offset_of!(NvFrameReport, ai_frame_time_us) == 132);
    assert!(offset_of!(NvFrameReport, reserved) == 136);
    assert!(size_of::<NvLatencyResult>() == 15_400);
    assert!(offset_of!(NvLatencyResult, version) == 0);
    assert!(offset_of!(NvLatencyResult, frame_report) == 8);
    assert!(offset_of!(NvLatencyResult, reserved) == 15_368);
};

/// A structure's version word: its size, and version 1 above it.
const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

/// `NV_LATENCY_MARKER_TYPE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Kind {
    SimulationStart = 0,
    SimulationEnd = 1,
    SubmitStart = 2,
    SubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
    /// Around a present that is not the title's own ([`band`]).
    OutOfBandPresentStart = 11,
    OutOfBandPresentEnd = 12,
}

struct Api {
    /// Through Streamline (`crate::slfg`, whose frame generation needs its
    /// Reflex): the NVAPI fields are not used.
    streamline: bool,
    /// The host device (it lives as long as the process), as NVAPI takes it.
    device: usize,
    set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
    sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
    get_latency: Option<GetLatency>,
    /// The out-of-band calls, where they are asked for.
    band: Option<band::Calls>,
    /// How the mode and the screen stand, by the driver.
    sleep_status: Option<rest::status::Call>,
}

/// What the driver's low latency mode is asked to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    On = 1,
    /// On, and the card held at its highest clock.
    Boost = 2,
}

/// NVAPI's calls, or why there are none; looked for when the mode is first
/// asked to be on.
static API: OnceLock<Result<Api, String>> = OnceLock::new();
/// The mode asked for, the one last given to the driver (`NONE` before the
/// first), and the last `minimum_interval_us` given.
static WANTED: AtomicU8 = AtomicU8::new(Mode::On as u8);
static EXPLICIT: AtomicBool = AtomicBool::new(false);
static GIVEN: AtomicU8 = AtomicU8::new(NONE);
static GIVEN_INTERVAL_US: AtomicU32 = AtomicU32::new(u32::MAX);
/// Last frame invalidated by a mode change. Serialize only mode changes
/// and marker calls, never sleep, frame recording or DXGI Present.
static GIVING: Mutex<u64> = Mutex::new(0);
const NONE: u8 = u8::MAX;
// Separate GIVEN value so toggling frame generation reapplies the driver
// mode even when the menu selection stays On.
const MARKERS_ONLY: u8 = 3;

/// Reads a `XIAOHU_*` environment variable first, falling back to its `VICTORY_*` alias.
fn env_var(victory: &str, xiaohu: &str) -> Option<String> {
    std::env::var(xiaohu)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var(victory).ok().filter(|v| !v.trim().is_empty()))
}

/// `VICTORY_REFLEX_BOOST=1` (or `XIAOHU_REFLEX_BOOST=1`): promotes default Reflex
/// Low Latency (`Mode::On`, when not explicitly chosen by the player) to Low Latency
/// + Boost (`Mode::Boost`) while still respecting an explicit player choice (`Off` or `On`).
fn env_boost() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_boost(env_var("VICTORY_REFLEX_BOOST", "XIAOHU_REFLEX_BOOST").as_deref()))
}

fn parse_boost(raw: Option<&str>) -> bool {
    matches!(raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("1" | "on" | "true"))
}

/// Effective mode given requested `wanted`, `boost_env` (`VICTORY_REFLEX_BOOST=1`),
/// and whether the player explicitly chose `wanted` in settings / F1 menu.
fn effective_mode(wanted: u8, boost_env: bool, explicit: bool) -> u8 {
    if boost_env && !explicit && wanted == Mode::On as u8 {
        Mode::Boost as u8
    } else {
        wanted
    }
}

/// Optional Reflex hardware frame limiter (`VICTORY_REFLEX_FPS` / `XIAOHU_REFLEX_FPS`,
/// `1..=1000` displayed FPS; unset = 0 = unlimited).
fn env_fps_limit() -> Option<u32> {
    static FPS: OnceLock<Option<u32>> = OnceLock::new();
    *FPS.get_or_init(|| parse_fps_limit(env_var("VICTORY_REFLEX_FPS", "XIAOHU_REFLEX_FPS").as_deref()))
}

fn parse_fps_limit(raw: Option<&str>) -> Option<u32> {
    raw.map(str::trim)
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|fps| (1..=1000).contains(fps))
}

/// Converts a displayed-FPS target and frame-generation multiplier (`1..=6`)
/// into NVAPI's `minimum_interval_us` (rendered-frame interval in microseconds).
fn frame_limit_interval_us(fps: Option<u32>, fg_generated_each: u32) -> u32 {
    let Some(fps @ 1..=1000) = fps else { return 0 };
    let mult = u64::from(fg_generated_each) + 1;
    (1_000_000u64 * mult / u64::from(fps)) as u32
}

/// The limit `fps` as it goes to the driver, with `generated` frames of the layer's own
/// to each of the title's. Through Streamline (`shown`: the frames DLSS-G last said it
/// showed for one of the title's, 1 in a menu or a load) only where it is asked for:
/// NVIDIA does not say which frames its limit counts there, and if it is the shown
/// ones, this makes 30 of 60.
fn limit_us(fps: Option<u32>, generated: u32, shown: Option<u32>, through_streamline: impl FnOnce() -> bool) -> u32 {
    let generated = match shown {
        None => generated,
        Some(shown) => {
            if fps.is_none() || !through_streamline() {
                return 0;
            }
            shown.saturating_sub(1)
        }
    };
    frame_limit_interval_us(fps, generated)
}

/// `XIAOHU_SL_REFLEX_FPS` (alias `VICTORY_SL_REFLEX_FPS`), off by default. Asked only
/// where a limit was set.
pub(crate) fn limits_through_streamline() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_SL_REFLEX_FPS", "VICTORY_SL_REFLEX_FPS").unwrap_or(false);
        tracing::info!(on, "Reflex: XIAOHU_REFLEX_FPS counts through Streamline only with XIAOHU_SL_REFLEX_FPS=1");
        on
    })
}

/// The mode asked for; at least on while Streamline generates frames,
/// which needs Reflex.
fn wanted_now() -> u8 {
    let wanted = WANTED.load(Relaxed);
    if wanted == Mode::Off as u8 && crate::slfg::live() && crate::dlssfg::asked_count() != 0 { Mode::On as u8 } else { wanted }
}

fn wanted_effective() -> (u8, u32) {
    let explicit = EXPLICIT.load(Relaxed);
    static FORCED: OnceLock<bool> = OnceLock::new();
    let mode = mode_without_sleep(
        effective_mode(wanted_now(), env_boost(), explicit),
        explicit,
        sleep_enabled(),
        || {
            *FORCED.get_or_init(|| forced_on(env_var("VICTORY_REFLEX", "XIAOHU_REFLEX").as_deref()))
                || crate::slfg::reflex_ready()
                || crate::slfg::live()
                || crate::dlssfg::asked_count() != 0
                || crate::dlssfg::generated_each() != 0
        },
    );
    let interval_us = if mode == Mode::Off as u8 || mode == MARKERS_ONLY {
        0
    } else {
        let shown = crate::slfg::reflex_ready().then(crate::slfg::shown_per_frame);
        limit_us(env_fps_limit(), crate::dlssfg::generated_each(), shown, limits_through_streamline)
    };
    (mode, interval_us)
}

fn on_mode(sleep: bool, requires_low_latency: impl FnOnce() -> bool) -> u8 {
    if sleep || requires_low_latency() { Mode::On as u8 } else { MARKERS_ONLY }
}

/// `mode` as it goes to the driver. Without our sleep before the tick ([`sleep_enabled`]) the
/// driver's low latency mode moves its wait into Present (frames of a constant 33 or 67 ms), so
/// only the markers stay, unless `requires_low_latency`. Also for the boost that
/// `VICTORY_REFLEX_BOOST=1` made of a plain "on": the launcher sets that at every start, and
/// `XIAOHU_REFLEX_SLEEP=0` never came to this through it. A boost chosen in the menu stays.
fn mode_without_sleep(
    mode: u8,
    explicit: bool,
    sleep: bool,
    requires_low_latency: impl FnOnce() -> bool,
) -> u8 {
    let made_by_us = mode == Mode::Boost as u8 && !explicit;
    if (mode == Mode::On as u8 || made_by_us) && on_mode(sleep, requires_low_latency) == MARKERS_ONLY {
        MARKERS_ONLY
    } else {
        mode
    }
}

fn forced_on(value: Option<&str>) -> bool {
    value.and_then(|v| xiaohu_core::switch::match_word(v, &["1", "on", "boost"])).is_some()
}

fn sleep_mode(wanted: u8, streamline: bool, interval_us: u32, min_queue: bool) -> SleepMode {
    let markers_only = wanted == MARKERS_ONLY && !streamline;
    SleepMode {
        version: version::<SleepMode>(),
        low_latency: u8::from(wanted != Mode::Off as u8 && !markers_only),
        boost: u8::from(wanted == Mode::Boost as u8),
        minimum_interval_us: if markers_only { 0 } else { interval_us },
        use_markers: 1,
        use_min_queue_time: u8::from(min_queue && !markers_only),
        reserved: [0; 30],
    }
}

/// Asks for default `mode` (allows `VICTORY_REFLEX_BOOST=1` to promote `On` to `Boost`),
/// from any thread at any time.
pub fn set(mode: Mode) {
    EXPLICIT.store(false, Relaxed);
    WANTED.store(mode as u8, Relaxed);
}

/// Asks for an explicit player-selected `mode`, winning over `VICTORY_REFLEX_BOOST=1`.
pub fn set_explicit(mode: Mode) {
    EXPLICIT.store(true, Relaxed);
    WANTED.store(mode as u8, Relaxed);
}

/// Effective Reflex low-latency mode name (`"off"`, `"on"`, or `"boost"`).
pub fn current_mode_name() -> &'static str {
    let (mode, _) = wanted_effective();
    match mode {
        x if x == Mode::Off as u8 => "off",
        x if x == Mode::Boost as u8 => "boost",
        _ => "on",
    }
}

/// Optional Reflex hardware frame limiter (`VICTORY_REFLEX_FPS` / `XIAOHU_REFLEX_FPS`).
pub fn current_fps_limit() -> Option<u32> {
    env_fps_limit()
}

/// For the settings menu: how the mode stands now.
pub fn status() -> String {
    let (wanted, _) = wanted_effective();
    if GIVEN.load(Relaxed) != wanted {
        return xiaohu_core::i18n::text("status.reflex_next_frame").to_owned();
    }
    match API.get() {
        Some(Err(why)) if wanted != Mode::Off as u8 => xiaohu_core::i18n::format("status.not_there", &[why]),
        _ if wanted != Mode::Off as u8 && !submitting().active => {
            xiaohu_core::i18n::text("status.reflex_refused").to_owned()
        }
        _ => String::new(),
    }
}

fn apply_mode() {
    let (wanted, interval_us) = wanted_effective();
    if !crate::device::is_discrete_nvidia() && GIVEN.load(Relaxed) == wanted {
        return;
    }
    if GIVEN.load(Relaxed) != wanted || GIVEN_INTERVAL_US.load(Relaxed) != interval_us {
        give();
    } else if PAUSE_SYNC.paused_live.load(Relaxed)
        && PAUSE_SYNC.resume_retry_ready(crate::host::now_us())
        && (PAUSE_SYNC.restore_pending.load(Relaxed)
            || PAUSE_SYNC.generation.load(Relaxed) == 0
            || pause_held(wanted, interval_us))
    {
        retry_pending_restore();
    }
}

/// Gives the mode asked for to the driver: one thread at a time.
#[cold]
fn give() {
    let mut invalid_through = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    let (wanted, interval_us) = wanted_effective();
    if GIVEN.load(Relaxed) == wanted && GIVEN_INTERVAL_US.load(Relaxed) == interval_us {
        return;
    }
    // Only the number of pictures per frame changed. Keep posted ticks
    // and a presentation that has begun but has not pinned its token yet.
    if GIVEN.load(Relaxed) == wanted && matches!(API.get(), Some(Ok(api)) if api.streamline)
        && submitting().active
    {
        let Some(_guard) = SUBMITTING.try_begin_pause_sync() else { return };
        let status = crate::slfg::reflex_set(1 + u32::from(wanted == Mode::Boost as u8), interval_us);
        if status != 0 {
            tracing::warn!(status, interval_us, "Reflex: frame limit change refused, keeping the previous mode");
        }
        // As for a refused mode, do not retry the same request every tick.
        GIVEN_INTERVAL_US.store(interval_us, Relaxed);
        return;
    }
    // Order: GIVING then SUBMITTING. Invalidate before changing the driver,
    // including On <-> Boost and refused changes. No frame lock across NVAPI.
    // If Sleep or Present is using the current mode, leave GIVEN unchanged
    // so the next apply_mode retries without waiting for the driver.
    let Some(last) = SUBMITTING.reset() else { return };
    *invalid_through = last;
    let on = wanted != Mode::Off as u8;
    // Off with NVAPI never loaded: nothing to tell the driver.
    let api = if on { Some(API.get_or_init(load)) } else { API.get() };
    let active = match api {
        None => false,
        Some(Err(why)) => {
            if on {
                tracing::info!("Reflex: not available: {why}");
            }
            false
        }
        Some(Ok(api)) => {
            let boost = wanted == Mode::Boost as u8;
            let mut mode = sleep_mode(wanted, api.streamline, interval_us, min_queue_enabled());
            // SAFETY: the host device and a structure of the version it
            // names. The mode is the device's: a swap chain made later
            // takes it.
            let status = if api.streamline {
                crate::slfg::reflex_set(u32::from(on) + u32::from(boost), interval_us)
            } else {
                unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) }
            };
            if status != 0 {
                if on && mode.low_latency == 0 {
                    tracing::warn!(status, "Reflex: NvAPI_D3D_SetSleepMode refused markers-only mode (status -3: the driver has none)");
                } else {
                    tracing::warn!(status, "Reflex: NvAPI_D3D_SetSleepMode refused the low latency mode (status -3: the driver has none)");
                }
                false
            } else if on && mode.low_latency == 0 {
                tracing::info!("Reflex: native markers enabled with low latency mode off");
                true
            } else if on {
                tracing::info!(
                    boost,
                    minimum_interval_us = interval_us,
                    min_queue = !api.streamline && min_queue_enabled(),
                    pre_tick_sleep = sleep_enabled(),
                    "Reflex: low latency mode on"
                );
                true
            } else {
                tracing::info!("Reflex: low latency mode off");
                false
            }
        }
    };
    {
        let mut frames = submitting();
        frames.active = active;
        frames.every_frame = matches!(api, Some(Ok(api)) if api.streamline);
        frames.mode_generation = frames.mode_generation.wrapping_add(1).max(1);
        frames.mode_since_frame = last;
        frames.cpu_paused = false;
        frames.restore_pending = false;
    }
    PAUSE_SYNC.clear_for_mode_change();
    GIVEN.store(wanted, Relaxed);
    GIVEN_INTERVAL_US.store(interval_us, Relaxed);
}

fn load() -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let host = crate::host::host().ok_or("no host device")?;
    if !crate::device::is_discrete_nvidia() {
        return Err("the active card is not a discrete NVIDIA GPU".into());
    }
    if crate::slfg::reflex_ready() {
        unsafe extern "C" fn unused_mode(_: *mut c_void, _: *mut SleepMode) -> i32 {
            -1
        }
        unsafe extern "C" fn unused_sleep(_: *mut c_void) -> i32 {
            -1
        }
        unsafe extern "C" fn unused_marker(_: *mut c_void, _: *mut Marker) -> i32 {
            -1
        }
        tracing::info!("Reflex: through Streamline (its frame generation needs Streamline's Reflex and PCL markers)");
        return Ok(Api {
            streamline: true,
            device: 0,
            set_sleep_mode: unused_mode,
            sleep: unused_sleep,
            marker: unused_marker,
            get_latency: None,
            band: None,
            sleep_status: None,
        });
    }
    let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
    // SAFETY: a terminated name.
    let module = unsafe { LoadLibraryW(name.as_ptr()) };
    if module.is_null() {
        return Err("no nvapi64.dll: the card's driver is not NVIDIA's".into());
    }
    // SAFETY: a loaded module and a terminated name.
    let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
        .ok_or("nvapi64.dll has no nvapi_QueryInterface")?;
    // SAFETY: NVAPI's one export, which takes a function's number and
    // returns the function or null.
    let query: unsafe extern "C" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(query) };
    let find = |id: u32, name: &str| {
        // SAFETY: as above.
        let f = unsafe { query(id) };
        if f.is_null() { Err(format!("NVAPI has no {name}")) } else { Ok(f) }
    };
    // SAFETY: each is NVAPI's function of that number, with its signature
    // from NVAPI's header.
    let (initialize, set_sleep_mode, sleep, marker) = unsafe {
        (
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(find(INITIALIZE, "NvAPI_Initialize")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32>(find(
                SET_SLEEP_MODE,
                "NvAPI_D3D_SetSleepMode",
            )?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> i32>(find(SLEEP, "NvAPI_D3D_Sleep")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32>(find(
                SET_LATENCY_MARKER,
                "NvAPI_D3D_SetLatencyMarker",
            )?),
        )
    };
    // SAFETY: NVAPI's initialisation, which takes nothing.
    let status = unsafe { initialize() };
    if status != 0 {
        return Err(format!("NvAPI_Initialize: status {status}"));
    }
    let get_latency = find(GET_LATENCY, "NvAPI_D3D_GetLatency").ok().map(|f| {
        // SAFETY: find returned the non-null NVAPI entry with this header signature.
        unsafe { std::mem::transmute::<*mut c_void, GetLatency>(f) }
    });
    let band = band::Calls::find(&find);
    let sleep_status = find(rest::status::GET_SLEEP_STATUS, "NvAPI_D3D_GetSleepStatus").ok().map(|f| {
        // SAFETY: as for GetLatency.
        unsafe { std::mem::transmute::<*mut c_void, rest::status::Call>(f) }
    });
    let device = host.device.as_raw() as usize;
    Ok(Api { streamline: false, device, set_sleep_mode, sleep, marker, get_latency, band, sleep_status })
}

/// A frame's number (0: none, the frame goes without markers), and whether a
/// tick gave it.
type Frame = (u64, bool);

/// Frames whose token item the render thread has posted and the submit
/// thread has not run, oldest first, and the frame the submit thread is in.
#[derive(Default)]
struct Submitting {
    active: bool,
    /// Frames no tick built get a number too: Streamline's frame generation
    /// needs one on every present. Without it they get 0, so that the ticks'
    /// numbers have no gaps and none is passed by a present of such a frame.
    every_frame: bool,
    /// Highest number allocated, including any reserved for pending frames.
    last: u64,
    /// Last ID assigned to a submission or a present without an origin event.
    issued: u64,
    /// Reserved IDs above `issued` through this number belong to the submitter.
    runway_end: u64,
    // Token users reserve the mode, not the mutex, across driver calls.
    users: usize,
    tick: u64,
    flipped: u64,
    built: u64,
    posted: VecDeque<u64>,
    current: Option<Frame>,
    /// The number of the frame the submit thread began whose submission has
    /// not started yet ([`submit_started`]); 0: none.
    unstarted: u64,
    /// The number of the frame whose `SubmitStart` has been claimed and is
    /// still being delivered outside the frame lock; 0: none. Competing
    /// submitters wait on [`State::start_done`] until delivery finishes so no
    /// queue execution or `SubmitEnd` can overtake `SubmitStart`.
    starting: u64,
    #[cfg(test)]
    waiters: usize,
    presenting: u64,
    /// Monotonic generation incremented each time `give()` applies a mode to
    /// the driver; outlives `reset()` so stale CPU-pause verdicts cannot apply
    /// across mode changes.
    mode_generation: u64,
    /// Highest frame number issued before the current `mode_generation`.
    mode_since_frame: u64,
    /// Highest frame number that has entered `PresentStart`.
    last_presented_frame: u64,
    /// True while `XIAOHU_REFLEX_CPU_PAUSE` has paused the driver's low-latency
    /// sleep mode (`low_latency=0, boost=0`, keeping `use_markers=1`).
    cpu_paused: bool,
    /// True while a restore to native low-latency mode was deferred (token
    /// held) or refused and must be retried at the next safe point.
    restore_pending: bool,
    /// True while `sync_cpu_pause` is calling `NvAPI_D3D_SetSleepMode`; keeps
    /// `Token::tick` / `Token::acquire` out of `Sleep` and `Present` until done.
    syncing_pause: bool,
}

/// The render thread ends a frame only when the submit thread has made the
/// present before last (one present is in flight), so more posted frames
/// than this are of items that did not come to the origin event.
const POSTED: usize = 4;

struct State {
    frames: Mutex<Submitting>,
    start_done: Condvar,
}

impl State {
    const fn new(frames: Submitting) -> Self {
        Self { frames: Mutex::new(frames), start_done: Condvar::new() }
    }

    fn default() -> Self {
        Self::new(Submitting::default())
    }

    fn lock(&self) -> MutexGuard<'_, Submitting> {
        self.frames.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    fn try_lock(&self) -> Result<MutexGuard<'_, Submitting>, std::sync::TryLockError<MutexGuard<'_, Submitting>>> {
        self.frames.try_lock()
    }

    fn wait_start<'a>(&self, guard: MutexGuard<'a, Submitting>) -> MutexGuard<'a, Submitting> {
        #[cfg(test)]
        {
            let mut guard = guard;
            guard.waiters += 1;
            let mut guard = self.start_done.wait(guard).unwrap_or_else(PoisonError::into_inner);
            guard.waiters -= 1;
            guard
        }
        #[cfg(not(test))]
        self.start_done.wait(guard).unwrap_or_else(PoisonError::into_inner)
    }

    /// Clears an in-flight start claim for `frame` and wakes competing
    /// submitters. Returns whether `frame` is still the active presentation.
    fn finish_start(&self, frame: u64) -> bool {
        let mut frames = self.lock();
        if frames.starting == frame {
            frames.starting = 0;
            self.start_done.notify_all();
        }
        frames.presenting == frame
    }

    fn reset(&self) -> Option<u64> {
        let mut frames = self.lock();
        let had_starting = frames.starting != 0;
        let last = frames.reset()?;
        if had_starting {
            self.start_done.notify_all();
        }
        Some(last)
    }
}

/// Clears [`Submitting::starting`] and notifies waiters once a claimed
/// `SubmitStart` callback returns or unwinds.
struct FinishStart<'a> {
    state: &'a State,
    frame: u64,
}

impl FinishStart<'_> {
    fn finish_presenting(mut self) -> bool {
        let frame = std::mem::take(&mut self.frame);
        self.state.finish_start(frame)
    }
}

impl Drop for FinishStart<'_> {
    fn drop(&mut self) {
        if self.frame != 0 {
            let _ = self.state.finish_start(self.frame);
        }
    }
}

static SUBMITTING: LazyLock<State> = LazyLock::new(State::default);

fn submitting() -> MutexGuard<'static, Submitting> {
    SUBMITTING.lock()
}

/// Read a token and exclude a mode reset in the same critical section.
/// Sleep and Present can overlap, including on different frames.
struct Token<'a> {
    state: &'a State,
    frame: u64,
}

impl<'a> Token<'a> {
    fn acquire(state: &'a State, select: impl FnOnce(&mut Submitting) -> u64) -> Option<Self> {
        let mut frames = state.lock();
        while frames.syncing_pause {
            frames = state.start_done.wait(frames).unwrap_or_else(PoisonError::into_inner);
        }
        let frame = select(&mut frames);
        if frame == 0 {
            return None;
        }
        frames.users += 1;
        Some(Self { state, frame })
    }

    /// The driver's sleep before a game tick (`sleep`, given the number if
    /// it takes one), then the tick's number. The mode is held from before
    /// the sleep until the token drops. The number is drawn behind the sleep,
    /// next to its first marker, except through Streamline, whose sleep takes
    /// it. None while the mode is off.
    fn tick(state: &'a State, sleep: impl FnOnce(u64)) -> Option<Self> {
        let mut token = {
            let mut frames = state.lock();
            while frames.syncing_pause {
                frames = state.start_done.wait(frames).unwrap_or_else(PoisonError::into_inner);
            }
            if !frames.active {
                return None;
            }
            frames.users += 1;
            let frame = if frames.every_frame { frames.begin_tick() } else { 0 };
            Self { state, frame }
        };
        sleep(token.frame);
        if token.frame == 0 {
            token.frame = state.lock().begin_tick();
        }
        Some(token)
    }
}

impl Drop for Token<'_> {
    fn drop(&mut self) {
        let retry = {
            let mut frames = self.state.lock();
            frames.users -= 1;
            frames.users == 0 && !frames.syncing_pause && frames.restore_pending
        };
        if retry && std::ptr::eq(self.state, &*SUBMITTING) {
            retry_pending_restore();
        }
    }
}

/// Since the last line: sleeps, their microseconds and the longest; presents
/// that carried a tick's number and those that carried their own (through
/// Streamline only: elsewhere such a present has none); built frames the
/// render thread did not begin and posted ones the submit thread did not;
/// calls NVAPI refused.
static SLEEPS: AtomicU64 = AtomicU64::new(0);
static SLEPT_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static OF_A_TICK: AtomicU64 = AtomicU64::new(0);
static OF_THEIR_OWN: AtomicU64 = AtomicU64::new(0);
static NOT_BEGUN: AtomicU64 = AtomicU64::new(0);
static NOT_RUN: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn mark(frame: u64, kind: Kind) {
    // A caller may have obtained the number just before a mode switch.
    // Recheck under the mode lock so it cannot change until the marker returns.
    let invalid_through = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if frame <= *invalid_through {
        return;
    }
    let Some(Ok(api)) = API.get() else { return };
    if matches!(kind, Kind::OutOfBandPresentStart | Kind::OutOfBandPresentEnd) {
        band::mark(api, frame, kind);
        return;
    }
    if api.streamline {
        if crate::slfg::pcl_marker(frame, kind as u32) != 0 {
            REFUSED.fetch_add(1, Relaxed);
        }
        return;
    }
    let mut marker = Marker { version: version::<Marker>(), frame, kind: kind as u32, reserved0: 0, reserved: [0; 56] };
    // SAFETY: the host device and a structure of the version it names.
    if unsafe { (api.marker)(api.device as *mut c_void, &mut marker) } != 0 {
        REFUSED.fetch_add(1, Relaxed);
    }
}

fn min_queue_requested(read: impl FnOnce(&str, &str) -> Option<bool>) -> bool {
    read("XIAOHU_REFLEX_MIN_QUEUE", "VICTORY_REFLEX_MIN_QUEUE").unwrap_or(false)
}

fn min_queue_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| min_queue_requested(xiaohu_core::switch::asked_either))
}

fn parse_sleep_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether [`tick_begin`] invokes the driver's pre-tick sleep (`XIAOHU_REFLEX_SLEEP`,
/// default `1`). Setting `XIAOHU_REFLEX_SLEEP=0` keeps Reflex initialized and all
/// Streamline PCL frame markers active (required by DLSS Frame Generation) while
/// allowing one queued frame ahead so copy-queue work can overlap with graphics
/// work instead of waiting behind the pre-tick sleep.
fn sleep_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_sleep_enabled(env_var("VICTORY_REFLEX_SLEEP", "XIAOHU_REFLEX_SLEEP").as_deref());
        if !on {
            tracing::info!(
                "Reflex: pre-tick CPU sleep disabled (XIAOHU_REFLEX_SLEEP=0); markers remain active (Streamline Reflex & PCL stay active for frame generation)"
            );
        }
        on
    })
}

#[derive(Clone, Copy)]
enum TickPacing {
    Native,
    CpuPause,
    Feed(Option<feed::Plan>),
}

/// Our own waits before a game tick, behind the driver's sleep of `slept` us: for
/// a frame rate limit, then for the card. (The hold takes the tick to begin where
/// it ends.) Back: how long they took, in microseconds.
fn before_tick(slept: u64) -> u64 {
    let limit = start::before_tick(slept);
    limit + hold::before_tick(slept)
}

/// The title's update thread is about to run a game tick: the driver's
/// sleep, then the simulation of a new frame begins.
pub fn tick_begin() {
    crate::hitch_more::title_thread(crate::hitch_more::Role::Update);
    apply_mode();
    let pacing = if feed::enabled() {
        TickPacing::Feed(feed::prepare())
    } else if crate::perf_flags::reflex_cpu_pause() {
        TickPacing::CpuPause
    } else {
        TickPacing::Native
    };
    let alone = start::ask_driver();
    if (!matches!(pacing, TickPacing::Native) || rest::on() || alone)
        && cpu_pause_needs_sync()
        && let Some(Ok(api)) = API.get()
        && !api.streamline
    {
        let _ = sync_cpu_pause(api);
    }
    // (The token holds the mode until the marker is out.)
    // (How long the driver slept and the hold held.)
    let waited = std::cell::Cell::new(None);
    let token = Token::tick(&SUBMITTING, |frame| {
        let slept = driver_sleep(frame, pacing);
        // Ahead of the simulation's start: the input is read behind it.
        waited.set(Some((slept, before_tick(slept))));
    });
    // Without Reflex (other cards, or turned off) all the same.
    let (slept, held) = waited.get().unwrap_or_else(|| (0, before_tick(0)));
    crate::late::mark(crate::hitch_more::Role::Update);
    let traced = if crate::tick_trace::on() {
        let now = crate::present_trace::qpc_now();
        crate::tick_trace::tick(now, slept, held);
        Some(now)
    } else {
        None
    };
    let Some(token) = token else { return };
    mark(token.frame, Kind::SimulationStart);
    if crate::present_trace::enabled() {
        note_tick(&TICKS, token.frame, traced.unwrap_or_else(crate::present_trace::qpc_now));
    }
}

/// When the newest ticks began, for the present trace: the number and the
/// clock (QPC). Far more than the frames that can be on their way.
type Ticks = [(AtomicU64, AtomicI64); 64];
static TICKS: Ticks = [const { (AtomicU64::new(0), AtomicI64::new(0)) }; 64];

fn note_tick(ticks: &Ticks, frame: u64, qpc: i64) {
    let (number, at) = &ticks[frame as usize % ticks.len()];
    number.store(0, Release);
    at.store(qpc, Release);
    number.store(frame, Release);
}

/// 0: no such tick, or not among the newest.
fn tick_at(ticks: &Ticks, frame: u64) -> i64 {
    let (number, at) = &ticks[frame as usize % ticks.len()];
    if frame != 0 && number.load(Acquire) == frame { at.load(Acquire) } else { 0 }
}

/// The driver's sleep, unless it is turned off; `frame`: the tick's number,
/// which Streamline's takes. Back: how long it took, in microseconds.
fn driver_sleep(frame: u64, pacing: TickPacing) -> u64 {
    if sleep_enabled() && let Some(Ok(api)) = API.get() {
        if matches!(pacing, TickPacing::CpuPause) && !api.streamline && PAUSE_SYNC.paused_live.load(Relaxed) {
            CPU_PAUSE_UNSLEPT.fetch_add(1, Relaxed);
            return 0;
        }
        let _zone = xiaohu_tracy::zone!("Reflex: the driver's sleep before the game tick");
        let _hitch = crate::hitch::Kind::ReflexSleep.enter();
        let before = Instant::now();
        let refused = if api.streamline {
            crate::slfg::reflex_sleep(frame) != 0
        } else {
            // SAFETY: the host device.
            unsafe { (api.sleep)(api.device as *mut c_void) != 0 }
        };
        if refused {
            REFUSED.fetch_add(1, Relaxed);
        }
        if let TickPacing::Feed(plan) = pacing && !api.streamline {
            feed::finish(plan, before, refused);
        }
        let us = before.elapsed().as_micros() as u64;
        slept(us);
        return us;
    }
    0
}

/// Counts a sleep before a game tick of `us` microseconds, for [`line`].
fn slept(us: u64) {
    SLEEPS.fetch_add(1, Relaxed);
    SLEPT_US.fetch_add(us, Relaxed);
    crate::loadwatch::reflex_slept(us);
    rest::slept(us);
    LONGEST_US.fetch_max(us, Relaxed);
}

/// The game tick [`tick_begin`] opened has returned.
pub fn tick_end() {
    crate::tick_trace::tick_ended();
    apply_mode();
    let frame = std::mem::take(&mut submitting().tick);
    if frame != 0 {
        if crate::perf_flags::reflex_harden() {
            HARDEN_SIM_END_RETURN.fetch_add(1, Relaxed);
        }
        mark(frame, Kind::SimulationEnd);
    }
}

/// The update thread flips the frame heaps: the tick it is in has a frame
/// for the render thread. Outside a tick (the title's start and end) and at
/// a tick's second flip, nothing.
pub fn frame_built() {
    crate::framewarp::on_frame_built();
    hold::frame_built();
    let harden = crate::perf_flags::reflex_harden();
    let end_sim = {
        let mut frames = submitting();
        let frame = frames.tick;
        if frame == 0 || frames.flipped == frame {
            return;
        }
        frames.flipped = frame;
        if std::mem::replace(&mut frames.built, frame) != 0 {
            NOT_BEGUN.fetch_add(1, Relaxed);
        }
        if harden {
            frames.tick = 0;
            Some(frame)
        } else {
            None
        }
    };
    if let Some(frame) = end_sim {
        HARDEN_SIM_END_FLIP.fetch_add(1, Relaxed);
        mark(frame, Kind::SimulationEnd);
    }
}

/// The render thread posts a frame's token item, with the token the frame's
/// record has: 0 for a new frame, whose item the submit thread runs as the
/// origin event. A record that has its token is shown again with no origin
/// event; its present takes a number of its own, or none
/// ([`Submitting::own_number`]).
pub fn frame_posted(token: u64) {
    crate::hitch_more::title_thread(crate::hitch_more::Role::Render);
    crate::late::mark(crate::hitch_more::Role::Render);
    crate::framewarp::on_frame_posted(token);
    hold::frame_posted(token);
    start::frame_posted(token);
    if token != 0 {
        crate::frame::REPEATED.fetch_add(1, Relaxed);
    }
    let mut submitting = submitting();
    let built = std::mem::take(&mut submitting.built);
    if token != 0 {
        NOT_BEGUN.fetch_add(u64::from(built != 0), Relaxed);
        return;
    }
    if !submitting.active {
        return;
    }
    submitting.post(built);
}

/// The title's submit thread begins a frame at the origin event: the oldest
/// posted one, or with none posted one of its own. Its submission starts
/// with its first work ([`submit_started`]).
pub(crate) fn submit_begin() {
    crate::framewarp::on_submit_begin();
    hold::submit_begin();
    start::submit_begin();
    apply_mode();
    submitting().begin_submission();
}

/// The frame the submit thread is in sends its first work to the card: the
/// start of its submission is marked. Called ahead of every submission that
/// may be the first, behind the waits for the card before it; only the first
/// call of a frame marks. Any thread, with the host's submission lock held or
/// not (order: that lock, then the frame lock, then the mode's).
pub(crate) fn submit_started() {
    hold::submit_started();
    start_submission(&SUBMITTING, &mark);
}

fn start_submission(state: &State, marker: &dyn Fn(u64, Kind)) {
    // The frame lock is let go before the marker takes `GIVING`. Retain the
    // pending start observed on entry so a waiter woken after a later origin
    // cannot steal the next frame's start.
    let frame = {
        let mut frames = state.lock();
        let wait_starting = frames.starting;
        let observed = frames.unstarted;
        loop {
            if frames.starting != 0
                && (frames.starting == wait_starting
                    || (observed != 0 && (frames.starting == observed || frames.unstarted == observed)))
            {
                frames = state.wait_start(frames);
                continue;
            }
            if observed != 0 && frames.unstarted == observed {
                frames.unstarted = 0;
                frames.starting = observed;
                break observed;
            }
            break 0;
        }
    };
    if frame != 0 {
        let _finish = FinishStart { state, frame };
        marker(frame, Kind::SubmitStart);
    }
}

impl Submitting {
    /// Keep an unticked item's place without letting it overtake a tick.
    fn post(&mut self, built: u64) {
        self.posted.push_back(built);
        if self.posted.len() > POSTED {
            self.posted.pop_front();
            NOT_RUN.fetch_add(1, Relaxed);
        }
    }

    /// The frame's number, 0 for one that goes without markers. A frame
    /// before it that sent nothing is dropped from `unstarted` unmarked.
    fn begin_submission(&mut self) -> u64 {
        if !self.active {
            return 0;
        }
        let tick = self.posted.pop_front().unwrap_or_default();
        let frame = if tick != 0 && (!self.every_frame || tick > self.issued) {
            self.issued = tick;
            (tick, true)
        } else {
            (self.own_number(), false)
        };
        self.current = Some(frame);
        self.unstarted = frame.0;
        frame.0
    }

    /// The number of the tick that begins now.
    fn begin_tick(&mut self) -> u64 {
        self.tick = self.number();
        self.tick
    }

    /// Streamline needs a fresh ID for a repeat, an unticked submission or
    /// a tick overtaken by either. Reserve enough consecutive IDs for the
    /// remaining queue, a waiting flip and a tick that can still flip. The
    /// next tick then keeps its own ID even if it starts before they drain.
    fn own_number(&mut self) -> u64 {
        if !self.every_frame {
            return 0;
        }
        if self.issued < self.runway_end {
            self.issued += 1;
        } else {
            self.issued = self.number();
            let updating = self.tick != 0 && self.tick != self.flipped;
            self.last += self.posted.len() as u64 + u64::from(self.built != 0) + u64::from(updating);
            self.runway_end = self.last;
        }
        self.issued
    }

    fn number(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn reset(&mut self) -> Option<u64> {
        if self.users != 0 || self.syncing_pause {
            return None;
        }
        // Never reuse a number, including after a refused mode change.
        *self = Self {
            last: self.last,
            mode_generation: self.mode_generation,
            mode_since_frame: self.mode_since_frame,
            last_presented_frame: self.last_presented_frame,
            #[cfg(test)]
            waiters: self.waiters,
            ..Self::default()
        };
        Some(self.last)
    }

    fn take_frame(&mut self) -> Frame {
        if !self.active {
            return (0, false);
        }
        let frame = self.current.take().unwrap_or_else(|| (self.own_number(), false));
        self.presenting = frame.0;
        frame
    }
}

/// How a host own-list submission (`Host::run_own`) marks the current frame's
/// submission: `Start` marks only submission start before preparation work
/// executes (leaving `SubmitEnd` to the later display list), while `Finish`
/// marks start if unstarted before execution and `SubmitEnd` after signalling.
/// Pacer lists pass `None` and emit no markers.
pub(crate) enum FrameWork<'a, 'frame> {
    Start(&'a Presentation<'frame>),
    Finish(&'a mut Presentation<'frame>),
}

impl<'a, 'frame> FrameWork<'a, 'frame> {
    pub(crate) fn start(&self) {
        match self {
            Self::Start(frame) => frame.start(),
            Self::Finish(frame) => frame.start(),
        }
    }

    pub(crate) fn into_finish(self) -> Option<&'a mut Presentation<'frame>> {
        match self {
            Self::Start(_) => None,
            Self::Finish(frame) => Some(frame),
        }
    }
}

/// The title frame reserved for composition, Streamline tags and one DXGI call.
pub(crate) struct Presentation<'a> {
    frame: u64,
    token: Option<Token<'a>>,
    state: &'a State,
    marker: &'a dyn Fn(u64, Kind),
    submitted: bool,
    /// The frame's present was left to another thread ([`handed`]): the
    /// submit thread may be in a later frame by the time it is made.
    handed: bool,
    /// Marked as out of band: one of several presents of its frame ([`band`]).
    out_of_band: bool,
}

impl<'a> Presentation<'a> {
    fn begin(state: &'a State, marker: &'a dyn Fn(u64, Kind)) -> Self {
        let (frame, ticked) = state.lock().take_frame();
        if frame != 0 {
            if ticked { &OF_A_TICK } else { &OF_THEIR_OWN }.fetch_add(1, Relaxed);
        }
        Self { frame, token: None, state, marker, submitted: false, handed: false, out_of_band: false }
    }

    /// The number to mark the frame's present with where another thread makes
    /// it, once this one has ended the submission; 0: none.
    pub(crate) fn number(&self) -> u64 {
        if self.submitted { self.frame } else { 0 }
    }

    /// When the frame's game tick began, as the present trace's clock has it;
    /// 0: not known, or no trace is written.
    pub(crate) fn tick_qpc(&self) -> i64 {
        tick_at(&TICKS, self.frame)
    }

    /// The present of frame `frame` ([`Presentation::number`]) alone.
    fn handed_on(state: &'a State, marker: &'a dyn Fn(u64, Kind), frame: u64) -> Option<Self> {
        (frame != 0).then_some(Self { frame, token: None, state, marker, submitted: true, handed: true, out_of_band: false })
    }

    #[cfg(test)]
    fn id(&self) -> u64 {
        if self.frame != 0 && self.state.lock().presenting == self.frame {
            self.frame
        } else {
            0
        }
    }

    /// Pins the mode from Streamline tagging through PresentEnd. A reset
    /// before tagging leaves both the tags and the markers without a token.
    pub(crate) fn pin(&mut self) -> u64 {
        if self.token.is_none() && self.frame != 0 {
            // (A number from before a change of the mode is turned away by
            // the marker itself.)
            self.token = Token::acquire(self.state, |frames| {
                if frames.presenting == self.frame || (self.handed && frames.active) { self.frame } else { 0 }
            });
        }
        self.token.as_ref().map_or(0, |token| token.frame)
    }

    /// Waits for any in-flight start claim to finish delivery, claims and
    /// delivers `SubmitStart` if this frame is still unstarted, and reports
    /// whether this presentation is still active.
    fn ensure_started(&self) -> bool {
        if self.frame == 0 {
            return false;
        }
        // Release the frame lock before `marker` takes `GIVING`.
        let claimed = {
            let mut state = self.state.lock();
            let wait_starting = state.starting;
            loop {
                if state.presenting != self.frame {
                    return false;
                }
                if state.starting != 0
                    && (state.starting == wait_starting
                        || state.starting == self.frame
                        || state.unstarted == self.frame)
                {
                    state = self.state.wait_start(state);
                    continue;
                }
                if state.unstarted == self.frame {
                    state.unstarted = 0;
                    state.starting = self.frame;
                    break true;
                }
                break false;
            }
        };
        if claimed {
            let finish = FinishStart { state: self.state, frame: self.frame };
            (self.marker)(self.frame, Kind::SubmitStart);
            return finish.finish_presenting();
        }
        true
    }

    /// Marks the frame's submission start before its own GPU work executes,
    /// waiting for any competing submitter's in-flight `SubmitStart` to finish
    /// delivery first.
    pub(crate) fn start(&self) {
        let _ = self.ensure_started();
    }

    /// Ends submission after the last composition list has been sent.
    pub(crate) fn submitted(&mut self) {
        // Order: Host::submitted (for a copy), then the frame lock. Release
        // the frame lock before mark takes GIVING and rechecks the number.
        if !self.submitted && self.ensure_started() {
            (self.marker)(self.frame, Kind::SubmitEnd);
        }
        self.submitted = true;
    }

    /// Brackets only the swap chain call, even on a failed HRESULT.
    pub(crate) fn present<R>(&mut self, call: impl FnOnce() -> R) -> R {
        if self.pin() == 0 {
            self.clear();
            return call();
        }
        let (start, end) = if self.out_of_band {
            (Kind::OutOfBandPresentStart, Kind::OutOfBandPresentEnd)
        } else {
            (Kind::PresentStart, Kind::PresentEnd)
        };
        let cpu_pause_on = !self.out_of_band && crate::perf_flags::reflex_cpu_pause();
        if cpu_pause_on {
            let mut frames = self.state.lock();
            frames.last_presented_frame = frames.last_presented_frame.max(self.frame);
        }
        (self.marker)(self.frame, start);
        let present_started = cpu_pause_on.then(Instant::now);
        let result = call();
        let present_us = present_started.map(|started| started.elapsed().as_micros() as u64);
        (self.marker)(self.frame, end);
        self.clear();
        if let Some(us) = present_us {
            on_frame_presented(us);
        }
        result
    }

    fn clear(&mut self) {
        if self.frame != 0 {
            let mut state = self.state.lock();
            if state.presenting == self.frame {
                state.presenting = 0;
            }
            if state.unstarted == self.frame {
                state.unstarted = 0;
            }
            self.frame = 0;
        }
        self.token = None;
    }
}

impl Drop for Presentation<'_> {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Reserves the submit thread's frame without ending its submission.
pub(crate) fn presentation() -> Presentation<'static> {
    crate::framewarp::on_present_begin();
    apply_mode();
    Presentation::begin(&SUBMITTING, &mark)
}

/// The present of frame `number` ([`Presentation::number`]) on a thread other
/// than the title's: frame generation's pacer shows the frame's own picture
/// after the title's present call has returned. None for 0.
pub(crate) fn handed(number: u64) -> Option<Presentation<'static>> {
    Presentation::handed_on(&SUBMITTING, &mark, number)
}

/// Mark a final list only after its signal succeeds, before registering the fence wait.
pub(crate) fn before_fence<T, E>(
    signal: Result<T, E>,
    reflex: Option<&mut Presentation<'_>>,
    register: impl FnOnce(T) -> Result<(), E>,
) -> Result<(), E> {
    let value = signal?;
    if let Some(frame) = reflex {
        frame.submitted();
    }
    register(value)
}

/// Catch-up and paced pictures have no frame of their own to mark.
pub(crate) fn present<R>(frame: Option<&mut Presentation<'_>>, call: impl FnOnce() -> R) -> R {
    match frame {
        Some(frame) => frame.present(call),
        None => call(),
    }
}

/// The timestamp prefix of NVAPI's FrameReport, in microseconds.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct FrameTiming {
    frame_id: u64,
    input: u64,
    sim: [u64; 2],
    submit: [u64; 2],
    present: [u64; 2],
    driver: [u64; 2],
    os_queue: [u64; 2],
    gpu: [u64; 2],
}

impl From<&crate::slfg::abi::ReflexReport> for FrameTiming {
    fn from(r: &crate::slfg::abi::ReflexReport) -> Self {
        Self {
            frame_id: r.frame_id,
            input: r.input_sample_time,
            sim: [r.sim_start_time, r.sim_end_time],
            submit: [r.render_submit_start_time, r.render_submit_end_time],
            present: [r.present_start_time, r.present_end_time],
            driver: [r.driver_start_time, r.driver_end_time],
            os_queue: [r.os_render_queue_start_time, r.os_render_queue_end_time],
            gpu: [r.gpu_render_start_time, r.gpu_render_end_time],
        }
    }
}

impl NvLatencyResult {
    fn new() -> Box<Self> {
        // SAFETY: this layout contains only integers. Allocate the whole
        // result directly on the heap even in a debug build.
        unsafe { Box::<Self>::new_zeroed().assume_init() }
    }

    fn reports(&mut self, query: impl FnOnce(&mut Self) -> i32) -> Option<Vec<FrameTiming>> {
        // SAFETY: exclusive access to an integer-only output buffer. Clear
        // stale rows and reserved fields before restoring the version word.
        unsafe { std::ptr::write_bytes(self, 0, 1) };
        self.version = version::<Self>();
        (query(self) == 0).then(|| self.frame_report.iter().map(|r| r.timing).collect())
    }
}

fn latency_reports(api: &Api) -> Option<Vec<FrameTiming>> {
    if api.streamline {
        return crate::slfg::reflex_latency_reports();
    }
    static BUFFER: LazyLock<Mutex<Box<NvLatencyResult>>> = LazyLock::new(|| Mutex::new(NvLatencyResult::new()));
    let get = api.get_latency?;
    BUFFER.try_lock().ok()?.reports(|result| {
        // SAFETY: the process-lifetime host device and exclusive v1 output
        // storage are valid for the duration of this synchronous call.
        unsafe { get(api.device as *mut c_void, result) }
    })
}

#[derive(Default)]
struct Stage {
    count: usize,
    sum_us: u128,
    max_us: u64,
}

impl Stage {
    // Each stage needs its own nonzero, strictly increasing timestamps.
    fn add(&mut self, [start, end]: [u64; 2]) -> bool {
        let us = end.saturating_sub(start);
        if start == 0 || us == 0 {
            return false;
        }
        self.count += 1;
        self.sum_us += u128::from(us);
        self.max_us = self.max_us.max(us);
        true
    }

    fn millis(&self) -> Option<(usize, f64, f64)> {
        (self.count != 0).then(|| {
            (self.count, self.sum_us as f64 / self.count as f64 / 1e3, self.max_us as f64 / 1e3)
        })
    }
}

#[derive(Default)]
struct Latency {
    frames: usize,
    sim: Stage,
    submit: Stage,
    driver_present: Stage,
    queue: Stage,
    gpu: Stage,
    total: Stage,
}

// The meter can miss frames between snapshots. Count only the new rows
// the driver actually returned, even if the ring wrapped or repeated a row.
fn latency(reports: &mut [FrameTiming], last_frame_id: &mut u64) -> Option<Latency> {
    reports.sort_unstable_by_key(|r| r.frame_id);
    let mut stats = Latency::default();
    for r in reports {
        if r.frame_id <= *last_frame_id {
            continue;
        }
        let mut valid = stats.sim.add(r.sim);
        valid |= stats.submit.add(r.submit);
        // One interval per frame: driver start to end when valid, otherwise
        // Present start to end. These intervals can overlap; never sum them.
        valid |= stats.driver_present.add(r.driver) || stats.driver_present.add(r.present);
        valid |= stats.queue.add(r.os_queue);
        valid |= stats.gpu.add(r.gpu);
        // gpuActiveRenderTimeUs is a duration excluding idle time. Only
        // gpuRenderEndTime is an endpoint on the input sample's clock.
        // No input marker is sent: the title reads the pads at the start of
        // the simulation, right behind the driver's sleep.
        let input = if r.input != 0 { r.input } else { r.sim[0] };
        valid |= stats.total.add([input, r.gpu[1]]);
        if valid {
            stats.frames += 1;
            *last_frame_id = r.frame_id;
        }
    }
    (stats.frames != 0).then_some(stats)
}

impl std::fmt::Display for Latency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "frames={}", self.frames)?;
        for (name, stage) in [
            ("sim", &self.sim),
            ("submit", &self.submit),
            ("driver_present", &self.driver_present),
            ("queue", &self.queue),
            ("gpu", &self.gpu),
            ("total", &self.total),
        ] {
            if let Some((count, avg, max)) = stage.millis() {
                write!(f, ", {name} n={count} avg={avg:.2} ms max={max:.2} ms")?;
            }
        }
        Ok(())
    }
}

/// Format a supplied snapshot with the meter's aggregation and frame cursor.
#[cfg(test)]
pub(crate) fn latency_line_for_test(reports: &mut [FrameTiming], last: &mut u64) -> Option<String> {
    latency(reports, last).map(|stats| stats.to_string())
}

fn latency_since_line() -> Option<(Latency, Option<String>)> {
    static LAST: Mutex<u64> = Mutex::new(0);
    let mut reports = latency_reports(API.get()?.as_ref().ok()?)?;
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    let slowest = slowest(&mut reports, *last);
    latency(&mut reports, &mut last).map(|stats| (stats, slowest))
}

/// Only a frame over this is told by itself (as in `crate::long_frames`).
const SLOW_US: u64 = 40_000;

/// Of the reports behind frame `last`, the one whose present ended longest
/// after that of the frame before, stage by stage beside the middle one of each
/// stage: which thread of the title was late. `None` if it was not over
/// [`SLOW_US`] and half over the middle one, or there are too few reports.
///
/// The reports are asked for once in 5 s for [`latency`] anyway and hold the
/// newest 64 frames, so a slow frame may lie before them.
fn slowest(reports: &mut [FrameTiming], last: u64) -> Option<String> {
    const STAGES: usize = 6;
    reports.sort_unstable_by_key(|r| r.frame_id);
    let us = |from: u64, to: u64| if from == 0 { 0 } else { to.saturating_sub(from) };
    let rows: Vec<(u64, [u64; STAGES])> = reports
        .windows(2)
        .filter(|w| w[0].frame_id > last && w[0].frame_id < w[1].frame_id && w[0].present[1] != 0 && w[1].present[1] != 0)
        .map(|w| {
            let r = &w[1];
            let stages = [
                us(w[0].present[1], r.present[1]),
                us(r.sim[0], r.sim[1]),
                us(r.sim[0], r.submit[0]),
                us(r.submit[0], r.submit[1]),
                us(r.present[0], r.present[1]),
                us(r.gpu[0], r.gpu[1]),
            ];
            (r.frame_id, stages)
        })
        .collect();
    if rows.len() < 16 {
        return None;
    }
    let &(frame, slow) = rows.iter().max_by_key(|(_, s)| s[0])?;
    let middle: [u64; STAGES] = std::array::from_fn(|i| {
        let mut all: Vec<u64> = rows.iter().map(|(_, s)| s[i]).collect();
        let at = all.len() / 2;
        *all.select_nth_unstable(at).1
    });
    if slow[0] <= SLOW_US || slow[0] * 2 < middle[0] * 3 {
        return None;
    }
    let ms = |i: usize| (slow[i] as f64 / 1e3, middle[i] as f64 / 1e3);
    let mut out = format!(
        "the slowest of {} frames, {frame}, came {:.1} ms behind the one before (the middle one {:.1})",
        rows.len(),
        ms(0).0,
        ms(0).1
    );
    for (i, name) in [
        (1, "its game tick took"),
        (2, "from the tick's start to its first submission"),
        (3, "from its first to its last submission"),
        (4, "its present"),
        (5, "from the card's start on it to the end"),
    ] {
        use std::fmt::Write as _;
        let _ = write!(out, ", {name} {:.1} ({:.1})", ms(i).0, ms(i).1);
    }
    Some(out)
}

/// The log's lines of what was counted since the last, while the mode is
/// on, right after the frame line (`crate::host`'s meter): the sleeps for a
/// release build too, indented as that line's continuation, where there
/// were any (none with `XIAOHU_REFLEX_SLEEP=0` or without a game tick).
/// New driver samples get a separate latency line even without sleeps.
pub(crate) fn line() {
    // Taken while the mode is off too: sleeps from before it went off are
    // not of the time since the last line once it is on again.
    let sleeps = SLEEPS.swap(0, Relaxed);
    let slept = SLEPT_US.swap(0, Relaxed);
    let longest = LONGEST_US.swap(0, Relaxed);
    if feed::enabled() {
        feed::line(slept, sleeps);
    }
    hold::line();
    start::line();
    if !submitting().active {
        return;
    }
    if sleeps != 0 {
        tracing::info!(
            "  Reflex: {} sleeps before a game tick since the last line, {:.1} ms on average, the longest {:.1} ms",
            sleeps,
            slept as f64 / 1e3 / sleeps as f64,
            longest as f64 / 1e3,
        );
    }
    if let Some((stats, slowest)) = latency_since_line() {
        tracing::info!("  Reflex latency: {stats}");
        if let Some(slowest) = slowest {
            tracing::info!("  Reflex: {slowest}");
        }
    }
    band::line();
    cpu_pause_line();
    reflex_harden_line();
    tracing::debug!(
        "Reflex since the last line: {} sleeps before a game tick, {:.1} ms on average, the longest {:.1} ms; presents with a tick's frame number {} and with one of their own {}; built frames the render thread did not begin {} and posted ones the submit thread did not {}; calls refused {}",
        sleeps,
        slept as f64 / 1e3 / sleeps.max(1) as f64,
        longest as f64 / 1e3,
        OF_A_TICK.swap(0, Relaxed),
        OF_THEIR_OWN.swap(0, Relaxed),
        NOT_BEGUN.swap(0, Relaxed),
        NOT_RUN.swap(0, Relaxed),
        REFUSED.swap(0, Relaxed),
    );
}

// ---------------------------------------------------------------------------
// Dynamic CPU-bound Reflex pause (`XIAOHU_REFLEX_CPU_PAUSE`, default OFF)
// ---------------------------------------------------------------------------

/// Rolling frame count for GPU-busy reads and `Present` mean duration.
const CPU_PAUSE_WINDOW: usize = 4;
/// Sustained GPU-busy window under `XIAOHU_REFLEX_HARDEN=1`.
const CPU_PAUSE_SHARE_FRAMES: usize = 16;
/// Consecutive `>=96%` readings required to exit a pause under `XIAOHU_REFLEX_HARDEN=1`.
const CPU_PAUSE_HARDEN_BUSY_STREAK: u32 = 4;
/// Initial calm frames required under `XIAOHU_REFLEX_HARDEN=1` (> `SHARE_FRAMES`).
const CPU_PAUSE_HARDEN_CALM_INITIAL: u32 = 32;
/// Backoff ceiling under `XIAOHU_REFLEX_HARDEN=1`.
const CPU_PAUSE_HARDEN_CALM_MAX: u32 = 128;
/// Net calm-minus-busy frames while sleeping that halve backoff under `XIAOHU_REFLEX_HARDEN=1`.
const CPU_PAUSE_HARDEN_EASE_FRAMES: u32 = 128;
/// GPU-busy reading that counts against backoff easing while sleeping.
const CPU_PAUSE_HARDEN_EASE_BUSY_PCT: u64 = 90;
/// Maximum frame lag allowed under `XIAOHU_REFLEX_HARDEN=1`.
const CPU_PAUSE_HARDEN_MAX_LAG: u64 = 32;
/// Consecutive calm CPU-bound frames required to enter a pause initially.
const CPU_PAUSE_CALM_INITIAL: u32 = 16;
/// Maximum calm-frame backoff after repeated short GPU-terminated stretches.
const CPU_PAUSE_CALM_MAX: u32 = 512;
/// Minimum pause stretch length before backoff resets to initial.
const CPU_PAUSE_SHORT_STRETCH: u32 = 240;
/// Maximum frame lag allowed between `last_presented_frame` and the newest
/// `GetLatency` report before treating the reading as stale.
const CPU_PAUSE_MAX_LAG: u64 = 8;
/// Hysteresis thresholds: `[enter_below, exit_at_or_above]`.
const CPU_PAUSE_GPU_BUSY_PCT: [u64; 2] = [88, 96];
const CPU_PAUSE_WAIT_US: [u64; 2] = [500, 2_000];
const CPU_PAUSE_PRESENT_US: [u64; 2] = [2_000, 5_000];

/// Per-frame wait/present measurements accumulated between presents.
#[derive(Clone, Copy, Default, Debug)]
struct FrameLoad {
    gpu_wait_us: u64,
    present_us: u64,
    paced_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BusySample {
    busy_pct: u64,
    newest_frame: u64,
}

impl BusySample {
    fn check_fresh_with_lag(self, presented: u64, max_lag: u64) -> Result<Self, UnreadReason> {
        if presented.saturating_sub(self.newest_frame) > max_lag {
            Err(UnreadReason::Stale)
        } else {
            Ok(self)
        }
    }

    fn check_fresh(self, presented: u64) -> Result<Self, UnreadReason> {
        self.check_fresh_with_lag(presented, CPU_PAUSE_MAX_LAG)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnreadReason {
    NotPolled,
    NoFunction,
    Refused(i32),
    TooFew,
    Disordered,
    Foreign,
    Untimed,
    Stale,
    Frozen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeepReason {
    Pacing = 0,
    Unread = 1,
    GpuBusy = 2,
    GpuWait = 3,
    Present = 4,
    Cap = 5,
}

impl KeepReason {
    const fn is_card_related(self) -> bool {
        !matches!(self, Self::Pacing | Self::Cap)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PauseTransition {
    Pause,
    Resume(KeepReason),
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct ModeStamp {
    active: bool,
    generation: u64,
    since_frame: u64,
    presented_frame: u64,
    last_issued: u64,
}

fn report_has_gpu_times(r: &NvFrameReport) -> bool {
    r.timing.gpu[0] != 0 && r.timing.gpu[1] > r.timing.gpu[0] && r.gpu_active_render_time_us != 0
}

/// Evaluates the newest `CPU_PAUSE_WINDOW` entries of `NvLatencyResult` into a
/// GPU-busy percentage (`0..=100`).
fn compute_gpu_busy(
    reports: &[NvFrameReport; crate::slfg::abi::REFLEX_FRAME_REPORT_COUNT],
    since_frame: u64,
    presented_frame: u64,
) -> Result<BusySample, UnreadReason> {
    let newest = &reports[reports.len() - CPU_PAUSE_WINDOW..];
    if newest.iter().any(|r| r.timing.frame_id <= since_frame) {
        return Err(UnreadReason::TooFew);
    }
    if newest.windows(2).any(|w| w[0].timing.frame_id >= w[1].timing.frame_id)
        || newest.iter().any(|r| r.timing.frame_id > presented_frame)
    {
        return Err(UnreadReason::Disordered);
    }
    let untimed = |r: &NvFrameReport| !report_has_gpu_times(r) || r.gpu_frame_time_us == 0;
    if newest.iter().any(untimed) {
        return Err(UnreadReason::Untimed);
    }
    let active_sum: u64 = newest.iter().map(|r| u64::from(r.gpu_active_render_time_us)).sum();
    let frame_sum: u64 = newest.iter().map(|r| u64::from(r.gpu_frame_time_us)).sum();
    let busy_pct = (active_sum * 100 / frame_sum).min(100);
    let newest_frame = newest[CPU_PAUSE_WINDOW - 1].timing.frame_id;
    BusySample { busy_pct, newest_frame }.check_fresh(presented_frame)
}

/// Hardened GPU-busy estimator (`XIAOHU_REFLEX_HARDEN=1`): averages over up to
/// [`CPU_PAUSE_SHARE_FRAMES`] (16) contiguous good reports and filters/credits
/// foreign overlay latency markers (`frame_id > last_issued`, e.g. RTSS).
fn compute_gpu_busy_hardened(
    reports: &[NvFrameReport; crate::slfg::abi::REFLEX_FRAME_REPORT_COUNT],
    since_frame: u64,
    presented_frame: u64,
    last_issued: u64,
) -> Result<BusySample, UnreadReason> {
    let issued_bound = last_issued.max(presented_frame);
    let mut own: Vec<&NvFrameReport> = Vec::with_capacity(reports.len());
    let mut foreign: Vec<&NvFrameReport> = Vec::new();
    for r in reports {
        if r.timing.frame_id > issued_bound {
            foreign.push(r);
        } else if r.timing.frame_id > since_frame && r.timing.frame_id <= presented_frame {
            own.push(r);
        }
    }
    let mixed = !foreign.is_empty();
    if mixed {
        HARDEN_FOREIGN_POLLS.fetch_add(1, Relaxed);
        static LOGGED_FOREIGN: std::sync::Once = std::sync::Once::new();
        LOGGED_FOREIGN.call_once(|| {
            let sample = foreign.last().map_or(0, |r| r.timing.frame_id);
            let timed_own = own.iter().filter(|r| report_has_gpu_times(r)).count();
            tracing::info!(
                foreign = foreign.len(),
                sample = %format_args!("{sample:#018x}"),
                own = own.len(),
                timed_own,
                "Reflex (XIAOHU_REFLEX_HARDEN): foreign overlay latency markers detected in driver reports"
            );
        });
    }
    if own.len() < CPU_PAUSE_WINDOW {
        return Err(if mixed { UnreadReason::Foreign } else { UnreadReason::TooFew });
    }
    let mut from = own.len() - CPU_PAUSE_WINDOW;
    let newest = &own[from..];
    if newest.windows(2).any(|w| w[0].timing.frame_id >= w[1].timing.frame_id) {
        return Err(UnreadReason::Disordered);
    }
    let timed = |r: &NvFrameReport| report_has_gpu_times(r) && (mixed || r.gpu_frame_time_us != 0);
    if newest.iter().any(|r| !timed(r))
        || (mixed && newest.windows(2).any(|w| w[0].timing.gpu[1] >= w[1].timing.gpu[1]))
    {
        return Err(if mixed { UnreadReason::Foreign } else { UnreadReason::Untimed });
    }
    let limit = CPU_PAUSE_SHARE_FRAMES + usize::from(mixed);
    while from > 0 && own.len() - from < limit {
        let older = own[from - 1];
        if older.timing.frame_id >= own[from].timing.frame_id
            || !timed(older)
            || (mixed && older.timing.gpu[1] >= own[from].timing.gpu[1])
        {
            break;
        }
        from -= 1;
    }
    let last = own[own.len() - 1];
    let counted = if mixed { &own[from + 1..] } else { &own[from..] };
    let span: u64 = if mixed {
        last.timing.gpu[1].saturating_sub(own[from].timing.gpu[1])
    } else {
        counted.iter().map(|r| u64::from(r.gpu_frame_time_us)).sum()
    };
    if span == 0 {
        return Err(if mixed { UnreadReason::Foreign } else { UnreadReason::Untimed });
    }
    let mut active_sum: u64 = counted.iter().map(|r| u64::from(r.gpu_active_render_time_us)).sum();
    if mixed {
        let anchor_end = own[from].timing.gpu[1];
        let last_end = last.timing.gpu[1];
        for r in &foreign {
            let end = r.timing.gpu[1];
            if report_has_gpu_times(r)
                && end > anchor_end
                && end <= last_end
                && counted.binary_search_by_key(&end, |g| g.timing.gpu[1]).is_err()
            {
                active_sum = active_sum.saturating_add(u64::from(r.gpu_active_render_time_us));
            }
        }
    }
    let busy_pct = (active_sum.saturating_mul(100) / span).min(100);
    BusySample {
        busy_pct,
        newest_frame: last.timing.frame_id,
    }
    .check_fresh_with_lag(presented_frame, CPU_PAUSE_HARDEN_MAX_LAG)
}

/// Hysteresis state machine deciding when to pause and resume driver Reflex
/// low-latency sleep mode during CPU-bound stretches.
struct CpuPauseDetector {
    presents: [u64; CPU_PAUSE_WINDOW],
    cursor: usize,
    calm: u32,
    need: u32,
    busy_streak: u32,
    eased: u32,
    hardened: bool,
    paused_frames: Option<u32>,
    kept: [u64; 6],
}

impl CpuPauseDetector {
    const fn new() -> Self {
        Self::new_for(false)
    }

    const fn new_for(hardened: bool) -> Self {
        Self {
            presents: [0; CPU_PAUSE_WINDOW],
            cursor: 0,
            calm: 0,
            need: if hardened {
                CPU_PAUSE_HARDEN_CALM_INITIAL
            } else {
                CPU_PAUSE_CALM_INITIAL
            },
            busy_streak: 0,
            eased: 0,
            hardened,
            paused_frames: None,
            kept: [0; 6],
        }
    }

    const fn calm_initial(&self) -> u32 {
        if self.hardened {
            CPU_PAUSE_HARDEN_CALM_INITIAL
        } else {
            CPU_PAUSE_CALM_INITIAL
        }
    }

    const fn calm_max(&self) -> u32 {
        if self.hardened {
            CPU_PAUSE_HARDEN_CALM_MAX
        } else {
            CPU_PAUSE_CALM_MAX
        }
    }

    fn mean_present_us(&self) -> u64 {
        self.presents.iter().sum::<u64>() / CPU_PAUSE_WINDOW as u64
    }

    fn keep_reason(&self, load: FrameLoad, busy_pct: Option<u64>, held: bool) -> Option<KeepReason> {
        if held {
            return Some(KeepReason::Pacing);
        }
        let Some(busy) = busy_pct else {
            return Some(KeepReason::Unread);
        };
        let level = usize::from(self.paused_frames.is_some());
        if busy >= CPU_PAUSE_GPU_BUSY_PCT[level] {
            Some(KeepReason::GpuBusy)
        } else if load.gpu_wait_us >= CPU_PAUSE_WAIT_US[level] {
            Some(KeepReason::GpuWait)
        } else if self.mean_present_us() >= CPU_PAUSE_PRESENT_US[level] {
            Some(KeepReason::Present)
        } else if load.paced_us >= CPU_PAUSE_WAIT_US[level] {
            Some(KeepReason::Cap)
        } else {
            None
        }
    }

    fn step(&mut self, load: FrameLoad, busy_pct: Option<u64>, held: bool) -> Option<PauseTransition> {
        self.presents[self.cursor] = load.present_us;
        self.cursor = (self.cursor + 1) % CPU_PAUSE_WINDOW;
        let reason = self.keep_reason(load, busy_pct, held);
        if let Some(why) = reason {
            self.kept[why as usize] += 1;
        }
        let Some(frames) = self.paused_frames else {
            self.busy_streak = 0;
            if reason.is_none() {
                if self.hardened && self.need > self.calm_initial() {
                    self.eased = self.eased.saturating_add(1);
                    if self.eased >= CPU_PAUSE_HARDEN_EASE_FRAMES {
                        self.need = (self.need / 2).max(self.calm_initial());
                        self.eased = 0;
                    }
                }
                self.calm += 1;
                if self.calm >= self.need {
                    self.calm = 0;
                    self.eased = 0;
                    self.paused_frames = Some(0);
                    return Some(PauseTransition::Pause);
                }
            } else {
                self.calm = 0;
                if self.hardened
                    && busy_pct.is_some_and(|b| b >= CPU_PAUSE_HARDEN_EASE_BUSY_PCT)
                {
                    self.eased = self.eased.saturating_sub(1);
                }
            }
            return None;
        };
        if self.hardened && reason == Some(KeepReason::GpuBusy) {
            self.busy_streak = self.busy_streak.saturating_add(1);
            if self.busy_streak < CPU_PAUSE_HARDEN_BUSY_STREAK {
                let next = frames.saturating_add(1);
                self.paused_frames = Some(next);
                return None;
            }
        } else {
            self.busy_streak = 0;
        }
        match reason {
            None => {
                let next = frames.saturating_add(1);
                self.paused_frames = Some(next);
                if next >= CPU_PAUSE_SHORT_STRETCH {
                    self.need = self.calm_initial();
                }
                None
            }
            Some(why) => {
                if why.is_card_related() && frames < CPU_PAUSE_SHORT_STRETCH {
                    self.need = (self.need * 2).min(self.calm_max());
                    self.eased = 0;
                }
                self.busy_streak = 0;
                self.paused_frames = None;
                Some(PauseTransition::Resume(why))
            }
        }
    }
}

struct CpuPauseWatch {
    generation: u64,
    since_frame: u64,
    detector: CpuPauseDetector,
    sample: Result<BusySample, UnreadReason>,
    last_seen_frame: u64,
    countdown: usize,
    readings: u64,
    usable: u64,
    busy_sum: u64,
    buffer: Option<Box<NvLatencyResult>>,
}

impl CpuPauseWatch {
    const fn new() -> Self {
        Self {
            generation: 0,
            since_frame: 0,
            detector: CpuPauseDetector::new(),
            sample: Err(UnreadReason::NotPolled),
            last_seen_frame: 0,
            countdown: 0,
            readings: 0,
            usable: 0,
            busy_sum: 0,
            buffer: None,
        }
    }

    fn reset(&mut self, generation: u64, since_frame: u64) {
        self.generation = generation;
        self.since_frame = self.since_frame.max(since_frame);
        self.detector = CpuPauseDetector::new_for(crate::perf_flags::reflex_harden());
        self.sample = Err(UnreadReason::NotPolled);
        self.last_seen_frame = 0;
        self.countdown = 0;
    }

    fn poll_nvapi(&mut self, api: &Api, presented_frame: u64, last_issued: u64) {
        let Some(get_latency) = api.get_latency else {
            self.sample = Err(UnreadReason::NoFunction);
            return;
        };
        let buf = self.buffer.get_or_insert_with(NvLatencyResult::new);
        // SAFETY: integer-only output struct; zero stale rows before setting version.
        unsafe { std::ptr::write_bytes(&mut **buf, 0, 1) };
        buf.version = version::<NvLatencyResult>();
        // SAFETY: process-lifetime device and exclusive v1 output storage.
        let status = unsafe { get_latency(api.device as *mut c_void, &mut **buf) };
        self.readings += 1;
        let hardened = self.detector.hardened;
        let next = if status == 0 {
            if hardened {
                HARDEN_SUSTAINED_READS.fetch_add(1, Relaxed);
                compute_gpu_busy_hardened(&buf.frame_report, self.since_frame, presented_frame, last_issued)
            } else {
                compute_gpu_busy(&buf.frame_report, self.since_frame, presented_frame)
            }
        } else {
            Err(UnreadReason::Refused(status))
        };
        match next {
            Ok(reading) => {
                if reading.newest_frame <= self.last_seen_frame && self.detector.paused_frames.is_none() {
                    self.sample = Err(UnreadReason::Frozen);
                } else {
                    self.last_seen_frame = self.last_seen_frame.max(reading.newest_frame);
                    self.usable += 1;
                    self.busy_sum += reading.busy_pct;
                    self.sample = Ok(reading);
                }
            }
            Err(err) => self.sample = Err(err),
        }
    }

    fn on_frame(
        &mut self,
        api: &Api,
        load: FrameLoad,
        held: bool,
        stamp_fn: impl Fn() -> ModeStamp,
    ) -> Option<PauseTransition> {
        let now = stamp_fn();
        if !now.active {
            self.reset(0, now.since_frame);
            return None;
        }
        if self.generation != now.generation {
            self.reset(now.generation, now.since_frame);
        }
        let due = self.countdown == 0;
        self.countdown = if due { CPU_PAUSE_WINDOW - 1 } else { self.countdown - 1 };
        if due {
            self.poll_nvapi(api, now.presented_frame, now.last_issued);
            let after = stamp_fn();
            if !after.active || self.generation != after.generation {
                self.reset(if after.active { after.generation } else { 0 }, after.since_frame);
                return None;
            }
        }
        let max_lag = if self.detector.hardened {
            CPU_PAUSE_HARDEN_MAX_LAG
        } else {
            CPU_PAUSE_MAX_LAG
        };
        self.sample = self.sample.and_then(|s| s.check_fresh_with_lag(now.presented_frame, max_lag));
        self.detector.step(load, self.sample.ok().map(|s| s.busy_pct), held)
    }
}

const RESUME_BACKOFF_BASE_US: u64 = 250_000;
const RESUME_BACKOFF_MAX_SHIFT: u32 = 5;

struct PauseSync {
    generation: AtomicU64,
    refused_gen: AtomicU64,
    paused_live: AtomicBool,
    restore_pending: AtomicBool,
    deferred: AtomicU64,
    resume_failed: AtomicU64,
    resume_failures: AtomicU32,
    resume_retry_at_us: AtomicU64,
    entered: AtomicU64,
    resumed: AtomicU64,
}

impl PauseSync {
    const fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            refused_gen: AtomicU64::new(0),
            paused_live: AtomicBool::new(false),
            restore_pending: AtomicBool::new(false),
            deferred: AtomicU64::new(0),
            resume_failed: AtomicU64::new(0),
            resume_failures: AtomicU32::new(0),
            resume_retry_at_us: AtomicU64::new(0),
            entered: AtomicU64::new(0),
            resumed: AtomicU64::new(0),
        }
    }

    fn clear_for_mode_change(&self) {
        self.paused_live.store(false, Relaxed);
        self.generation.store(0, Relaxed);
        self.refused_gen.store(0, Relaxed);
        self.restore_pending.store(false, Relaxed);
        self.resume_failures.store(0, Relaxed);
        self.resume_retry_at_us.store(0, Relaxed);
    }

    #[inline]
    fn resume_retry_ready(&self, now_us: u64) -> bool {
        let retry_at = self.resume_retry_at_us.load(Relaxed);
        retry_at == 0 || now_us >= retry_at
    }
}

static CPU_PAUSE_WATCH: Mutex<CpuPauseWatch> = Mutex::new(CpuPauseWatch::new());
static PAUSE_SYNC: PauseSync = PauseSync::new();
static FRAME_GPU_WAIT_US: AtomicU64 = AtomicU64::new(0);
static FRAME_PACED_US: AtomicU64 = AtomicU64::new(0);
static CPU_PAUSE_UNSLEPT: AtomicU64 = AtomicU64::new(0);
static CPU_PAUSE_LOGGED_ONCE: AtomicBool = AtomicBool::new(false);
static HARDEN_SIM_END_FLIP: AtomicU64 = AtomicU64::new(0);
static HARDEN_SIM_END_RETURN: AtomicU64 = AtomicU64::new(0);
static HARDEN_SUSTAINED_READS: AtomicU64 = AtomicU64::new(0);
static HARDEN_FOREIGN_POLLS: AtomicU64 = AtomicU64::new(0);
static HARDEN_LOGGED_ONCE: AtomicBool = AtomicBool::new(false);

/// Accumulates synchronous GPU wait microseconds for the current frame
/// (no-op unless `XIAOHU_REFLEX_CPU_PAUSE=1`).
pub(crate) fn note_gpu_wait_us(us: u64) {
    if us != 0 && crate::perf_flags::reflex_cpu_pause() {
        FRAME_GPU_WAIT_US.fetch_add(us, Relaxed);
    }
}

/// Accumulates FPS-cap pacing wait microseconds for the current frame
/// (no-op unless `XIAOHU_REFLEX_CPU_PAUSE=1`).
pub(crate) fn note_paced_us(us: u64) {
    if us != 0 && crate::perf_flags::reflex_cpu_pause() {
        FRAME_PACED_US.fetch_add(us, Relaxed);
    }
}

fn current_mode_stamp() -> ModeStamp {
    let frames = submitting();
    ModeStamp {
        active: frames.active,
        generation: frames.mode_generation,
        since_frame: frames.mode_since_frame,
        presented_frame: frames.last_presented_frame,
        last_issued: frames.last,
    }
}

/// Returns true when Reflex low-latency sleep must remain active and cannot be
/// paused (Frame Generation, unless the mode rests there ([`rest`]), Streamline,
/// hardware Reflex FPS limit, or markers-only / off modes).
fn cpu_pause_held(wanted: u8, interval_us: u32) -> bool {
    wanted == Mode::Off as u8
        || wanted == MARKERS_ONLY
        || interval_us != 0
        || !sleep_enabled()
        || crate::slfg::live()
        || (!rest::resting() && !start::driver_rests() && (crate::dlssfg::asked_count() != 0 || crate::dlssfg::generated_each() != 0))
}

fn paused_sleep_mode() -> SleepMode {
    SleepMode {
        version: version::<SleepMode>(),
        low_latency: 0,
        boost: 0,
        minimum_interval_us: 0,
        use_markers: 1,
        use_min_queue_time: 0,
        reserved: [0; 30],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncOutcome {
    Applied(bool),
    Deferred(bool),
    Refused(bool),
}

struct PauseSyncGuard<'a> {
    state: &'a State,
}

impl Drop for PauseSyncGuard<'_> {
    fn drop(&mut self) {
        let mut frames = self.state.lock();
        if frames.syncing_pause {
            frames.syncing_pause = false;
            self.state.start_done.notify_all();
        }
    }
}

impl State {
    /// Reserves exclusive access against `Token::tick` / `Token::acquire`
    /// while `NvAPI_D3D_SetSleepMode` runs. Returns `None` if a `Sleep` or
    /// `Present` token is currently in flight (`users != 0`).
    fn try_begin_pause_sync(&self) -> Option<PauseSyncGuard<'_>> {
        let mut frames = self.lock();
        if frames.users != 0 || frames.syncing_pause {
            return None;
        }
        frames.syncing_pause = true;
        Some(PauseSyncGuard { state: self })
    }
}

#[inline]
fn cpu_pause_needs_sync_for(live: bool, verdict: u64, refused_gen: u64, held: bool) -> bool {
    if !live && verdict == 0 {
        return false;
    }
    let want = verdict != 0 && verdict != refused_gen && !held;
    want != live
}

fn pause_held(wanted: u8, interval_us: u32) -> bool {
    cpu_pause_held(wanted, interval_us) || (feed::enabled() && feed::external_hold())
}

/// Lock-free pre-check for `tick_begin`: avoids taking `GIVING` and
/// `SUBMITTING` on steady frames when no pause/resume transition is pending.
#[inline]
fn cpu_pause_needs_sync() -> bool {
    let live = PAUSE_SYNC.paused_live.load(Relaxed);
    let verdict = PAUSE_SYNC.generation.load(Relaxed);
    let restore = PAUSE_SYNC.restore_pending.load(Relaxed);
    if !live && verdict == 0 && !restore {
        return false;
    }
    if live && !PAUSE_SYNC.resume_retry_ready(crate::host::now_us()) {
        return false;
    }
    let (wanted, interval_us) = wanted_effective();
    restore
        || cpu_pause_needs_sync_for(
            live,
            verdict,
            PAUSE_SYNC.refused_gen.load(Relaxed),
            pause_held(wanted, interval_us),
        )
}

#[allow(clippy::too_many_arguments)]
fn sync_pause_with(
    sync: &PauseSync,
    state: &State,
    giving: &Mutex<u64>,
    wanted: u8,
    interval_us: u32,
    held: bool,
    keep_boost: bool,
    min_queue: bool,
    now_us: u64,
    set_mode: impl FnOnce(&mut SleepMode) -> i32,
) -> SyncOutcome {
    // Lock order matches `give()`: giving -> state (never hold state across
    // the NVAPI driver call, and never wait for `users == 0` while holding
    // the mode lock).
    let _giving = giving.lock().unwrap_or_else(PoisonError::into_inner);
    let (want_paused, currently_paused, generation, verdict, _sync_guard) = {
        let mut frames = state.lock();
        if !frames.active {
            frames.cpu_paused = false;
            frames.restore_pending = false;
            sync.paused_live.store(false, Relaxed);
            sync.restore_pending.store(false, Relaxed);
            sync.resume_failures.store(0, Relaxed);
            sync.resume_retry_at_us.store(0, Relaxed);
            return SyncOutcome::Applied(true);
        }
        let currently_paused = frames.cpu_paused;
        let generation = frames.mode_generation;
        let verdict = sync.generation.load(Relaxed);
        if verdict != 0 && verdict != generation {
            let _ = sync.generation.compare_exchange(verdict, 0, Relaxed, Relaxed);
        }
        let refused_gen = sync.refused_gen.load(Relaxed);
        let want_paused = !held && generation != 0 && verdict == generation && refused_gen != generation;
        if want_paused == currently_paused {
            if !currently_paused {
                frames.restore_pending = false;
                sync.restore_pending.store(false, Relaxed);
                sync.resume_failures.store(0, Relaxed);
                sync.resume_retry_at_us.store(0, Relaxed);
            }
            sync.paused_live.store(currently_paused, Relaxed);
            return SyncOutcome::Applied(!currently_paused);
        }
        if !want_paused && currently_paused && !sync.resume_retry_ready(now_us) {
            frames.restore_pending = true;
            sync.restore_pending.store(true, Relaxed);
            sync.paused_live.store(true, Relaxed);
            return SyncOutcome::Deferred(false);
        }
        if frames.users != 0 || frames.syncing_pause {
            sync.deferred.fetch_add(1, Relaxed);
            if !want_paused && currently_paused {
                frames.restore_pending = true;
                sync.restore_pending.store(true, Relaxed);
            }
            sync.paused_live.store(currently_paused, Relaxed);
            return SyncOutcome::Deferred(!currently_paused);
        }
        frames.syncing_pause = true;
        (want_paused, currently_paused, generation, verdict, PauseSyncGuard { state })
    };
    let mut mode = if want_paused {
        let mut mode = paused_sleep_mode();
        if keep_boost {
            mode.boost = u8::from(wanted == Mode::Boost as u8);
        }
        mode
    } else {
        sleep_mode(wanted, false, interval_us, min_queue)
    };
    let status = set_mode(&mut mode);
    if status != 0 {
        REFUSED.fetch_add(1, Relaxed);
        if want_paused {
            // Driver refused markers-only pause (e.g. status -3): stop retrying
            // for this mode generation instead of hammering SetSleepMode every tick.
            sync.refused_gen.store(generation, Relaxed);
            let _ = sync.generation.compare_exchange(verdict, 0, Relaxed, Relaxed);
        } else if currently_paused {
            // Driver refused native restore: block re-pausing for this mode
            // generation, keep restore pending, surface the failure and back
            // off retries exponentially instead of hammering SetSleepMode.
            sync.refused_gen.store(generation, Relaxed);
            let _ = sync.generation.compare_exchange(verdict, 0, Relaxed, Relaxed);
            sync.resume_failed.fetch_add(1, Relaxed);
            let failures = sync.resume_failures.fetch_add(1, Relaxed).saturating_add(1);
            let shift = failures.saturating_sub(1).min(RESUME_BACKOFF_MAX_SHIFT);
            let delay = RESUME_BACKOFF_BASE_US << shift;
            sync.resume_retry_at_us.store(now_us.saturating_add(delay), Relaxed);
            if failures.is_power_of_two() {
                tracing::warn!(
                    status,
                    generation,
                    failures,
                    retry_ms = delay / 1_000,
                    "Reflex: NvAPI_D3D_SetSleepMode refused native low-latency restore"
                );
            }
            let mut frames = state.lock();
            if frames.active && frames.mode_generation == generation && frames.cpu_paused {
                frames.restore_pending = true;
                sync.restore_pending.store(true, Relaxed);
            }
        }
        sync.paused_live.store(currently_paused, Relaxed);
        return SyncOutcome::Refused(!currently_paused);
    }
    let mut frames = state.lock();
    let applied_sleeps = if frames.active && frames.mode_generation == generation {
        frames.cpu_paused = want_paused;
        frames.restore_pending = false;
        sync.restore_pending.store(false, Relaxed);
        sync.paused_live.store(want_paused, Relaxed);
        if want_paused {
            sync.entered.fetch_add(1, Relaxed);
        } else {
            sync.resume_failures.store(0, Relaxed);
            sync.resume_retry_at_us.store(0, Relaxed);
            sync.resumed.fetch_add(1, Relaxed);
        }
        !want_paused
    } else {
        let paused = frames.cpu_paused;
        sync.paused_live.store(paused, Relaxed);
        sync.restore_pending.store(frames.restore_pending, Relaxed);
        !paused
    };
    frames.syncing_pause = false;
    state.start_done.notify_all();
    SyncOutcome::Applied(applied_sleeps)
}

/// Synchronizes the NVIDIA driver's `SetSleepMode` with the current CPU-bound
/// pause verdict without resetting the active Reflex session or frame numbers,
/// excluding concurrent `NvAPI_D3D_Sleep` and DXGI `Present` calls.
fn sync_cpu_pause(api: &Api) -> SyncOutcome {
    if api.streamline {
        PAUSE_SYNC.paused_live.store(false, Relaxed);
        PAUSE_SYNC.restore_pending.store(false, Relaxed);
        return SyncOutcome::Applied(true);
    }
    let (wanted, interval_us) = wanted_effective();
    let held = pause_held(wanted, interval_us);
    sync_pause_with(
        &PAUSE_SYNC,
        &SUBMITTING,
        &GIVING,
        wanted,
        interval_us,
        held,
        feed::enabled() || rest::resting() || start::driver_rests(),
        min_queue_enabled(),
        crate::host::now_us(),
        |mode| {
            // SAFETY: process-lifetime device and v1 `SleepMode` structure;
            // `syncing_pause` guarantees `users == 0` and blocks `Token::tick` /
            // `Token::acquire` until drop.
            unsafe { (api.set_sleep_mode)(api.device as *mut c_void, mode) }
        },
    )
}

/// Retries a deferred or failed native low-latency restore at a safe point
/// (outside any `SUBMITTING` or `GIVING` lock, e.g. after `Token` release or
/// inside `apply_mode`).
fn retry_pending_restore() {
    if !PAUSE_SYNC.paused_live.load(Relaxed) && !PAUSE_SYNC.restore_pending.load(Relaxed) {
        return;
    }
    if let Some(Ok(api)) = API.get()
        && !api.streamline
    {
        let _ = sync_cpu_pause(api);
    }
}

fn ensure_native_low_latency_with(
    sync: &PauseSync,
    try_sync: impl FnOnce() -> SyncOutcome,
) -> bool {
    if !sync.paused_live.load(Relaxed) {
        return true;
    }
    sync.generation.store(0, Relaxed);
    matches!(try_sync(), SyncOutcome::Applied(true)) || !sync.paused_live.load(Relaxed)
}

/// Ensures native Reflex low-latency sleep mode has been restored before
/// activating frame generation. Returns `true` when low latency is active (or
/// not paused), and `false` if restoration was deferred or refused so the
/// caller waits before switching frame generation on.
pub(crate) fn ensure_native_low_latency() -> bool {
    if !PAUSE_SYNC.paused_live.load(Relaxed) {
        return true;
    }
    let Some(Ok(api)) = API.get() else {
        return !PAUSE_SYNC.paused_live.load(Relaxed);
    };
    if api.streamline {
        return true;
    }
    ensure_native_low_latency_with(&PAUSE_SYNC, || sync_cpu_pause(api))
}

fn on_frame_presented(present_us: u64) {
    let load = FrameLoad {
        gpu_wait_us: FRAME_GPU_WAIT_US.swap(0, Relaxed),
        present_us,
        paced_us: FRAME_PACED_US.swap(0, Relaxed),
    };
    let Some(Ok(api)) = API.get() else {
        return;
    };
    if api.streamline {
        PAUSE_SYNC.generation.store(0, Relaxed);
        PAUSE_SYNC.paused_live.store(false, Relaxed);
        PAUSE_SYNC.restore_pending.store(false, Relaxed);
        return;
    }
    let (wanted, interval_us) = wanted_effective();
    let held = pause_held(wanted, interval_us);
    let (transition, generation, sample, mean_present_us, need) = {
        let mut watch = CPU_PAUSE_WATCH.lock().unwrap_or_else(PoisonError::into_inner);
        let transition = watch.on_frame(api, load, held, current_mode_stamp);
        (
            transition,
            watch.generation,
            watch.sample,
            watch.detector.mean_present_us(),
            watch.detector.need,
        )
    };
    let Some(transition) = transition else {
        return;
    };
    if transition == PauseTransition::Pause && PAUSE_SYNC.refused_gen.load(Relaxed) == generation {
        return;
    }
    PAUSE_SYNC.generation.store(
        if transition == PauseTransition::Pause { generation } else { 0 },
        Relaxed,
    );
    match (transition, sync_cpu_pause(api)) {
        (PauseTransition::Pause, SyncOutcome::Applied(false)) => {
            tracing::debug!(
                ?sample,
                mean_present_us,
                "Reflex (XIAOHU_REFLEX_CPU_PAUSE): CPU-bound stretch started; low-latency sleep mode paused"
            );
        }
        (PauseTransition::Resume(why), SyncOutcome::Applied(true)) => {
            tracing::debug!(
                ?why,
                ?sample,
                mean_present_us,
                gpu_wait_us = load.gpu_wait_us,
                paced_us = load.paced_us,
                next_calm = need,
                "Reflex (XIAOHU_REFLEX_CPU_PAUSE): low-latency sleep mode resumed"
            );
        }
        (_, SyncOutcome::Deferred(sleeps)) => {
            tracing::debug!(
                ?transition,
                sleeps,
                "Reflex (XIAOHU_REFLEX_CPU_PAUSE): SetSleepMode deferred while Sleep/Present active; retrying next tick"
            );
        }
        (_, SyncOutcome::Refused(sleeps)) => {
            tracing::warn!(
                ?transition,
                sleeps,
                ?sample,
                "Reflex (XIAOHU_REFLEX_CPU_PAUSE): SetSleepMode transition refused"
            );
        }
        (_, SyncOutcome::Applied(sleeps)) => {
            tracing::debug!(
                ?transition,
                sleeps,
                "Reflex (XIAOHU_REFLEX_CPU_PAUSE): SetSleepMode state already superseded"
            );
        }
    }
}

fn cpu_pause_line() {
    if !crate::perf_flags::reflex_cpu_pause() {
        return;
    }
    let (readings, usable, avg_busy, kept, paused_now, need) = {
        let mut watch = CPU_PAUSE_WATCH.lock().unwrap_or_else(PoisonError::into_inner);
        let readings = std::mem::take(&mut watch.readings);
        let usable = std::mem::take(&mut watch.usable);
        let avg_busy = std::mem::take(&mut watch.busy_sum) / usable.max(1);
        let kept = std::mem::take(&mut watch.detector.kept);
        (readings, usable, avg_busy, kept, PAUSE_SYNC.paused_live.load(Relaxed), watch.detector.need)
    };
    let pauses = PAUSE_SYNC.entered.load(Relaxed);
    let resumes = PAUSE_SYNC.resumed.load(Relaxed);
    let unslept = CPU_PAUSE_UNSLEPT.load(Relaxed);
    if !CPU_PAUSE_LOGGED_ONCE.swap(true, Relaxed) {
        tracing::info!(
            paused_now,
            pauses,
            resumes,
            unslept_ticks = unslept,
            gpu_busy_pct = avg_busy,
            usable_readings = usable,
            readings,
            next_calm = need,
            kept_pacing = kept[0],
            kept_unread = kept[1],
            kept_gpu_busy = kept[2],
            kept_gpu_wait = kept[3],
            kept_present = kept[4],
            kept_cap = kept[5],
            "Reflex (XIAOHU_REFLEX_CPU_PAUSE): dynamic CPU-bound pause active (thresholds 88/96%)"
        );
    } else {
        tracing::debug!(
            paused_now,
            pauses,
            resumes,
            unslept_ticks = unslept,
            gpu_busy_pct = avg_busy,
            usable_readings = usable,
            readings,
            next_calm = need,
            "Reflex (XIAOHU_REFLEX_CPU_PAUSE): interval summary"
        );
    }
}

fn reflex_harden_line() {
    if !crate::perf_flags::reflex_harden() || HARDEN_LOGGED_ONCE.swap(true, Relaxed) {
        return;
    }
    tracing::info!(
        sim_end_at_flip = HARDEN_SIM_END_FLIP.load(Relaxed),
        sim_end_at_tick_return = HARDEN_SIM_END_RETURN.load(Relaxed),
        sustained_reads = HARDEN_SUSTAINED_READS.load(Relaxed),
        foreign_polls = HARDEN_FOREIGN_POLLS.load(Relaxed),
        cpu_pause_on = crate::perf_flags::reflex_cpu_pause(),
        "Reflex (XIAOHU_REFLEX_HARDEN): hardened sim-end and 16-frame GPU-share heuristics active"
    );
}
/// For tests of [`line`] through the frame meter (`crate::host`'s
/// `meter_tests`, under their lock: the mode and the counts are
/// process-wide).
#[cfg(test)]
pub(crate) mod testing {
    use super::{LONGEST_US, Relaxed, SLEEPS, SLEPT_US, submitting};

    /// Counts a private frame's submission end markers through cleanup.
    pub(crate) fn with_frame(run: impl FnOnce(&mut super::Presentation<'_>, &std::cell::Cell<usize>)) -> usize {
        let state = super::State::new(super::Submitting { active: true, every_frame: true, ..Default::default() });
        let ends = std::cell::Cell::new(0);
        let mark = |id, kind| {
            assert_eq!((id, kind), (1, super::Kind::SubmitEnd));
            ends.set(ends.get() + 1);
        };
        let mut frame = super::Presentation::begin(&state, &mark);
        run(&mut frame, &ends);
        drop(frame);
        assert_eq!(state.lock().presenting, 0);
        ends.get()
    }

    /// Runs `run` with an unstarted begun tick frame (ID 1) and invokes `on_mark`
    /// with `(frame_id, is_start)` for each submission marker emitted.
    pub(crate) fn with_unstarted_frame(
        on_mark: impl Fn(u64, bool),
        run: impl FnOnce(&mut super::Presentation<'_>),
    ) {
        let state = super::State::new(super::Submitting {
            active: true,
            posted: super::VecDeque::from([1]),
            last: 1,
            ..Default::default()
        });
        assert_eq!(state.lock().begin_submission(), 1);
        let mark = |id, kind| match kind {
            super::Kind::SubmitStart => on_mark(id, true),
            super::Kind::SubmitEnd => on_mark(id, false),
            other => panic!("unexpected marker in send_frame test: ({id}, {other:?})"),
        };
        let mut frame = super::Presentation::begin(&state, &mark);
        run(&mut frame);
        drop(frame);
        let locked = state.lock();
        assert_eq!((locked.presenting, locked.unstarted, locked.starting), (0, 0, 0));
    }

    /// Runs `run` with an unstarted begun tick frame (ID 1), a `Presentation`
    /// for `Host::send_frame`, and a `Sync` `submit_started` closure sharing the
    /// same state so two submitter threads can race through a gated callback.
    pub(crate) fn with_competing_submitter(
        on_mark: &(dyn Fn(u64, bool) + Sync),
        run: impl FnOnce(&mut super::Presentation<'_>, &(dyn Fn() + Sync)),
    ) {
        let state = super::State::new(super::Submitting {
            active: true,
            posted: super::VecDeque::from([1]),
            last: 1,
            ..Default::default()
        });
        assert_eq!(state.lock().begin_submission(), 1);
        let mark = |id, kind| {
            assert!(
                state.try_lock().is_ok(),
                "frame lock must not be held across a marker callback"
            );
            match kind {
                super::Kind::SubmitStart => on_mark(id, true),
                super::Kind::SubmitEnd => on_mark(id, false),
                other => panic!("unexpected marker in competing-submitter test: ({id}, {other:?})"),
            }
        };
        let other_start = || super::start_submission(&state, &mark);
        let mut frame = super::Presentation::begin(&state, &mark);
        run(&mut frame, &other_start);
        drop(frame);
        let locked = state.lock();
        assert_eq!((locked.presenting, locked.unstarted, locked.starting), (0, 0, 0));
    }

    /// The mode on, as if the driver had taken it, until dropped; then off
    /// with no sleeps counted.
    pub(crate) struct On;

    impl On {
        pub(crate) fn new() -> Self {
            submitting().active = true;
            On
        }
    }

    impl Drop for On {
        fn drop(&mut self) {
            submitting().active = false;
            for count in [&SLEEPS, &SLEPT_US, &LONGEST_US] {
                count.store(0, Relaxed);
            }
        }
    }

    /// A sleep before a game tick of `us` microseconds, counted as
    /// `tick_begin` counts the driver's.
    pub(crate) fn slept(us: u64) {
        super::slept(us);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn a_present_left_to_another_thread_is_marked_with_its_own_frame() {
        let state = State::new(Submitting { active: true, every_frame: true, ..Default::default() });
        let marks = RefCell::new(Vec::new());
        let mark = |frame: u64, kind: Kind| marks.borrow_mut().push((frame, kind));
        let mut first = Presentation::begin(&state, &mark);
        assert_eq!(first.number(), 0, "its submission has not ended");
        first.submitted();
        let number = first.number();
        assert_eq!(number, 1);
        drop(first);
        // The submit thread is in the next frame when the picture is shown.
        let next = Presentation::begin(&state, &mark);
        let mut late = Presentation::handed_on(&state, &mark, number).expect("a number");
        assert!(late.present(|| true));
        drop(late);
        assert_eq!(*marks.borrow(), [(1, Kind::SubmitEnd), (1, Kind::PresentStart), (1, Kind::PresentEnd)]);
        assert_eq!(state.lock().presenting, next.frame, "the frame in hand is left alone");
        assert_eq!(state.lock().users, 0);
        // No markers with the mode off, or without a number.
        state.lock().active = false;
        let mut off = Presentation::handed_on(&state, &mark, number).expect("a number");
        assert!(off.present(|| true));
        assert_eq!(marks.borrow().len(), 3);
        assert!(Presentation::handed_on(&state, &mark, 0).is_none());
    }

    #[test]
    fn a_ticks_beginning_is_found_by_its_number_while_it_is_new() {
        let ticks: Ticks = [const { (AtomicU64::new(0), AtomicI64::new(0)) }; 64];
        assert_eq!(tick_at(&ticks, 0), 0);
        assert_eq!(tick_at(&ticks, 7), 0);
        for frame in 1..=70 {
            note_tick(&ticks, frame, frame as i64 * 100);
        }
        assert_eq!(tick_at(&ticks, 70), 7_000);
        assert_eq!(tick_at(&ticks, 7), 700);
        assert_eq!(tick_at(&ticks, 6), 0, "a later tick has its place");
        assert_eq!(tick_at(&ticks, 0), 0, "no frame has the number 0");
    }

    #[test]
    fn reflex_boost_env_promotes_on_without_overriding_off() {
        assert!(parse_boost(Some("1")));
        assert!(parse_boost(Some("true")));
        assert!(parse_boost(Some("ON")));
        assert!(!parse_boost(Some("0")));
        assert!(!parse_boost(None));

        assert_eq!(effective_mode(Mode::On as u8, false, false), Mode::On as u8);
        assert_eq!(effective_mode(Mode::On as u8, true, false), Mode::Boost as u8);
        assert_eq!(effective_mode(Mode::On as u8, true, true), Mode::On as u8);
        assert_eq!(effective_mode(Mode::Boost as u8, false, true), Mode::Boost as u8);
        assert_eq!(effective_mode(Mode::Off as u8, true, true), Mode::Off as u8);
        assert_eq!(effective_mode(Mode::Off as u8, true, false), Mode::Off as u8);
    }

    #[test]
    fn reflex_fps_limit_scales_cleanly_across_1x_to_6x_mfg() {
        assert_eq!(parse_fps_limit(None), None);
        assert_eq!(parse_fps_limit(Some("0")), None);
        assert_eq!(parse_fps_limit(Some("1001")), None);
        assert_eq!(parse_fps_limit(Some("60")), Some(60));

        assert_eq!(frame_limit_interval_us(None, 0), 0);
        // 60 FPS displayed at 1x -> 16,666 us; at 2x (1 gen) -> 33,333 us; at 6x (5 gen) -> 100,000 us.
        assert_eq!(frame_limit_interval_us(Some(60), 0), 16_666);
        assert_eq!(frame_limit_interval_us(Some(60), 1), 33_333);
        assert_eq!(frame_limit_interval_us(Some(60), 5), 100_000);
    }

    #[test]
    fn the_frame_limit_goes_through_streamline_only_where_asked_for() {
        // Our own generators: 60 shown at 2x is one of the title's each 33.3 ms.
        assert_eq!(limit_us(Some(60), 1, None, || panic!("the switch is Streamline's")), 33_333);
        // Streamline: none unless asked for, whatever is shown.
        for shown in [1, 2, 4] {
            assert_eq!(limit_us(Some(60), 0, Some(shown), || false), 0);
        }
        // Asked for: by what is shown now. A menu, a load, a refused generator: 60, not 30 or 15.
        assert_eq!(limit_us(Some(60), 0, Some(2), || true), 33_333);
        assert_eq!(limit_us(Some(60), 0, Some(1), || true), 16_666);
        assert_eq!(limit_us(None, 0, Some(2), || panic!("no limit was set")), 0);
    }

    #[test]
    fn nvapi_latency_v1_resets_previous_results_and_ignores_failed_queries() {
        assert_eq!(size_of::<NvLatencyResult>(), 15_400);
        assert_eq!(offset_of!(NvLatencyResult, frame_report), 8);
        assert_eq!(offset_of!(NvLatencyResult, reserved), 15_368);
        assert_eq!(size_of::<NvFrameReport>(), 240);
        assert_eq!(offset_of!(NvFrameReport, gpu_active_render_time_us), 112);
        let mut result = NvLatencyResult::new();
        let rejected = result.reports(|out| {
            assert_eq!(out.version, 0x0001_3c28);
            out.frame_report[63].timing.frame_id = 90;
            out.frame_report[63].timing.gpu = [1_000, 1_500];
            out.reserved.fill(255);
            -1
        });
        assert!(rejected.is_none());
        let mut reports = result.reports(|out| {
            assert_eq!(out.frame_report[63].timing.frame_id, 0);
            assert_eq!(out.reserved, [0; 32]);
            out.frame_report[0].timing.frame_id = 91;
            out.frame_report[0].timing.gpu = [3_000, 4_250];
            0
        }).unwrap();
        let mut last = 0;
        let summary = latency(&mut reports, &mut last).unwrap();
        assert_eq!(last, 91);
        assert_eq!(summary.gpu.millis(), Some((1, 1.25, 1.25)));
    }

    fn nvapi_reports(rows: &[FrameTiming]) -> Vec<FrameTiming> {
        NvLatencyResult::new().reports(|out| {
            for (report, row) in out.frame_report.iter_mut().zip(rows) {
                report.timing = *row;
            }
            0
        }).expect("successful NVAPI query")
    }

    fn streamline_reports(rows: &[FrameTiming]) -> Vec<FrameTiming> {
        rows.iter().map(|row| FrameTiming::from(&crate::slfg::abi::ReflexReport {
            frame_id: row.frame_id,
            os_render_queue_start_time: row.os_queue[0],
            os_render_queue_end_time: row.os_queue[1],
            gpu_render_start_time: row.gpu[0],
            gpu_render_end_time: row.gpu[1],
            ..Default::default()
        })).collect()
    }

    fn check_queue_only(convert: fn(&[FrameTiming]) -> Vec<FrameTiming>) {
        let mut last = 0;
        let mut invalid = convert(&[[0, 7_500], [5_000, 5_000], [7_500, 5_000]].map(|os_queue| {
            FrameTiming { frame_id: 1, os_queue, ..Default::default() }
        }));
        assert!(latency_line_for_test(&mut invalid, &mut last).is_none());
        assert_eq!(last, 0);

        let frame = FrameTiming { frame_id: 1, os_queue: [5_000, 7_500], ..Default::default() };
        let mut reports = convert(&[frame, frame]);
        let line = latency_line_for_test(&mut reports, &mut last);
        assert_eq!(line.as_deref(), Some("frames=1, queue n=1 avg=2.50 ms max=2.50 ms"));
        assert_eq!(last, 1);
        assert!(latency_line_for_test(&mut reports, &mut last).is_none());
    }

    fn check_mixed_queue(convert: fn(&[FrameTiming]) -> Vec<FrameTiming>) {
        let frame = |frame_id, os_queue| FrameTiming {
            frame_id,
            os_queue,
            gpu: [8_000, 9_000],
            ..Default::default()
        };
        let mut reports = convert(&[frame(1, [5_000, 7_500]), frame(2, [6_000, 7_500]), frame(3, [0, 7_500])]);
        let mut last = 0;
        let line = latency_line_for_test(&mut reports, &mut last);
        assert_eq!(
            line.as_deref(),
            Some("frames=3, queue n=2 avg=2.00 ms max=2.50 ms, gpu n=3 avg=1.00 ms max=1.00 ms")
        );
        assert_eq!(last, 3);
    }

    #[test]
    fn nvapi_queue_only() {
        check_queue_only(nvapi_reports);
    }

    #[test]
    fn streamline_queue_only() {
        check_queue_only(streamline_reports);
    }

    #[test]
    fn nvapi_mixed_queue() {
        check_mixed_queue(nvapi_reports);
    }

    #[test]
    fn streamline_mixed_queue() {
        check_mixed_queue(streamline_reports);
    }

    #[test]
    fn the_slowest_frame_is_told_stage_by_stage() {
        // A frame every 20 ms; number 30 ended 45 ms later than due, by its tick.
        let frame = |id: u64| {
            let (late, tick) = if id >= 30 { (45_000, if id == 30 { 60_000 } else { 15_000 }) } else { (0, 15_000) };
            let end = 1_000_000 + id * 20_000 + late;
            FrameTiming {
                frame_id: id,
                sim: [end - tick - 12_000, end - 12_000],
                submit: [end - 9_000, end - 1_500],
                present: [end - 1_000, end],
                gpu: [end - 8_000, end + 2_000],
                ..Default::default()
            }
        };
        let mut reports: Vec<_> = (1..=40).rev().map(frame).collect();
        let text = slowest(&mut reports, 0).expect("one is slow");
        assert_eq!(
            text,
            "the slowest of 39 frames, 30, came 65.0 ms behind the one before (the middle one 20.0), its game tick took \
             60.0 (15.0), from the tick's start to its first submission 63.0 (18.0), from its first to its last \
             submission 7.5 (7.5), its present 1.0 (1.0), from the card's start on it to the end 10.0 (10.0)"
        );
        assert_eq!(slowest(&mut reports, 30), None, "told with the line before");
        let mut even: Vec<_> = (1..=29).map(frame).collect();
        assert_eq!(slowest(&mut even, 0), None);
        assert_eq!(slowest(&mut [], 0), None);
        // Reports without presents (a repeat, a frame the driver lost) say nothing.
        let mut bare = vec![FrameTiming { frame_id: 5, gpu: [1, 90_000], ..Default::default() }; 40];
        assert_eq!(slowest(&mut bare, 0), None);
    }

    #[test]
    fn latency_snapshots_count_only_new_frames_in_any_ring_order() {
        let frame = |id| FrameTiming {
            frame_id: id,
            gpu: [1_000, 2_000],
            ..Default::default()
        };
        let mut last = 0;
        let mut first: [_; 64] = std::array::from_fn(|i| frame(64 - i as u64));
        let mut next: [_; 64] = std::array::from_fn(|i| frame(33 + i as u64));
        next.rotate_right(12);
        assert_eq!(latency(&mut first, &mut last).unwrap().frames, 64);
        assert_eq!(last, 64);
        let summary = latency(&mut next, &mut last).unwrap();
        assert_eq!((summary.frames, last), (32, 96));
        assert_eq!(summary.gpu.millis(), Some((32, 1.0, 1.0)));
        assert!(latency(&mut next, &mut last).is_none());
        assert!(latency(&mut first, &mut last).is_none());
        assert_eq!(last, 96);
    }

    #[test]
    fn latency_uses_only_valid_pairs_and_each_stages_own_count() {
        let mut reports = [
            FrameTiming {
                frame_id: 7,
                input: 500,
                sim: [1_000, 2_500],
                submit: [3_000, 4_000],
                present: [5_000, 5_250],
                gpu: [6_000, 9_000],
                ..Default::default()
            },
            FrameTiming {
                frame_id: 8,
                input: 0,
                sim: [3_500, 7_000],
                submit: [0, u64::MAX],
                driver: [8_000, 8_750],
                gpu: [9_000, 10_000],
                ..Default::default()
            },
            FrameTiming {
                frame_id: 9,
                input: u64::MAX,
                sim: [1, 1],
                submit: [4, 3],
                present: [5, 0],
                gpu: [10, 9],
                ..Default::default()
            },
        ];
        let mut last = 0;
        let summary = latency(&mut reports, &mut last).unwrap();
        assert_eq!((summary.frames, last), (2, 8));
        assert_eq!(summary.sim.millis(), Some((2, 2.5, 3.5)));
        assert_eq!(summary.submit.millis(), Some((1, 1.0, 1.0)));
        assert_eq!(summary.driver_present.millis(), Some((2, 0.5, 0.75)));
        assert_eq!(summary.gpu.millis(), Some((2, 2.0, 3.0)));
        // The second has no input sample: from its simulation's start.
        assert_eq!(summary.total.millis(), Some((2, 7.5, 8.5)));
        assert!(latency(&mut reports, &mut last).is_none());
    }

    #[test]
    fn latency_line_needs_a_valid_new_sample() {
        let mut last = 0;
        let mut reports = [FrameTiming::default(); 64];
        reports[1].frame_id = 1;
        reports[2].gpu = [1, 21];
        assert!(latency(&mut reports, &mut last).is_none());
        assert_eq!(last, 0);
        let completed = FrameTiming { frame_id: 1, gpu: [1, 21], ..Default::default() };
        let mut reports = [completed, completed];
        let summary = latency(&mut reports, &mut last).unwrap();
        assert_eq!(summary.frames, 1);
        assert_eq!(summary.gpu.millis(), Some((1, 0.02, 0.02)));
        assert_eq!(summary.total.millis(), None);
        assert_eq!(summary.to_string(), "frames=1, gpu n=1 avg=0.02 ms max=0.02 ms");
        assert!(latency(&mut reports, &mut last).is_none());
    }

    #[test]
    fn streamline_latency_uses_timestamps_only_and_prefers_the_driver_pair() {
        let report = crate::slfg::abi::ReflexReport {
            frame_id: 5,
            input_sample_time: 1_000,
            sim_start_time: 2_000,
            sim_end_time: 3_000,
            render_submit_start_time: 3_000,
            render_submit_end_time: 5_000,
            present_start_time: 5_000,
            present_end_time: 5_125,
            driver_start_time: 6_000,
            driver_end_time: 9_000,
            gpu_render_start_time: 10_000,
            gpu_render_end_time: 14_000,
            gpu_active_render_time_us: 2_500,
            ..Default::default()
        };
        let mut last = 0;
        let stats = latency(&mut [FrameTiming::from(&report)], &mut last).unwrap();
        assert_eq!(last, 5);
        assert_eq!(stats.sim.millis(), Some((1, 1.0, 1.0)));
        assert_eq!(stats.submit.millis(), Some((1, 2.0, 2.0)));
        assert_eq!(stats.driver_present.millis(), Some((1, 3.0, 3.0)));
        assert_eq!(stats.gpu.millis(), Some((1, 4.0, 4.0)));
        assert_eq!(stats.total.millis(), Some((1, 13.0, 13.0)));
    }

    #[test]
    fn reflex_markers_bracket_present_after_submission_with_one_fg_token() {
        let state = State::new(Submitting {
            active: true,
            every_frame: true,
            last: 41,
            posted: VecDeque::from([41, 0]),
            ..Default::default()
        });
        assert_eq!(state.lock().begin_submission(), 41);
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));
        start_submission(&state, &mark);
        assert_eq!(events.take(), [(41, Kind::SubmitStart)]);
        let mut present = Presentation::begin(&state, &mark);
        assert!(events.borrow().is_empty(), "copy list still recording: {events:?}");
        present.submitted();
        assert_eq!(*events.borrow(), [(41, Kind::SubmitEnd)]);
        assert_eq!(present.pin(), 41, "Streamline needs the same token before Present");
        let result = present.present(|| {
            assert_eq!(*events.borrow(), [(41, Kind::SubmitEnd), (41, Kind::PresentStart)]);
            assert_eq!(state.lock().presenting, 41);
            -1
        });
        assert_eq!(result, -1);
        assert_eq!(present.id(), 0);
        assert_eq!(*events.borrow(), [(41, Kind::SubmitEnd), (41, Kind::PresentStart), (41, Kind::PresentEnd)]);
        assert_eq!(state.lock().begin_submission(), 42);
    }

    #[test]
    fn a_streamline_limit_update_keeps_the_frame_between_begin_and_pin() {
        let state = State::new(Submitting {
            active: true,
            every_frame: true,
            last: 42,
            current: Some((41, true)),
            posted: VecDeque::from([42]),
            ..Default::default()
        });
        let tick = Token::tick(&state, |_| {}).unwrap();
        assert!(state.try_begin_pause_sync().is_none());
        let mut present = Presentation::begin(&state, &|_, _| {});
        drop(tick);
        let guard = state.try_begin_pause_sync().unwrap();
        assert!(state.lock().syncing_pause);
        drop(guard);
        assert_eq!(present.pin(), 41);
        assert_eq!(state.lock().posted.front(), Some(&42));
    }

    #[test]
    fn reflex_mode_change_discards_posted_current_and_presenting_frames() {
        let state = State::new(Submitting {
            active: true,
            last: 46,
            tick: 46,
            flipped: 45,
            built: 45,
            posted: VecDeque::from([43, 0]),
            current: Some((41, true)),
            ..Default::default()
        });
        let old = Presentation::begin(&state, &|_, _| {});
        assert_eq!(old.id(), 41);
        {
            let mut frames = state.lock();
            frames.current = Some((42, false));
            assert_eq!(frames.reset(), Some(46));
            assert_eq!(frames.take_frame(), (0, false), "inactive frames have no token");
            frames.active = true;
            assert!(frames.posted.is_empty(), "old tokens survived Off -> On: {:?}", frames.posted);
            assert_eq!(frames.current, None);
            assert_eq!((frames.tick, frames.flipped, frames.built, frames.presenting), (0, 0, 0, 0));
            frames.every_frame = true;
            assert_eq!(frames.begin_submission(), 47, "first new submission must get a fresh number");
        }
        let fresh = Presentation::begin(&state, &|_, _| {});
        assert_eq!(old.id(), 0);
        drop(old);
        assert_eq!(fresh.id(), 47);
    }

    #[test]
    fn reflex_mode_reset_cannot_split_sleep_tags_and_present_from_their_tokens() {
        let state = State::new(Submitting { active: true, last: 61, current: Some((61, true)), ..Default::default() });
        let reset = || {
            std::thread::scope(|scope| {
                scope
                    .spawn(|| state.try_lock().expect("no frame mutex across a driver call").reset())
                    .join()
                    .unwrap()
            })
        };
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));
        let mut present = Presentation::begin(&state, &mark);
        present.submitted();
        let sleep = Token::tick(&state, |_| assert_eq!(reset(), None, "during the driver's sleep")).expect("active tick");
        assert_eq!(reset(), None, "between the sleep and the simulation's marker");
        assert_eq!(sleep.frame, 62);
        let tag = present.pin();
        drop(sleep);
        assert_eq!(reset(), None, "between reading the token and tagging");
        assert_eq!(tag, 61);
        present.present(|| {
            assert_eq!(reset(), None, "during DXGI Present");
        });
        assert_eq!(*events.borrow(), [(61, Kind::SubmitEnd), (tag, Kind::PresentStart), (tag, Kind::PresentEnd)]);
        state.lock().current = Some((62, true));
        let mut stale = Presentation::begin(&state, &mark);
        assert_eq!(reset(), Some(62), "reset must make progress after both calls");
        assert!(Token::tick(&state, |_| panic!("no sleep while the mode is off")).is_none());
        assert_eq!(stale.pin(), 0, "reset before tagging");
        assert_eq!(stale.present(|| 17), 17);
        assert_eq!(stale.frame, 0, "clear immediately, before Drop");
        assert_eq!(events.borrow().len(), 3);
    }

    #[test]
    fn reflex_submit_end_precedes_synchronous_fence_wait_only_on_success() {
        let state = State::new(Submitting { active: true, every_frame: true, ..Default::default() });
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));
        let mut present = Presentation::begin(&state, &mark);
        let failed = before_fence(Err("signal"), Some(&mut present), |()| panic!("wait after failed signal"));
        assert_eq!(failed, Err("signal"));
        assert!(events.borrow().is_empty());
        before_fence(
            Ok::<_, ()>(19),
            Some(&mut present),
            |value| {
                assert_eq!(value, 19);
                assert_eq!(*events.borrow(), [(1, Kind::SubmitEnd)], "before fence wait registration");
                Ok(())
            },
        )
        .unwrap();
        present.present(|| ());
        assert_eq!(*events.borrow(), [(1, Kind::SubmitEnd), (1, Kind::PresentStart), (1, Kind::PresentEnd)]);
    }

    #[test]
    fn reflex_manual_generation_skips_catch_up_and_keeps_fallback_token() {
        let state = State::new(Submitting { active: true, every_frame: true, last: 70, ..Default::default() });
        let events = RefCell::new(Vec::new());
        let mark = |id, kind| events.borrow_mut().push((id, kind));
        let mut frame = Presentation::begin(&state, &mark);
        before_fence(Ok::<_, ()>(()), None, |()| Ok(())).unwrap();
        present(None, || ());
        assert!(events.borrow().is_empty(), "previous picture consumed this frame: {events:?}");
        before_fence(Ok::<_, ()>(()), None, |()| Ok(())).unwrap();
        assert_eq!(frame.id(), 71);
        assert!(events.borrow().is_empty(), "generation is not the display list");
        before_fence(Ok::<_, ()>(()), Some(&mut frame), |()| {
            assert_eq!(*events.borrow(), [(71, Kind::SubmitEnd)], "before fence wait and the Present turn");
            Ok(())
        })
        .unwrap();
        present(Some(&mut frame), || {
            assert_eq!(*events.borrow(), [(71, Kind::SubmitEnd), (71, Kind::PresentStart)]);
        });
        present(None, || ());
        assert_eq!(*events.borrow(), [(71, Kind::SubmitEnd), (71, Kind::PresentStart), (71, Kind::PresentEnd)]);
        let fallback = Presentation::begin(&state, &mark);
        assert_eq!(fallback.id(), 72);
        drop(fallback);
        assert_eq!(events.borrow().len(), 3, "failed composition has no final signal");
        assert_eq!(state.lock().presenting, 0);
    }

    #[test]
    fn reflex_abort_after_generation_wait_has_no_submit_end() {
        let state = State::new(Submitting { active: true, every_frame: true, ..Default::default() });
        let events = RefCell::new(Vec::new());
        let mark = |id, kind| events.borrow_mut().push((id, kind));
        let mut frame = Presentation::begin(&state, &mark);
        assert_eq!(frame.id(), 1);
        before_fence(Ok::<_, ()>(()), None, |()| {
            assert!(events.borrow().is_empty(), "preparation wait");
            Ok(())
        })
        .unwrap();
        // GetBuffer can fail before the display list runs. A failed
        // signal for that list must leave the same cleanup to Drop.
        let failed = before_fence(Err("signal"), Some(&mut frame), |()| panic!("wait after failed signal"));
        assert_eq!(failed, Err("signal"));
        drop(frame);
        assert!(events.borrow().is_empty(), "aborted frame: {events:?}");
        assert_eq!(state.lock().presenting, 0);
        let mut next = Presentation::begin(&state, &mark);
        before_fence(Ok::<_, ()>(()), Some(&mut next), |()| Ok(())).unwrap();
        assert_eq!(*events.borrow(), [(2, Kind::SubmitEnd)]);
    }

    #[test]
    fn reflex_tickless_frames_take_a_number_only_where_every_frame_needs_one() {
        // Loading frames (no tick) between the frames of ticks: posted and
        // presented behind two ticks that have begun.
        let run = |every_frame: bool| {
            let mut frames = Submitting { active: true, every_frame, ..Default::default() };
            let mut ticks = vec![frames.begin_tick()];
            frames.post(0);
            frames.post(ticks[0]);
            ticks.push(frames.begin_tick());
            frames.post(0);
            frames.post(ticks[1]);
            ticks.push(frames.begin_tick());
            let mut presents = Vec::new();
            for _ in 0..4 {
                let begun = frames.begin_submission();
                let (number, ticked) = frames.take_frame();
                assert_eq!(number, begun, "the present is of the frame its item began");
                presents.push((number, ticked));
            }
            // Nothing posted, and a present with no origin event at all.
            frames.begin_submission();
            presents.push(frames.take_frame());
            presents.push(frames.take_frame());
            ticks.push(frames.begin_tick());
            (ticks, presents)
        };
        // NVAPI: none, at its place in the queue; the ticks' numbers have no
        // gap and the numbers that reach presents rise.
        assert_eq!(
            run(false),
            (vec![1, 2, 3, 4], vec![(0, false), (1, true), (0, false), (2, true), (0, false), (0, false)])
        );
        // Streamline: posting alone consumes no numbers. The loading frame
        // overtakes both posted ticks, so neither can keep its original ID.
        let (ticks, presents) = run(true);
        assert_eq!(&ticks[..3], &[1, 2, 3]);
        assert_eq!(presents, [(4, false), (5, false), (6, false), (7, false), (8, false), (9, false)]);
        assert!(ticks[3] > 9);
    }

    #[test]
    fn streamline_repeat_leaves_room_for_pending_frames_and_recovers_tick_ids() {
        let mut frames = Submitting { active: true, every_frame: true, ..Default::default() };
        let posted = frames.begin_tick();
        frames.post(posted);
        frames.built = frames.begin_tick();
        frames.flipped = frames.built;
        let updating = frames.begin_tick();

        // A repeat has no origin event. Start another tick before the
        // submitter catches up, so allocating one ID at a time would fail.
        assert_eq!(frames.take_frame(), (4, false));
        let built = std::mem::take(&mut frames.built);
        frames.post(built);
        frames.post(updating);
        let next = frames.begin_tick();
        frames.post(next);
        for id in 5..=7 {
            assert_eq!(frames.begin_submission(), id);
            assert_eq!(frames.take_frame(), (id, false));
        }
        assert_eq!(next, 8);
        assert_eq!(frames.begin_submission(), next);
        assert_eq!(frames.take_frame(), (next, true));
        let following = frames.begin_tick();
        frames.post(following);
        assert_eq!(following, next + 1);
        assert_eq!(frames.begin_submission(), following);
        assert_eq!(frames.take_frame(), (following, true));
    }

    #[test]
    fn reflex_tickless_presents_hide_no_ticks_latency_sample() {
        // The meter samples after every present: a loading frame's, then the
        // frame of a tick that had begun before the loading frame was posted.
        let mut frames = Submitting { active: true, ..Default::default() };
        let tick = frames.begin_tick();
        frames.post(0);
        frames.post(tick);
        let (mut reports, mut last, mut sampled) = (Vec::new(), 0, Vec::new());
        for _ in 0..2 {
            frames.begin_submission();
            let (frame_id, _) = frames.take_frame();
            // The driver reports the frames it was given markers for.
            if frame_id != 0 {
                reports.push(FrameTiming { frame_id, gpu: [1_000, 2_000], ..Default::default() });
            }
            sampled.push(latency(&mut reports, &mut last).map_or(0, |stats| stats.frames));
        }
        assert_eq!((sampled, last), (vec![0, 1], tick), "new frames per sample, and the meter's last frame");
    }

    #[test]
    fn reflex_a_frame_without_a_number_presents_without_markers() {
        let state = State::new(Submitting { active: true, last: 9, ..Default::default() });
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));
        state.lock().begin_submission();
        start_submission(&state, &mark);
        let mut present = Presentation::begin(&state, &mark);
        present.submitted();
        assert_eq!(present.pin(), 0);
        assert_eq!(present.present(|| 5), 5);
        drop(present);
        assert!(events.borrow().is_empty(), "marked: {events:?}");
        let frames = state.lock();
        assert_eq!((frames.last, frames.users, frames.presenting), (9, 0, 0));
    }

    #[test]
    fn reflex_a_tick_is_numbered_behind_nvapis_sleep_and_before_streamlines() {
        for every_frame in [false, true] {
            let state = State::new(Submitting { active: true, every_frame, last: 20, ..Default::default() });
            let token = Token::tick(&state, |frame| {
                let frames = state.try_lock().expect("no frame lock across the driver's sleep");
                let at_sleep = if every_frame { 21 } else { 0 };
                assert_eq!((frame, frames.tick, frames.users), (at_sleep, at_sleep, 1));
                assert_eq!(frames.last, if every_frame { 21 } else { 20 });
            })
            .expect("the mode is on");
            assert_eq!(token.frame, 21);
            assert_eq!(state.lock().tick, 21);
            drop(token);
            assert_eq!(state.lock().users, 0);
        }
    }

    #[test]
    fn reflex_submission_starts_once_a_frame_at_its_first_work() {
        let state = State::new(Submitting {
            active: true,
            last: 32,
            posted: VecDeque::from([31, 32]),
            ..Default::default()
        });
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));
        start_submission(&state, &mark);
        assert!(events.borrow().is_empty(), "no frame has begun");
        assert_eq!(state.lock().begin_submission(), 31);
        assert!(events.borrow().is_empty(), "the origin event alone starts no submission");
        for _ in 0..3 {
            start_submission(&state, &mark);
        }
        assert_eq!(events.take(), [(31, Kind::SubmitStart)]);
        let mut present = Presentation::begin(&state, &mark);
        present.submitted();
        present.present(|| ());
        start_submission(&state, &mark);
        assert_eq!(events.take(), [(31, Kind::SubmitEnd), (31, Kind::PresentStart), (31, Kind::PresentEnd)]);
        // A frame whose only work is its last list: the start comes before
        // the end, also with the frame already taken for its present.
        assert_eq!(state.lock().begin_submission(), 32);
        let mut present = Presentation::begin(&state, &mark);
        present.submitted();
        assert_eq!(events.take(), [(32, Kind::SubmitStart), (32, Kind::SubmitEnd)]);
    }

    #[test]
    fn reflex_abandoned_presentation_clears_only_its_own_unstarted_id() {
        for every_frame in [false, true] {
            let state = State::new(Submitting { active: true, every_frame, ..Default::default() });
            let events = RefCell::new(Vec::new());
            let mark = |frame, kind| events.borrow_mut().push((frame, kind));

            // Tick 1 is posted and begun, sends no title list, begins its
            // presentation, then drops before copying (e.g. failed GetBuffer).
            let tick = state.lock().begin_tick();
            state.lock().post(tick);
            assert_eq!(state.lock().begin_submission(), tick);
            let abandoned = Presentation::begin(&state, &mark);
            drop(abandoned);
            assert_eq!(state.lock().unstarted, 0);

            // A repeat with a nonzero token does not run submit_begin(): its
            // host copy must not emit a lone SubmitStart for tick 1.
            let mut repeat = Presentation::begin(&state, &mark);
            start_submission(&state, &mark);
            assert!(events.borrow().is_empty(), "abandoned start leaked into repeat (every_frame={every_frame}): {events:?}");
            repeat.submitted();
            if every_frame {
                assert_eq!(events.take(), [(2, Kind::SubmitEnd)]);
            } else {
                assert!(events.borrow().is_empty(), "tickless repeat marked: {events:?}");
            }
            drop(repeat);

            // Stale cleanup after a newer frame has already begun preserves
            // the newer frame's pending start ID.
            let first = state.lock().begin_tick();
            let second = state.lock().begin_tick();
            state.lock().post(first);
            state.lock().post(second);
            assert_eq!(state.lock().begin_submission(), first);
            let stale = Presentation::begin(&state, &mark);
            assert_eq!(state.lock().begin_submission(), second);
            drop(stale);
            assert_eq!(state.lock().unstarted, second);
            start_submission(&state, &mark);
            assert_eq!(events.take(), [(second, Kind::SubmitStart)]);
        }
    }

    #[test]
    fn reflex_frame_work_marks_preparation_before_execution_and_excludes_pacer() {
        let state = State::new(Submitting {
            active: true,
            last: 42,
            posted: VecDeque::from([41, 42]),
            ..Default::default()
        });
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));

        // Frame 41: no earlier title list; manual FG prep runs before display.
        assert_eq!(state.lock().begin_submission(), 41);
        let mut present = Presentation::begin(&state, &mark);
        let prep = FrameWork::Start(&present);
        prep.start();
        assert!(prep.into_finish().is_none(), "preparation does not end submission");
        assert_eq!(events.take(), [(41, Kind::SubmitStart)]);

        // Pacer list passes None and emits nothing.
        let pacer: Option<FrameWork<'_, '_>> = None;
        if let Some(work) = pacer.as_ref() {
            work.start();
        }
        assert!(events.borrow().is_empty());

        // Display list passes Finish: start is already spent, only SubmitEnd fires.
        let display = FrameWork::Finish(&mut present);
        display.start();
        display.into_finish().unwrap().submitted();
        assert_eq!(events.take(), [(41, Kind::SubmitEnd)]);

        // Frame 42: display list alone (no earlier work or prep) starts before
        // execution and ends after signal.
        assert_eq!(state.lock().begin_submission(), 42);
        let mut present = Presentation::begin(&state, &mark);
        let display = FrameWork::Finish(&mut present);
        display.start();
        assert_eq!(events.take(), [(42, Kind::SubmitStart)]);
        display.into_finish().unwrap().submitted();
        assert_eq!(events.take(), [(42, Kind::SubmitEnd)]);
    }

    #[test]
    fn reflex_competing_submitters_wait_for_in_flight_start_delivery() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        // Role 1: Presentation::start claims frame 1 and blocks in its marker
        // callback while start_submission competes; Role 2: reversed, and
        // Presentation::submitted must wait rather than emitting SubmitEnd early.
        for presentation_first in [true, false] {
            let state = State::new(Submitting {
                active: true,
                posted: VecDeque::from([1]),
                last: 1,
                ..Default::default()
            });
            assert_eq!(state.lock().begin_submission(), 1);
            let entered = (Mutex::new(false), Condvar::new());
            let release = (Mutex::new(false), Condvar::new());
            let second_done = AtomicBool::new(false);
            let log = Mutex::new(Vec::<&'static str>::new());
            let mark = |frame, kind| {
                assert_eq!(frame, 1);
                assert!(state.try_lock().is_ok(), "frame lock held across marker callback");
                match kind {
                    Kind::SubmitStart => {
                        *entered.0.lock().unwrap() = true;
                        entered.1.notify_all();
                        let mut ok = release.0.lock().unwrap();
                        while !*ok {
                            ok = release.1.wait(ok).unwrap();
                        }
                        assert!(
                            !second_done.load(Ordering::Acquire),
                            "competing submitter proceeded before SubmitStart delivered (presentation_first={presentation_first})"
                        );
                        log.lock().unwrap().push("start");
                    }
                    Kind::SubmitEnd => log.lock().unwrap().push("end"),
                    other => panic!("unexpected marker {other:?}"),
                }
            };
            let wait_entered = || {
                let mut g = entered.0.lock().unwrap();
                while !*g {
                    g = entered.1.wait(g).unwrap();
                }
            };
            let mut present = Presentation::begin(&state, &mark);
            std::thread::scope(|scope| {
                if presentation_first {
                    let second = scope.spawn(|| {
                        wait_entered();
                        start_submission(&state, &mark);
                        second_done.store(true, Ordering::Release);
                        log.lock().unwrap().push("second_exec");
                    });
                    let gate = scope.spawn(|| {
                        struct Release<'a>(&'a (Mutex<bool>, Condvar));
                        impl Drop for Release<'_> {
                            fn drop(&mut self) {
                                *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
                                self.0.1.notify_all();
                            }
                        }
                        let _release = Release(&release);
                        wait_entered();
                        std::thread::sleep(Duration::from_millis(25));
                        assert!(!second_done.load(Ordering::Acquire), "second submitter bypassed in-flight start");
                    });
                    present.start();
                    log.lock().unwrap().push("first_exec");
                    second.join().unwrap();
                    gate.join().unwrap();
                    present.submitted();
                } else {
                    let first = scope.spawn(|| {
                        start_submission(&state, &mark);
                        log.lock().unwrap().push("first_exec");
                    });
                    let gate = scope.spawn(|| {
                        struct Release<'a>(&'a (Mutex<bool>, Condvar));
                        impl Drop for Release<'_> {
                            fn drop(&mut self) {
                                *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
                                self.0.1.notify_all();
                            }
                        }
                        let _release = Release(&release);
                        wait_entered();
                        std::thread::sleep(Duration::from_millis(25));
                        assert!(!second_done.load(Ordering::Acquire), "presentation bypassed in-flight start");
                    });
                    wait_entered();
                    present.start();
                    second_done.store(true, Ordering::Release);
                    log.lock().unwrap().push("second_exec");
                    present.submitted();
                    first.join().unwrap();
                    gate.join().unwrap();
                }
            });
            drop(present);
            let locked = state.lock();
            assert_eq!((locked.presenting, locked.unstarted, locked.starting), (0, 0, 0));
            drop(locked);
            let events = log.into_inner().unwrap();
            assert_eq!(events.first().copied(), Some("start"), "SubmitStart must finish first: {events:?}");
            assert_eq!(events.iter().filter(|&&e| e == "start").count(), 1, "exactly one SubmitStart: {events:?}");
            assert_eq!(events.iter().filter(|&&e| e == "end").count(), 1, "exactly one SubmitEnd: {events:?}");
            let end_pos = events.iter().position(|&e| e == "end").unwrap();
            assert!(end_pos > 0 && events[..end_pos].contains(&"start"), "SubmitEnd preceded SubmitStart: {events:?}");
        }

        // Unwind safety: a panicking callback clears `starting` and wakes waiters.
        let state = State::new(Submitting { active: true, posted: VecDeque::from([1]), last: 1, ..Default::default() });
        assert_eq!(state.lock().begin_submission(), 1);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            start_submission(&state, &|_, _| panic!("simulated callback panic"));
        }));
        assert!(panicked.is_err());
        assert_eq!(state.lock().starting, 0);
        start_submission(&state, &|_, _| panic!("already consumed start must not re-fire"));
    }

    #[test]
    fn reflex_waiting_submitter_does_not_steal_next_frames_start() {
        use std::time::{Duration, Instant};

        let wait_flag = |(lock, cv): &(Mutex<bool>, Condvar), what: &str| {
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut flag = lock.lock().unwrap();
            while !*flag {
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "timed out waiting for {what}");
                flag = cv.wait_timeout(flag, left).unwrap().0;
            }
        };

        // Run both outcomes for frame N+1 (2): kept for its own first work, or
        // abandoned before submitting any work.
        for abandon_next in [false, true] {
            let state = State::new(Submitting {
                active: true,
                posted: VecDeque::from([1, 2]),
                last: 2,
                ..Default::default()
            });
            assert_eq!(state.lock().begin_submission(), 1);

            let entered = (Mutex::new(false), Condvar::new());
            let release = (Mutex::new(false), Condvar::new());
            let events = Mutex::new(Vec::<(u64, Kind)>::new());

            let mark = |frame: u64, kind: Kind| {
                assert!(state.try_lock().is_ok(), "frame lock held across marker callback");
                if frame == 1 && kind == Kind::SubmitStart {
                    *entered.0.lock().unwrap() = true;
                    entered.1.notify_all();
                    wait_flag(&release, "release of frame 1 SubmitStart");
                }
                events.lock().unwrap().push((frame, kind));
            };

            let present_1 = Presentation::begin(&state, &mark);
            std::thread::scope(|scope| {
                struct Release<'a>(&'a (Mutex<bool>, Condvar));
                impl Drop for Release<'_> {
                    fn drop(&mut self) {
                        *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
                        self.0.1.notify_all();
                    }
                }

                // Old submitter from frame 1 enters while `starting == 1` and
                // `unstarted == 0`, then parks in `State::wait_start` before
                // origin 2 arrives.
                let waiter = scope.spawn(|| {
                    wait_flag(&entered, "frame 1 SubmitStart entry");
                    start_submission(&state, &mark);
                });

                let coordinator = scope.spawn(|| {
                    let _release = Release(&release);
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while state.lock().waiters == 0 {
                        assert!(Instant::now() < deadline, "timed out waiting for old submitter to reach wait_start");
                        std::thread::yield_now();
                    }
                    // Install frame 2's origin while the waiter is confirmed
                    // parked in `wait_start`, so it wakes with `unstarted == 2`.
                    assert_eq!(state.lock().begin_submission(), 2);
                });

                present_1.start();
                waiter.join().unwrap();
                coordinator.join().unwrap();
            });
            drop(present_1);

            // Frame 1's waiting submitter must NOT have stolen frame 2's start.
            assert_eq!(
                *events.lock().unwrap(),
                [(1, Kind::SubmitStart)],
                "old waiter stole frame 2 start (abandon_next={abandon_next})"
            );
            assert_eq!(state.lock().unstarted, 2);

            if abandon_next {
                let abandoned = Presentation::begin(&state, &mark);
                drop(abandoned);
                assert_eq!(state.lock().unstarted, 0);
                start_submission(&state, &mark);
                assert_eq!(
                    *events.lock().unwrap(),
                    [(1, Kind::SubmitStart)],
                    "abandoned frame 2 must stay unmarked"
                );
            } else {
                let mut present_2 = Presentation::begin(&state, &mark);
                start_submission(&state, &mark);
                present_2.submitted();
                drop(present_2);
                assert_eq!(
                    *events.lock().unwrap(),
                    [(1, Kind::SubmitStart), (2, Kind::SubmitStart), (2, Kind::SubmitEnd)],
                    "frame 2 must keep its start for its own first work"
                );
            }
            let locked = state.lock();
            assert_eq!((locked.presenting, locked.unstarted, locked.starting), (0, 0, 0));
        }

        // A submitter that enters AFTER origin 2 (observing `unstarted == 2`
        // while `starting == 1`) waits for frame 1's delivery and then claims 2.
        let state = State::new(Submitting {
            active: true,
            posted: VecDeque::from([1, 2]),
            last: 2,
            ..Default::default()
        });
        assert_eq!(state.lock().begin_submission(), 1);
        let entered = (Mutex::new(false), Condvar::new());
        let release = (Mutex::new(false), Condvar::new());
        let events = Mutex::new(Vec::<(u64, Kind)>::new());
        let mark = |frame: u64, kind: Kind| {
            if frame == 1 && kind == Kind::SubmitStart {
                *entered.0.lock().unwrap() = true;
                entered.1.notify_all();
                wait_flag(&release, "release of frame 1 SubmitStart (frame 2 waiter)");
            }
            events.lock().unwrap().push((frame, kind));
        };
        let present_1 = Presentation::begin(&state, &mark);
        std::thread::scope(|scope| {
            let next_submitter = scope.spawn(|| {
                wait_flag(&entered, "frame 1 SubmitStart entry");
                assert_eq!(state.lock().begin_submission(), 2);
                std::thread::scope(|inner| {
                    let releaser = inner.spawn(|| {
                        struct Release<'a>(&'a (Mutex<bool>, Condvar));
                        impl Drop for Release<'_> {
                            fn drop(&mut self) {
                                *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
                                self.0.1.notify_all();
                            }
                        }
                        let _release = Release(&release);
                        let deadline = Instant::now() + Duration::from_secs(2);
                        while state.lock().waiters == 0 {
                            assert!(Instant::now() < deadline, "timed out waiting for frame 2 submitter to reach wait_start");
                            std::thread::yield_now();
                        }
                    });
                    start_submission(&state, &mark);
                    releaser.join().unwrap();
                });
            });
            present_1.start();
            next_submitter.join().unwrap();
        });
        drop(present_1);
        assert_eq!(*events.lock().unwrap(), [(1, Kind::SubmitStart), (2, Kind::SubmitStart)]);
        let locked = state.lock();
        assert_eq!((locked.presenting, locked.unstarted, locked.starting, locked.waiters), (0, 0, 0, 0));
    }

    #[test]
    fn reflex_reset_with_parked_waiters_wakes_all_cleanly() {
        use std::time::{Duration, Instant};

        const WAITERS: usize = 4;
        let state = State::new(Submitting {
            active: true,
            posted: VecDeque::from([1]),
            last: 1,
            ..Default::default()
        });
        assert_eq!(state.lock().begin_submission(), 1);
        let entered = (Mutex::new(false), Condvar::new());
        let release = (Mutex::new(false), Condvar::new());
        let wait_flag = |(lock, cv): &(Mutex<bool>, Condvar), what: &str| {
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut flag = lock.lock().unwrap();
            while !*flag {
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "timed out waiting for {what}");
                flag = cv.wait_timeout(flag, left).unwrap().0;
            }
        };
        let mark = |frame: u64, kind: Kind| {
            if frame == 1 && kind == Kind::SubmitStart {
                *entered.0.lock().unwrap() = true;
                entered.1.notify_all();
                wait_flag(&release, "release after reset");
            }
        };
        std::thread::scope(|scope| {
            struct Release<'a>(&'a (Mutex<bool>, Condvar));
            impl Drop for Release<'_> {
                fn drop(&mut self) {
                    *self.0.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
                    self.0.1.notify_all();
                }
            }
            let waiters: Vec<_> = (0..WAITERS)
                .map(|_| {
                    scope.spawn(|| {
                        wait_flag(&entered, "start entry");
                        start_submission(&state, &mark);
                    })
                })
                .collect();
            let resetter = scope.spawn(|| {
                let _release = Release(&release);
                let deadline = Instant::now() + Duration::from_secs(2);
                while state.lock().waiters < WAITERS {
                    assert!(Instant::now() < deadline, "timed out waiting for all waiters to park");
                    std::thread::yield_now();
                }
                assert_eq!(state.reset(), Some(1));
            });
            start_submission(&state, &mark);
            resetter.join().unwrap();
            for waiter in waiters {
                waiter.join().unwrap();
            }
        });
        let locked = state.lock();
        assert_eq!((locked.presenting, locked.unstarted, locked.starting, locked.waiters), (0, 0, 0, 0));
    }

    #[test]
    fn reflex_a_skipped_frame_and_a_mode_reset_leave_no_start_behind() {
        let state = State::new(Submitting {
            active: true,
            last: 53,
            posted: VecDeque::from([51, 52, 53]),
            ..Default::default()
        });
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));
        // Frame 51 sends nothing before the next begins.
        state.lock().begin_submission();
        state.lock().begin_submission();
        start_submission(&state, &mark);
        assert_eq!(events.take(), [(52, Kind::SubmitStart)]);
        // The mode changes while frame 53 waits for its first work.
        state.lock().begin_submission();
        assert_eq!(state.reset(), Some(53));
        start_submission(&state, &mark);
        assert!(events.borrow().is_empty(), "a start of the mode before: {events:?}");
        // The next tick's frame starts as any.
        {
            let mut frames = state.lock();
            frames.active = true;
            let tick = frames.begin_tick();
            frames.posted.push_back(tick);
            assert_eq!(frames.begin_submission(), 54);
        }
        start_submission(&state, &mark);
        assert_eq!(events.take(), [(54, Kind::SubmitStart)]);
    }

    #[test]
    fn reflex_min_queue_defaults_off_and_honors_switch_words() {
        let enabled = |primary: Option<&str>, alias: Option<&str>| {
            min_queue_requested(|p, a| {
                xiaohu_core::switch::asked_either_in(
                    p,
                    primary.map(std::ffi::OsStr::new),
                    a,
                    alias.map(std::ffi::OsStr::new),
                )
            })
        };
        assert!(!enabled(None, None));
        for value in ["", "0", "off", " false ", "NO", "invalid"] {
            assert!(!enabled(Some(value), None), "{value:?}");
            assert!(!enabled(None, Some(value)), "alias {value:?}");
        }
        for value in ["1", "on", " TRUE ", "yes"] {
            assert!(enabled(Some(value), None), "{value:?}");
            assert!(enabled(None, Some(value)), "alias {value:?}");
        }
        assert!(!enabled(Some("0"), Some("1")));
        assert!(enabled(Some(""), Some("1")));
    }

    #[test]
    fn reflex_native_sleep_mode_selection() {
        for (sleep, setting, fg, streamline, expected) in [
            (None, None, false, false, 1),
            (Some("1"), None, false, false, 1),
            (Some("0"), None, false, false, 0),
            (Some("off"), Some("invalid"), false, false, 0),
            (Some("0"), Some("1"), false, false, 1),
            (Some("0"), Some(" ON "), false, false, 1),
            (Some("0"), Some("boost"), false, false, 1),
            (Some("0"), None, true, false, 1),
            (Some("0"), None, false, true, 1),
        ] {
            let wanted = on_mode(parse_sleep_enabled(sleep), || forced_on(setting) || fg);
            let mode = sleep_mode(wanted, streamline, 0, true);
            assert_eq!(mode.low_latency, expected, "{sleep:?} {setting:?} {fg} {streamline}");
            assert_eq!(mode.use_min_queue_time, expected);
            assert_eq!((mode.use_markers, mode.boost), (1, 0));
        }
        let boost = sleep_mode(Mode::Boost as u8, false, 0, false);
        assert_eq!((boost.low_latency, boost.boost), (1, 1));
        assert_eq!(sleep_mode(Mode::Off as u8, false, 0, false).low_latency, 0);
    }

    #[test]
    fn without_our_sleep_the_launchers_boost_keeps_the_markers_alone() {
        const ON: u8 = Mode::On as u8;
        const BOOST: u8 = Mode::Boost as u8;
        const OFF: u8 = Mode::Off as u8;
        // The mode, whether the player chose it, our sleep, whether low latency must stay.
        for (mode, explicit, sleep, required, expected) in [
            // With our sleep, the default, nothing changes.
            (ON, false, true, false, ON),
            (BOOST, false, true, false, BOOST),
            (BOOST, true, true, false, BOOST),
            // Without it: the default, plain or with the launcher's boost, and "on" of the menu.
            (ON, false, false, false, MARKERS_ONLY),
            (BOOST, false, false, false, MARKERS_ONLY),
            (ON, true, false, false, MARKERS_ONLY),
            // A boost the player chose stays, and so does all where low latency is required.
            (BOOST, true, false, false, BOOST),
            (ON, false, false, true, ON),
            (BOOST, false, false, true, BOOST),
            (OFF, false, false, false, OFF),
            (OFF, true, false, true, OFF),
        ] {
            assert_eq!(
                mode_without_sleep(mode, explicit, sleep, || required),
                expected,
                "{mode} {explicit} {sleep} {required}"
            );
        }
        // Through the promotion, as a start from the launcher does it.
        let promoted = effective_mode(ON, true, false);
        assert_eq!(promoted, BOOST);
        let given = sleep_mode(mode_without_sleep(promoted, false, false, || false), false, 0, false);
        assert_eq!((given.low_latency, given.boost, given.use_markers), (0, 0, 1));
    }

    #[test]
    fn reflex_sleep_defaults_on_and_honors_disable_values() {
        assert!(parse_sleep_enabled(None));
        assert!(parse_sleep_enabled(Some("")));
        assert!(parse_sleep_enabled(Some("1")));
        assert!(parse_sleep_enabled(Some("true")));
        assert!(!parse_sleep_enabled(Some("0")));
        assert!(!parse_sleep_enabled(Some("off")));
        assert!(!parse_sleep_enabled(Some("FALSE")));
        assert!(!parse_sleep_enabled(Some(" no ")));
    }

    #[test]
    fn cpu_pause_hysteresis_88_96_and_short_stretch_backoff() {
        let free = FrameLoad { gpu_wait_us: 0, present_us: 500, paced_us: 0 };
        let mut det = CpuPauseDetector::new();

        // At 88% GPU busy, calm never accumulates.
        for _ in 0..CPU_PAUSE_CALM_INITIAL + 4 {
            assert_eq!(det.step(free, Some(88), false), None);
        }
        assert!(det.paused_frames.is_none());

        // At 87% GPU busy, pause begins on the 16th consecutive calm frame.
        for _ in 0..CPU_PAUSE_CALM_INITIAL - 1 {
            assert_eq!(det.step(free, Some(87), false), None);
        }
        assert_eq!(det.step(free, Some(87), false), Some(PauseTransition::Pause));
        assert_eq!(det.paused_frames, Some(0));

        // Inside the 88..96% hysteresis band, pause remains active.
        for _ in 0..10 {
            assert_eq!(det.step(free, Some(95), false), None);
        }
        assert!(det.paused_frames.is_some());

        // Reaching 96% immediately resumes and doubles calm backoff (short stretch < 240).
        assert_eq!(det.step(free, Some(96), false), Some(PauseTransition::Resume(KeepReason::GpuBusy)));
        assert_eq!(det.need, CPU_PAUSE_CALM_INITIAL * 2);

        // Ending a short stretch via frame cap does NOT double backoff.
        let mut det_cap = CpuPauseDetector::new();
        for _ in 0..CPU_PAUSE_CALM_INITIAL - 1 {
            assert_eq!(det_cap.step(free, Some(70), false), None);
        }
        assert_eq!(det_cap.step(free, Some(70), false), Some(PauseTransition::Pause));
        let capped = FrameLoad { gpu_wait_us: 0, present_us: 500, paced_us: 2_500 };
        assert_eq!(det_cap.step(capped, Some(70), false), Some(PauseTransition::Resume(KeepReason::Cap)));
        assert_eq!(det_cap.need, CPU_PAUSE_CALM_INITIAL);

        // A long stretch (>= 240 frames) resets backoff back to initial.
        let mut det_long = CpuPauseDetector::new();
        det_long.need = 64;
        for _ in 0..63 {
            assert_eq!(det_long.step(free, Some(65), false), None);
        }
        assert_eq!(det_long.step(free, Some(65), false), Some(PauseTransition::Pause));
        for _ in 0..CPU_PAUSE_SHORT_STRETCH {
            assert_eq!(det_long.step(free, Some(65), false), None);
        }
        assert_eq!(det_long.need, CPU_PAUSE_CALM_INITIAL);
    }

    #[test]
    fn cpu_pause_backoff_caps_at_512_and_respects_held_and_present_threshold() {
        let free = FrameLoad { gpu_wait_us: 0, present_us: 500, paced_us: 0 };
        let mut det = CpuPauseDetector::new();
        for _ in 0..8_000 {
            let busy = if det.paused_frames.is_some() { 97 } else { 70 };
            let _ = det.step(free, Some(busy), false);
        }
        assert_eq!(det.need, CPU_PAUSE_CALM_MAX);

        // Held (FG / hardware FPS limit) immediately ends pause.
        let mut det2 = CpuPauseDetector::new();
        for _ in 0..CPU_PAUSE_CALM_INITIAL - 1 {
            assert_eq!(det2.step(free, Some(70), false), None);
        }
        assert_eq!(det2.step(free, Some(70), false), Some(PauseTransition::Pause));
        assert_eq!(det2.step(free, Some(70), true), Some(PauseTransition::Resume(KeepReason::Pacing)));

        // Blocked present (>= 5000 us mean) ends pause.
        let mut det3 = CpuPauseDetector::new();
        for _ in 0..CPU_PAUSE_CALM_INITIAL - 1 {
            assert_eq!(det3.step(free, Some(70), false), None);
        }
        assert_eq!(det3.step(free, Some(70), false), Some(PauseTransition::Pause));
        let slow_present = FrameLoad { gpu_wait_us: 0, present_us: 20_000, paced_us: 0 };
        assert_eq!(det3.step(slow_present, Some(70), false), Some(PauseTransition::Resume(KeepReason::Present)));
    }

    #[test]
    fn compute_gpu_busy_validates_ordering_generation_timing_and_staleness() {
        let mut result = NvLatencyResult::new();
        let n = result.frame_report.len();
        for i in 0..CPU_PAUSE_WINDOW {
            let r = &mut result.frame_report[n - CPU_PAUSE_WINDOW + i];
            r.timing.frame_id = 101 + i as u64;
            r.timing.gpu = [1_000, 12_000];
            r.gpu_active_render_time_us = 7_200;
            r.gpu_frame_time_us = 10_000;
        }
        let sample = compute_gpu_busy(&result.frame_report, 100, 106).expect("valid reading");
        assert_eq!(sample.busy_pct, 72);
        assert_eq!(sample.newest_frame, 104);

        // Older than mode generation rejected.
        assert_eq!(compute_gpu_busy(&result.frame_report, 101, 106), Err(UnreadReason::TooFew));
        // Too far behind presented frame rejected as stale.
        assert_eq!(compute_gpu_busy(&result.frame_report, 100, 120), Err(UnreadReason::Stale));
        // Zero GPU active time rejected as untimed.
        result.frame_report[n - 1].gpu_active_render_time_us = 0;
        assert_eq!(compute_gpu_busy(&result.frame_report, 100, 106), Err(UnreadReason::Untimed));
    }

    #[test]
    fn paused_sleep_mode_clears_low_latency_and_boost_but_keeps_markers() {
        let m = paused_sleep_mode();
        assert_eq!(m.low_latency, 0);
        assert_eq!(m.boost, 0);
        assert_eq!(m.minimum_interval_us, 0);
        assert_eq!(m.use_markers, 1);
        assert_eq!(m.use_min_queue_time, 0);
    }

    #[test]
    fn cpu_pause_sync_excludes_inflight_tokens_and_gates_refusal_retry() {
        // Lock-free fast-path predicate: steady states need no sync; refused
        // generation suppresses retries; pending resume still syncs.
        assert!(!cpu_pause_needs_sync_for(false, 0, 0, false));
        assert!(!cpu_pause_needs_sync_for(true, 5, 0, false));
        assert!(cpu_pause_needs_sync_for(false, 5, 0, false));
        assert!(!cpu_pause_needs_sync_for(false, 5, 5, false));
        assert!(cpu_pause_needs_sync_for(true, 0, 0, false));
        assert!(cpu_pause_needs_sync_for(true, 5, 0, true));

        // Pause sync defers while a Sleep/Present token holds `users > 0`,
        // and blocks new `Token::tick` calls until `PauseSyncGuard` drops.
        let state = State::new(Submitting { active: true, ..Submitting::default() });
        {
            let _tick = Token::tick(&state, |_| {}).expect("active tick");
            assert!(state.try_begin_pause_sync().is_none(), "must defer while token active");
        }
        let guard = state.try_begin_pause_sync().expect("sync begins once users == 0");
        assert_eq!(state.reset(), None, "reset must not run during pause sync");

        let entered = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let h = s.spawn(|| {
                let _t = Token::tick(&state, |_| {
                    entered.store(true, Relaxed);
                })
                .expect("tick resumes after pause sync");
            });
            std::thread::sleep(std::time::Duration::from_millis(10));
            assert!(!entered.load(Relaxed), "Token::tick must wait while syncing_pause is held");
            drop(guard);
            h.join().unwrap();
        });
        assert!(entered.load(Relaxed));
    }

    #[test]
    fn hardened_detector_requires_32_calm_4_busy_exit_and_eases_backoff() {
        let free = FrameLoad { gpu_wait_us: 0, present_us: 500, paced_us: 0 };
        let mut det = CpuPauseDetector::new_for(true);
        assert_eq!(det.need, CPU_PAUSE_HARDEN_CALM_INITIAL);

        // 31 calm frames do not pause; 32nd enters pause.
        for _ in 0..CPU_PAUSE_HARDEN_CALM_INITIAL - 1 {
            assert_eq!(det.step(free, Some(75), false), None);
        }
        assert_eq!(det.step(free, Some(75), false), Some(PauseTransition::Pause));

        // 3 consecutive >=96% readings do NOT exit; a calm reading resets the streak.
        for _ in 0..CPU_PAUSE_HARDEN_BUSY_STREAK - 1 {
            assert_eq!(det.step(free, Some(97), false), None);
        }
        assert_eq!(det.step(free, Some(80), false), None);
        // 4 consecutive >=96% readings resume sleep and double backoff (32 -> 64).
        for _ in 0..CPU_PAUSE_HARDEN_BUSY_STREAK - 1 {
            assert_eq!(det.step(free, Some(97), false), None);
        }
        assert_eq!(det.step(free, Some(97), false), Some(PauseTransition::Resume(KeepReason::GpuBusy)));
        assert_eq!(det.need, 64);

        // Backoff caps at 128 under repeated short GPU-terminated stretches.
        for _ in 0..4_000 {
            let busy = if det.paused_frames.is_some() { 97 } else { 70 };
            let _ = det.step(free, Some(busy), false);
        }
        assert_eq!(det.need, CPU_PAUSE_HARDEN_CALM_MAX);

        // Immediate resume on non-GpuBusy reasons (e.g., GpuWait) still triggers on frame 1.
        let mut det2 = CpuPauseDetector::new_for(true);
        for _ in 0..CPU_PAUSE_HARDEN_CALM_INITIAL {
            let _ = det2.step(free, Some(70), false);
        }
        assert!(det2.paused_frames.is_some());
        let wait = FrameLoad { gpu_wait_us: 3_000, present_us: 500, paced_us: 0 };
        assert_eq!(det2.step(wait, Some(70), false), Some(PauseTransition::Resume(KeepReason::GpuWait)));
    }

    #[test]
    fn hardened_gpu_busy_uses_16_frame_window_and_handles_foreign_overlay_markers() {
        let mut result = NvLatencyResult::new();
        let n = result.frame_report.len();
        // Fill 16 frames: first 12 at 70% busy, last 4 at 98% busy -> 16-frame mean is 77%.
        for i in 0..CPU_PAUSE_SHARE_FRAMES {
            let r = &mut result.frame_report[n - CPU_PAUSE_SHARE_FRAMES + i];
            r.timing.frame_id = 101 + i as u64;
            let start = 10_000 + (i as u64) * 10_000;
            r.timing.gpu = [start, start + 8_000];
            r.gpu_active_render_time_us = if i < 12 { 7_000 } else { 9_800 };
            r.gpu_frame_time_us = 10_000;
        }
        let sample = compute_gpu_busy_hardened(&result.frame_report, 100, 116, 118).expect("16-frame reading");
        assert_eq!(sample.busy_pct, 77);
        assert_eq!(sample.newest_frame, 116);

        // Mix foreign RTSS-style markers (high upper 32 bits) into the ring:
        // 5 own reports (1 anchor + 4 counted) + 1 foreign report with extra GPU active work.
        let mut mixed = NvLatencyResult::new();
        let m = mixed.frame_report.len();
        for i in 0..5usize {
            let r = &mut mixed.frame_report[m - 6 + i];
            r.timing.frame_id = 201 + i as u64;
            let end = 100_000 + (i as u64) * 10_000;
            r.timing.gpu = [end - 6_000, end];
            r.gpu_active_render_time_us = 6_000;
            r.gpu_frame_time_us = 0; // distorted by overlay
        }
        let foreign = &mut mixed.frame_report[m - 1];
        foreign.timing.frame_id = 0x5254_5353_0000_0001; // > last_issued
        foreign.timing.gpu = [114_000, 116_000]; // inside (100_000, 140_000], distinct end
        foreign.gpu_active_render_time_us = 2_000;
        // Counted 4 own frames = 24_000 us + foreign 2_000 us = 26_000 us over 40_000 us span = 65%.
        let s = compute_gpu_busy_hardened(&mixed.frame_report, 200, 205, 206).expect("mixed reading");
        assert_eq!(s.busy_pct, 65);
        assert_eq!(s.newest_frame, 205);
    }

    #[test]
    fn reflex_feed_pending_restore_across_held_present_on_fg_and_cap_toggles() {
        for toggle in ["fg", "fps_cap"] {
            let state = State::new(Submitting {
                active: true,
                mode_generation: 3,
                last: 10,
                ..Submitting::default()
            });
            let giving = Mutex::new(0u64);
            let sync = PauseSync::new();
            sync.generation.store(3, Relaxed);

            // Enter feed-paused Boost mode (low_latency=0, boost=1).
            let mut applied = Vec::new();
            let enter = sync_pause_with(
                &sync,
                &state,
                &giving,
                Mode::Boost as u8,
                0,
                false,
                true,
                false,
                1_000_000,
                |m| {
                    applied.push((m.low_latency, m.boost, m.minimum_interval_us));
                    0
                },
            );
            assert_eq!(enter, SyncOutcome::Applied(false), "{toggle}");
            assert!(sync.paused_live.load(Relaxed), "{toggle}");
            assert_eq!(applied, [(0, 1, 0)], "{toggle}");

            // Hold a real Present token across the toggle.
            {
                let mut frames = state.lock();
                frames.current = Some((11, true));
            }
            let noop_mark = |_: u64, _: Kind| {};
            let mut pres = Presentation::begin(&state, &noop_mark);
            assert_eq!(pres.pin(), 11, "{toggle}");
            assert_eq!(state.lock().users, 1, "{toggle}");

            // Toggle FG (held=true) or software FPS cap (verdict cleared + held=true)
            // while requested mode/interval stay Boost/0.
            if toggle == "fps_cap" {
                sync.generation.store(0, Relaxed);
            }
            let mut driver_calls = 0usize;
            let deferred = sync_pause_with(
                &sync,
                &state,
                &giving,
                Mode::Boost as u8,
                0,
                true,
                true,
                false,
                1_020_000,
                |_| {
                    driver_calls += 1;
                    0
                },
            );
            assert_eq!(deferred, SyncOutcome::Deferred(false), "{toggle}");
            assert_eq!(driver_calls, 0, "must not call driver while Present holds token ({toggle})");
            assert!(giving.try_lock().is_ok(), "must never hold mode lock waiting for token ({toggle})");
            assert!(sync.paused_live.load(Relaxed), "{toggle}");
            assert!(sync.restore_pending.load(Relaxed), "{toggle}");
            assert!(state.lock().restore_pending, "{toggle}");
            assert_eq!(sync.deferred.load(Relaxed), 1, "{toggle}");

            // FG activation gate must stay closed until native low latency is restored.
            let fg_ready = ensure_native_low_latency_with(&sync, || {
                sync_pause_with(&sync, &state, &giving, Mode::Boost as u8, 0, true, true, false, 1_020_500, |_| 0)
            });
            assert!(!fg_ready, "FG must not activate while Present holds token ({toggle})");

            // Present finishes and drops its Token; safe-point retry now restores native Boost.
            pres.clear();
            assert_eq!(state.lock().users, 0, "{toggle}");
            assert!(state.lock().restore_pending, "{toggle}");

            let fg_ready_after = ensure_native_low_latency_with(&sync, || {
                sync_pause_with(
                    &sync,
                    &state,
                    &giving,
                    Mode::Boost as u8,
                    0,
                    true,
                    true,
                    false,
                    1_021_000,
                    |m| {
                        applied.push((m.low_latency, m.boost, m.minimum_interval_us));
                        0
                    },
                )
            });
            assert!(fg_ready_after, "{toggle}");
            assert!(!sync.paused_live.load(Relaxed), "{toggle}");
            assert!(!sync.restore_pending.load(Relaxed), "{toggle}");
            assert!(!state.lock().restore_pending, "{toggle}");
            assert!(!state.lock().cpu_paused, "{toggle}");
            assert_eq!(applied, [(0, 1, 0), (1, 1, 0)], "{toggle}");
        }
    }

    #[test]
    fn reflex_feed_rejected_resume_surfaces_failure_and_backs_off() {
        let state = State::new(Submitting {
            active: true,
            mode_generation: 7,
            last: 20,
            ..Submitting::default()
        });
        let giving = Mutex::new(0u64);
        let sync = PauseSync::new();
        sync.generation.store(7, Relaxed);

        // Enter feed pause.
        assert_eq!(
            sync_pause_with(&sync, &state, &giving, Mode::Boost as u8, 0, false, true, false, 1_000_000, |_| 0),
            SyncOutcome::Applied(false)
        );
        assert!(sync.paused_live.load(Relaxed));

        // Request resume, but the driver refuses (-3).
        sync.generation.store(0, Relaxed);
        assert_eq!(
            sync_pause_with(&sync, &state, &giving, Mode::Boost as u8, 0, true, true, false, 2_000_000, |_| -3),
            SyncOutcome::Refused(false)
        );
        // Report fields must expose that low latency is still off, restore is
        // pending, resume failed, and the generation is marked refused.
        assert!(sync.paused_live.load(Relaxed));
        assert!(sync.restore_pending.load(Relaxed));
        assert_eq!(sync.resume_failed.load(Relaxed), 1);
        assert_eq!(sync.refused_gen.load(Relaxed), 7);
        assert!(!sync.resume_retry_ready(2_100_000));

        // Immediate retry during backoff must not hammer SetSleepMode, and FG gate stays closed.
        let mut calls = 0usize;
        let fg_ready = ensure_native_low_latency_with(&sync, || {
            sync_pause_with(&sync, &state, &giving, Mode::Boost as u8, 0, true, true, false, 2_100_000, |_| {
                calls += 1;
                0
            })
        });
        assert!(!fg_ready);
        assert_eq!(calls, 0);

        // Second refusal after 250 ms doubles the backoff to 500 ms.
        assert!(sync.resume_retry_ready(2_250_000));
        assert_eq!(
            sync_pause_with(&sync, &state, &giving, Mode::Boost as u8, 0, true, true, false, 2_250_000, |_| {
                calls += 1;
                -3
            }),
            SyncOutcome::Refused(false)
        );
        assert_eq!(calls, 1);
        assert_eq!(sync.resume_failed.load(Relaxed), 2);
        assert!(!sync.resume_retry_ready(2_700_000));
        assert!(sync.resume_retry_ready(2_750_000));

        // Once the driver accepts restore, native low latency is restored,
        // backoff clears, FG gate opens, and re-pausing in generation 7 stays blocked.
        let fg_ready = ensure_native_low_latency_with(&sync, || {
            sync_pause_with(&sync, &state, &giving, Mode::Boost as u8, 0, true, true, false, 2_750_000, |m| {
                assert_eq!((m.low_latency, m.boost), (1, 1));
                calls += 1;
                0
            })
        });
        assert!(fg_ready);
        assert_eq!(calls, 2);
        assert!(!sync.paused_live.load(Relaxed));
        assert!(!sync.restore_pending.load(Relaxed));
        assert_eq!(sync.resume_failures.load(Relaxed), 0);
        assert_eq!(sync.refused_gen.load(Relaxed), 7);

        // Attempt to re-pause in the same refused generation is ignored.
        sync.generation.store(7, Relaxed);
        assert_eq!(
            sync_pause_with(&sync, &state, &giving, Mode::Boost as u8, 0, false, true, false, 3_000_000, |_| {
                calls += 1;
                0
            }),
            SyncOutcome::Applied(true)
        );
        assert_eq!(calls, 2);
        assert!(!sync.paused_live.load(Relaxed));
    }
}
