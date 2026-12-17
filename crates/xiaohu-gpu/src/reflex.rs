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
//! - The submission begins where the title's submit thread begins a frame
//!   (the origin event, [`crate::frame`]) and ends after the final list is
//!   sent. Present markers bracket the swap chain call. With generation the
//!   first picture sent for this frame carries its number, not a later
//!   picture shown by the pacer.
//!
//! A frame's number is given at its tick and has to stand on its present,
//! which another thread makes a tick or two later. It goes there with the
//! frame, by the three places where the title hands a frame on:
//!
//! - The update thread flips the frame heaps once in the tick, when the
//!   render thread has finished the frame before and before it is let into
//!   this one ([`frame_built`]): the tick's number waits there for the
//!   render thread. A number still waiting from an earlier flip is of a
//!   frame the render thread never began.
//! - The render thread begins a frame by posting its token item to the
//!   submit thread ([`frame_posted`], `Hooks::post_frame_token`): the
//!   number joins a queue in the items' order, or with no number waiting
//!   (a frame no tick built: the loading screen) a new one does.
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
//! from one counter, first marked at their ticks and presented in the ticks'
//! order, meet all of it; where frames of ticks and frames of none mix (into
//! and out of the loading screen) a present can come out of order, and
//! vkd3d-proton then leaves it without a number.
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
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use windows::core::Interface;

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

/// The mode asked for; at least on while Streamline generates frames,
/// which needs Reflex.
fn wanted_now() -> u8 {
    let wanted = WANTED.load(Relaxed);
    if wanted == Mode::Off as u8 && crate::slfg::live() && crate::dlssfg::asked_count() != 0 { Mode::On as u8 } else { wanted }
}

fn wanted_effective() -> (u8, u32) {
    let mode = effective_mode(wanted_now(), env_boost(), EXPLICIT.load(Relaxed));
    let interval_us = if mode == Mode::Off as u8 {
        0
    } else {
        frame_limit_interval_us(env_fps_limit(), crate::dlssfg::generated_each())
    };
    (mode, interval_us)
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
    // Order: GIVING then SUBMITTING. Invalidate before changing the driver,
    // including On <-> Boost and refused changes. No frame lock across NVAPI.
    // If Sleep or Present is using the current mode, leave GIVEN unchanged
    // so the next apply_mode retries without waiting for the driver.
    let Some(last) = submitting().reset() else { return };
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
            let mut mode = SleepMode {
                version: version::<SleepMode>(),
                low_latency: u8::from(on),
                boost: u8::from(boost),
                minimum_interval_us: interval_us,
                use_markers: 1,
                use_min_queue_time: 0,
                reserved: [0; 30],
            };
            // SAFETY: the host device and a structure of the version it
            // names. The mode is the device's: a swap chain made later
            // takes it.
            let status = if api.streamline {
                crate::slfg::reflex_set(u32::from(on) + u32::from(boost))
            } else {
                unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) }
            };
            if status != 0 {
                tracing::warn!(status, "Reflex: NvAPI_D3D_SetSleepMode refused the low latency mode (status -3: the driver has none)");
                false
            } else if on {
                tracing::info!(
                    boost,
                    minimum_interval_us = interval_us,
                    "Reflex: low latency mode on; the update thread sleeps before each game tick for as long as the driver says"
                );
                true
            } else {
                tracing::info!("Reflex: low latency mode off");
                false
            }
        }
    };
    submitting().active = active;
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
    Ok(Api { streamline: false, device: host.device.as_raw() as usize, set_sleep_mode, sleep, marker, get_latency })
}

/// A frame's number, and whether a tick gave it.
type Frame = (u64, bool);

/// Frames whose token item the render thread has posted and the submit
/// thread has not run, oldest first, and the frame the submit thread is in.
#[derive(Default)]
struct Submitting {
    active: bool,
    last: u64,
    // Token users reserve the mode, not the mutex, across driver calls.
    users: usize,
    tick: u64,
    flipped: u64,
    built: u64,
    posted: VecDeque<Frame>,
    current: Option<Frame>,
    presenting: u64,
}

/// The render thread ends a frame only when the submit thread has made the
/// present before last (one present is in flight), so more posted frames
/// than this are of items that did not come to the origin event.
const POSTED: usize = 4;

static SUBMITTING: LazyLock<Mutex<Submitting>> = LazyLock::new(Mutex::default);

fn submitting() -> std::sync::MutexGuard<'static, Submitting> {
    SUBMITTING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Read a token and exclude a mode reset in the same critical section.
/// Sleep and Present can overlap, including on different frames.
struct Token<'a> {
    state: &'a Mutex<Submitting>,
    frame: u64,
}

impl<'a> Token<'a> {
    fn acquire(state: &'a Mutex<Submitting>, select: impl FnOnce(&mut Submitting) -> u64) -> Option<Self> {
        let mut frames = state.lock().unwrap_or_else(PoisonError::into_inner);
        let frame = select(&mut frames);
        if frame == 0 {
            return None;
        }
        frames.users += 1;
        Some(Self { state, frame })
    }

    fn tick(state: &'a Mutex<Submitting>) -> Option<Self> {
        Self::acquire(state, |frames| {
            if !frames.active {
                return 0;
            }
            frames.tick = frames.number();
            frames.tick
        })
    }
}

impl Drop for Token<'_> {
    fn drop(&mut self) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).users -= 1;
    }
}

/// Since the last line: sleeps, their microseconds and the longest; presents
/// that carried a tick's number and those that carried their own; built
/// frames the render thread did not begin and posted ones the submit thread
/// did not; calls NVAPI refused.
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
                "Reflex: pre-tick CPU sleep disabled (XIAOHU_REFLEX_SLEEP=0); Streamline Reflex & PCL markers remain active for frame generation"
            );
        }
        on
    })
}

/// The title's update thread is about to run a game tick: the driver's
/// sleep, then the simulation of a new frame begins.
pub fn tick_begin() {
    crate::hitch_more::title_thread(crate::hitch_more::Role::Update);
    apply_mode();
    let Some(token) = Token::tick(&SUBMITTING) else { return };
    let frame = token.frame;
    if sleep_enabled() && let Some(Ok(api)) = API.get() {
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
        slept(before.elapsed().as_micros() as u64);
    }
    mark(frame, Kind::SimulationStart);
}

/// Counts a sleep before a game tick of `us` microseconds, for [`line`].
fn slept(us: u64) {
    SLEEPS.fetch_add(1, Relaxed);
    SLEPT_US.fetch_add(us, Relaxed);
    LONGEST_US.fetch_max(us, Relaxed);
}

/// The game tick [`tick_begin`] opened has returned.
pub fn tick_end() {
    apply_mode();
    let frame = std::mem::take(&mut submitting().tick);
    if frame != 0 {
        mark(frame, Kind::SimulationEnd);
    }
}

/// The update thread flips the frame heaps: the tick it is in has a frame
/// for the render thread. Outside a tick (the title's start and end) and at
/// a tick's second flip, nothing.
pub fn frame_built() {
    crate::framewarp::on_frame_built();
    let mut frames = submitting();
    let frame = frames.tick;
    if frame == 0 || frames.flipped == frame {
        return;
    }
    frames.flipped = frame;
    if std::mem::replace(&mut frames.built, frame) != 0 {
        NOT_BEGUN.fetch_add(1, Relaxed);
    }
}

/// The render thread posts a frame's token item, with the token the frame's
/// record has: 0 for a new frame, whose item the submit thread runs as the
/// origin event. A record that has its token is shown again with no origin
/// event; its present takes a number of its own.
pub fn frame_posted(token: u64) {
    crate::hitch_more::title_thread(crate::hitch_more::Role::Render);
    crate::framewarp::on_frame_posted(token);
    let mut submitting = submitting();
    let built = std::mem::take(&mut submitting.built);
    if token != 0 {
        NOT_BEGUN.fetch_add(u64::from(built != 0), Relaxed);
        return;
    }
    if !submitting.active {
        return;
    }
    let frame = if built != 0 { (built, true) } else { (submitting.number(), false) };
    submitting.posted.push_back(frame);
    while submitting.posted.len() > POSTED {
        submitting.posted.pop_front();
        NOT_RUN.fetch_add(1, Relaxed);
    }
}

/// The title's submit thread begins a frame at the origin event: the oldest
/// posted one, or with none posted one of its own.
pub(crate) fn submit_begin() {
    crate::framewarp::on_submit_begin();
    apply_mode();
    let frame = submitting().begin_submission();
    if frame != 0 {
        mark(frame, Kind::SubmitStart);
    }
}

impl Submitting {
    fn begin_submission(&mut self) -> u64 {
        if !self.active {
            return 0;
        }
        let frame = self.posted.pop_front().unwrap_or_else(|| (self.number(), false));
        self.current = Some(frame);
        frame.0
    }

    fn number(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn reset(&mut self) -> Option<u64> {
        if self.users != 0 {
            return None;
        }
        // Never reuse a number, including after a refused mode change.
        *self = Self { last: self.last, ..Self::default() };
        Some(self.last)
    }

    fn take_frame(&mut self) -> Frame {
        if !self.active {
            return (0, false);
        }
        let frame = self.current.take().unwrap_or_else(|| (self.number(), false));
        self.presenting = frame.0;
        frame
    }
}

/// The title frame reserved for composition, Streamline tags and one DXGI call.
pub(crate) struct Presentation<'a> {
    frame: u64,
    token: Option<Token<'a>>,
    state: &'a Mutex<Submitting>,
    marker: &'a dyn Fn(u64, Kind),
    submitted: bool,
}

impl<'a> Presentation<'a> {
    fn begin(state: &'a Mutex<Submitting>, marker: &'a dyn Fn(u64, Kind)) -> Self {
        let (frame, ticked) = state.lock().unwrap_or_else(PoisonError::into_inner).take_frame();
        if frame != 0 {
            if ticked { &OF_A_TICK } else { &OF_THEIR_OWN }.fetch_add(1, Relaxed);
        }
        Self { frame, token: None, state, marker, submitted: false }
    }

    fn id(&self) -> u64 {
        if self.frame != 0 && self.state.lock().unwrap_or_else(PoisonError::into_inner).presenting == self.frame {
            self.frame
        } else {
            0
        }
    }

    /// Pins the mode from Streamline tagging through PresentEnd. A reset
    /// before tagging leaves both the tags and the markers without a token.
    pub(crate) fn pin(&mut self) -> u64 {
        if self.token.is_none() && self.frame != 0 {
            self.token = Token::acquire(self.state, |frames| {
                if frames.presenting == self.frame { self.frame } else { 0 }
            });
        }
        self.token.as_ref().map_or(0, |token| token.frame)
    }

    /// Ends submission after the last composition list has been sent.
    pub(crate) fn submitted(&mut self) {
        // Order: Host::submitted (for a copy), then the frame lock. Release
        // the frame lock before mark takes GIVING and rechecks the number.
        if !self.submitted && self.id() != 0 {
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
        (self.marker)(self.frame, Kind::PresentStart);
        let result = call();
        (self.marker)(self.frame, Kind::PresentEnd);
        self.clear();
        result
    }

    fn clear(&mut self) {
        if self.frame != 0 {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.presenting == self.frame {
                state.presenting = 0;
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
        valid |= stats.total.add([r.input, r.gpu[1]]);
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

fn latency_since_line() -> Option<Latency> {
    static LAST: Mutex<u64> = Mutex::new(0);
    let mut reports = latency_reports(API.get()?.as_ref().ok()?)?;
    latency(&mut reports, &mut LAST.lock().unwrap_or_else(PoisonError::into_inner))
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
    if let Some(stats) = latency_since_line() {
        tracing::info!("  Reflex latency: {stats}");
    }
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
/// For tests of [`line`] through the frame meter (`crate::host`'s
/// `meter_tests`, under their lock: the mode and the counts are
/// process-wide).
#[cfg(test)]
pub(crate) mod testing {
    use super::{LONGEST_US, Relaxed, SLEEPS, SLEPT_US, submitting};

    /// Counts a private frame's submission end markers through cleanup.
    pub(crate) fn with_frame(run: impl FnOnce(&mut super::Presentation<'_>, &std::cell::Cell<usize>)) -> usize {
        let state = super::Mutex::new(super::Submitting { active: true, ..Default::default() });
        let ends = std::cell::Cell::new(0);
        let mark = |id, kind| {
            assert_eq!((id, kind), (1, super::Kind::SubmitEnd));
            ends.set(ends.get() + 1);
        };
        let mut frame = super::Presentation::begin(&state, &mark);
        run(&mut frame, &ends);
        drop(frame);
        assert_eq!(state.lock().unwrap().presenting, 0);
        ends.get()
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
        assert_eq!(summary.total.millis(), Some((1, 8.5, 8.5)));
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
        let state = Mutex::new(Submitting {
            active: true,
            last: 42,
            posted: VecDeque::from([(41, true), (42, false)]),
            ..Default::default()
        });
        assert_eq!(state.lock().unwrap().begin_submission(), 41);
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push((frame, kind));
        let mut present = Presentation::begin(&state, &mark);
        assert!(events.borrow().is_empty(), "copy list still recording: {events:?}");
        present.submitted();
        assert_eq!(*events.borrow(), [(41, Kind::SubmitEnd)]);
        assert_eq!(present.pin(), 41, "Streamline needs the same token before Present");
        let result = present.present(|| {
            assert_eq!(*events.borrow(), [(41, Kind::SubmitEnd), (41, Kind::PresentStart)]);
            assert_eq!(state.lock().unwrap().presenting, 41);
            -1
        });
        assert_eq!(result, -1);
        assert_eq!(present.id(), 0);
        assert_eq!(*events.borrow(), [(41, Kind::SubmitEnd), (41, Kind::PresentStart), (41, Kind::PresentEnd)]);
        assert_eq!(state.lock().unwrap().begin_submission(), 42);
    }

    #[test]
    fn reflex_mode_change_discards_posted_current_and_presenting_frames() {
        let state = Mutex::new(Submitting {
            active: true,
            last: 46,
            tick: 46,
            flipped: 45,
            built: 45,
            posted: VecDeque::from([(43, true), (44, false)]),
            current: Some((41, true)),
            ..Default::default()
        });
        let old = Presentation::begin(&state, &|_, _| {});
        assert_eq!(old.id(), 41);
        {
            let mut frames = state.lock().unwrap();
            frames.current = Some((42, false));
            assert_eq!(frames.reset(), Some(46));
            assert_eq!(frames.take_frame(), (0, false), "inactive frames have no token");
            frames.active = true;
            assert!(frames.posted.is_empty(), "old tokens survived Off -> On: {:?}", frames.posted);
            assert_eq!(frames.current, None);
            assert_eq!((frames.tick, frames.flipped, frames.built, frames.presenting), (0, 0, 0, 0));
            assert_eq!(frames.begin_submission(), 47, "first new submission must get a fresh number");
        }
        let fresh = Presentation::begin(&state, &|_, _| {});
        assert_eq!(old.id(), 0);
        drop(old);
        assert_eq!(fresh.id(), 47);
    }

    #[test]
    fn reflex_mode_reset_cannot_split_sleep_tags_and_present_from_their_tokens() {
        let state = Mutex::new(Submitting { active: true, last: 61, current: Some((61, true)), ..Default::default() });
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
        let sleep = Token::tick(&state).expect("active tick");
        assert_eq!(reset(), None, "between reading the tick and calling Sleep");
        assert_eq!(sleep.frame, 62);
        let tag = present.pin();
        drop(sleep);
        assert_eq!(reset(), None, "between reading the token and tagging");
        assert_eq!(tag, 61);
        present.present(|| {
            assert_eq!(reset(), None, "during DXGI Present");
        });
        assert_eq!(*events.borrow(), [(61, Kind::SubmitEnd), (tag, Kind::PresentStart), (tag, Kind::PresentEnd)]);
        let mut stale = Presentation::begin(&state, &mark);
        assert_eq!(reset(), Some(63), "reset must make progress after both calls");
        assert!(Token::tick(&state).is_none());
        assert_eq!(stale.pin(), 0, "reset before tagging");
        assert_eq!(stale.present(|| 17), 17);
        assert_eq!(stale.frame, 0, "clear immediately, before Drop");
        assert_eq!(events.borrow().len(), 3);
    }

    #[test]
    fn reflex_submit_end_precedes_synchronous_fence_wait_only_on_success() {
        let state = Mutex::new(Submitting { active: true, ..Default::default() });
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
        let state = Mutex::new(Submitting { active: true, last: 70, ..Default::default() });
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
        assert_eq!(state.lock().unwrap().presenting, 0);
    }

    #[test]
    fn reflex_abort_after_generation_wait_has_no_submit_end() {
        let state = Mutex::new(Submitting { active: true, ..Default::default() });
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
        assert_eq!(state.lock().unwrap().presenting, 0);
        let mut next = Presentation::begin(&state, &mark);
        before_fence(Ok::<_, ()>(()), Some(&mut next), |()| Ok(())).unwrap();
        assert_eq!(*events.borrow(), [(2, Kind::SubmitEnd)]);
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
}
