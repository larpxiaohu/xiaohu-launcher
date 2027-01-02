//! NVIDIA's low latency mode, "Reflex" (`docs/PC_RENDER.md`, "Reflex").
//!
//! The driver holds the engine's thread at the start of a tick of the game until the card can take the frame that tick makes, so what the player
//! does is read as late as it can be. For that it is called there, and it is told where a frame's simulation, its lists and its present begin and end,
//! each time with the frame's number. While we make pictures between the engine's, the driver takes each present for a frame and never holds a tick: how long
//! one waits is our own reckoning then ([`lead`], or [`hold`] in its place where the player wants that, which also holds on cards that are not NVIDIA's).
//! The number is given at the tick and goes along with the frame:
//!
//! * the tick's thread turns the frame heaps once the frame is built ([`frame_built`]);
//! * the engine's thread that draws takes it from there as it begins ([`posting`]), and puts it into a queue;
//! * the thread that feeds the card takes the oldest as its frame begins ([`submit_begin`]), and the present after that carries it.
//!
//! A frame no tick built (the loading screen) gets a number of its own. The driver is not loaded before the mode is on, and on a card that is not
//! NVIDIA's nothing happens but one line in the log. From Xiaohu Native's `reflex.rs` (GPL-3.0-or-later).
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use xiaohu_native_game::hooks::Hooks;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
use windows::core::Interface;

use super::driver_profile::{Driver, NVIDIA};
use super::{antilag, hold, lead};
use super::streamline;
use super::xess::Latency;
use crate::engine::gap::{self, At};
use crate::engine::parts::{MIN_QUEUE, OWN_LEAD, UNMARKED};

const SET_SLEEP_MODE: u32 = 0xac1c_a9e0;
const SLEEP: u32 = 0x852c_d1d2;
const SET_LATENCY_MARKER: u32 = 0xd998_4c05;
const GET_LATENCY: u32 = 0x1a58_7f9c;

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    /// The shortest frame it allows; 0: no limit.
    least_us: u32,
    markers: u8,
    least_queue_time: u8,
    rest: [u8; 30],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    rest: [u64; 8],
}

/// `NV_LATENCY_RESULT_PARAMS_V1`: of the last 64 frames the driver's own times, in microseconds, by their places in `FrameReport`.
#[repr(C)]
struct Report {
    version: u32,
    frames: [[u64; 30]; 64],
    rest: [u8; 32],
}

/// `simStartTime` and `gpuRenderEndTime`.
const SIMULATION_STARTS: usize = 2;
const CARD_ENDS: usize = 13;

const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88 && size_of::<Report>() == 15_400);

const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

/// `NV_LATENCY_MARKER_TYPE`.
#[derive(Clone, Copy)]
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
    /// (It lives as long as the process.)
    device: usize,
    set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
    sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
    /// (For [`super::delay`] alone; a driver may be without.)
    latency: Option<unsafe extern "C" fn(*mut c_void, *mut Report) -> i32>,
}

const OFF: u8 = 0;
const ON: u8 = 1;
const BOOST: u8 = 2;
/// With one of them: a tick waits by our own reckoning, and the driver's low latency mode is off.
const OURS: u8 = 4;
/// The driver has not been told anything yet.
const NOTHING: u8 = u8::MAX;
/// With one of them, where the driver holds the ticks ([`MIN_QUEUE`]): it is to "consider all submission overlaps (both in between frames and within each frame)"
/// (NVIDIA's `nvapi.h`, `bUseMinQueueTime`). A frame of ours reaches the card in some six calls over 6 to 10 ms, while it is at the first of them. Without the word
/// the driver lets a tick begin so late that the first lists come just in time, and wherever a later one is not ready when the card wants it, the card stands.
const WITHIN: u8 = 8;
/// With one of them, where the driver holds the ticks ([`UNMARKED`]): it is not to go by our markers (`bUseMarkersToOptimize`). NVIDIA's guide to Reflex leaves that
/// off in its example: it "only works with bLowLatencyBoost enabled", is for where the processor is the limit, and wants markers that "are placed correctly".
/// We always asked for it. The markers themselves go on.
const PLAIN: u8 = 16;
/// All that is no mode but says how it goes.
const HOW: u8 = OURS | WITHIN | PLAIN;

/// Looked for when the mode is first to be on.
static API: OnceLock<Result<Api, String>> = OnceLock::new();
/// Who holds the threads and is told of the frames: the driver itself, or Streamline in front of it.
enum Way {
    Driver(&'static Api),
    Streamline,
    /// Intel's library, while XeSS makes the pictures between the engine's.
    Intel(Arc<Latency>),
}

/// The mode was given by way of Streamline.
static BY_STREAMLINE: AtomicBool = AtomicBool::new(false);
static WANTED: AtomicU8 = AtomicU8::new(OFF);
static GIVEN: AtomicU8 = AtomicU8::new(NOTHING);
/// We make pictures between the engine's.
static GENERATES: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The frames are so light that the card would take its clocks down ([`super::awake`]).
static LIGHT: AtomicBool = AtomicBool::new(false);

/// Intel's frame generation comes with its own low latency ([`super::xess`]) and needs it on: that is told of the frames then, and holds the ticks. Two that
/// hold frames back would wait for each other, so the driver's mode is off meanwhile, whatever the setting says.
static INTELS: Mutex<Option<Arc<Latency>>> = Mutex::new(None);
/// There is one.
static RESTS: AtomicBool = AtomicBool::new(false);

/// Intel's low latency, as long as XeSS has the window's buffers.
pub(super) fn by_intel(latency: Option<&Arc<Latency>>) {
    let mut held = INTELS.lock().unwrap_or_else(PoisonError::into_inner);
    let same = match (&*held, latency) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    };
    if same {
        return;
    }
    *held = latency.cloned();
    let on = latency.is_some();
    drop(held);
    forget();
    if RESTS.swap(on, Relaxed) != on {
        tracing::info!("Reflex: {}", if on { "rests while XeSS makes pictures, whose own low latency holds the frames back" } else { "goes on as the setting says" });
    }
}

/// Numbers of before are not to come up when frames are told of anew.
fn forget() {
    BUILT.store(0, Relaxed);
    FRAME.store(0, Relaxed);
    *submitting() = Submitting::new();
}

/// Whether anybody is told of the frames.
fn counts() -> bool {
    ACTIVE.load(Relaxed) || RESTS.load(Relaxed)
}

/// What the setting says: 0 off, 1 on, 2 on with the card at its highest clock; none: off (on until 4.3.0). Any thread, any
/// time: the engine's next thread that comes by tells the driver.
pub(crate) fn set(value: Option<f64>) {
    CHOSEN.store(value.is_some(), Relaxed);
    WANTED.store(mode(value), Relaxed);
}

/// The player, or a variable, said what it is.
static CHOSEN: AtomicBool = AtomicBool::new(false);

/// Whether the mode is on whatever it is by itself: what Streamline generates needs it always, and the pictures we make were paced with its wait, which is ours
/// then ([`waited`]), so they have it unless somebody chose "off".
fn needed(streamline: bool, generates: bool, chosen: bool) -> bool {
    streamline || (generates && !chosen)
}

/// What [`now`] says while XeSS makes pictures: its own low latency holds the frames back, whatever the setting says.
pub(crate) const RESTING: u8 = 3;

/// The mode the driver is in, by the same numbers, or [`RESTING`].
pub(super) fn now() -> u8 {
    if RESTS.load(Relaxed) {
        return RESTING;
    }
    if !ACTIVE.load(Relaxed) {
        return OFF;
    }
    let is = GIVEN.load(Relaxed) & !HOW;
    // (A menu's boost is nothing the player chose.)
    if is == BOOST && WANTED.load(Relaxed) == ON { ON } else { is }
}

/// The frames are light from here on, or are not any more. The engine's next thread that comes by tells the driver.
pub(super) fn light(is: bool) {
    LIGHT.store(is, Relaxed);
}

/// "On" is "boost" while the frames are light. Not where the mode is not there (`active`), nor beside our own wait, which goes without boost.
fn lifted(mode: u8, light: bool, active: bool, generates: bool) -> u8 {
    if light && active && !generates && mode == ON { BOOST } else { mode }
}

/// Whether two modes hold a tick back in the same way: boost alone changes nothing of what is known of the lead.
fn alike(before: u8, now: u8) -> bool {
    let waits = |mode: u8| (mode & !HOW != OFF, mode & OURS);
    before != NOTHING && waits(before) == waits(now)
}

/// Whether we make pictures between the engine's from here on.
pub(super) fn generates(ours: bool) {
    antilag::generates(ours);
    // (Where the rule of [`own_lead`] is let go of or taken up again, what the other one knows is of another time.)
    if GENERATES.swap(ours, Relaxed) != ours && super::lead_depth::rests_beside_pictures() {
        tracing::info!("lead: {} (XIAOHU_NATIVE_REFLEX_OWN_LEAD)", if ours { "our own lead rests while we make pictures" } else { "our own lead holds the ticks again" });
        lead::anew();
    }
}

/// We make pictures, or are about to. (As [`api`] has it, whoever else rests.)
pub(super) fn makes_pictures() -> bool {
    GENERATES.load(Relaxed)
}

/// We do now: neither Streamline nor Intel's library, nor nobody.
pub(super) fn ours_generates() -> bool {
    GENERATES.load(Relaxed) && !RESTS.load(Relaxed)
}

/// `XIAOHU_NATIVE_STREAMLINE_OWN_LEAD=1` (off by default): while Streamline holds Reflex, tell the driver behind it to hold nobody so Streamline's
/// sleep returns immediately and `lead.rs` paces ticks instead.
fn streamline_own_lead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_STREAMLINE_OWN_LEAD"))
}

/// The driver behind Streamline was told to hold nobody, and does.
static HOLDS_NOBODY: AtomicBool = AtomicBool::new(false);

/// Whether ticks wait by our own reckoning.
pub(super) fn ours() -> bool {
    ACTIVE.load(Relaxed) && leads(GIVEN.load(Relaxed), BY_STREAMLINE.load(Relaxed), HOLDS_NOBODY.load(Relaxed))
}

/// The same, for a mode that is on. Behind Streamline only once the driver there holds nobody: else a tick would wait twice.
fn leads(given: u8, by_streamline: bool, holds_nobody: bool) -> bool {
    if by_streamline {
        given & !HOW != OFF && holds_nobody
    } else {
        given & OURS != 0
    }
}

fn mode(value: Option<f64>) -> u8 {
    match value {
        None => OFF,
        Some(v) if v >= 1.5 => BOOST,
        Some(v) if v >= 0.5 => ON,
        Some(_) => OFF,
    }
}

/// Streamline is left alone: the driver is told the mode by us from here on.
pub(super) fn anew() {
    GIVEN.store(NOTHING, Release);
}

/// What Streamline generates needs the mode on, whatever the setting says; the setting counts again once nothing is wanted of it.
fn meant(wanted: u8, needed: bool) -> u8 {
    if needed { wanted.max(ON) } else { wanted }
}

/// The switch of the row "Reflex timing": "More fps" is our own rule ([`OWN_LEAD`]), "NVIDIA's own" the driver's sleep.
pub(crate) const TIMING: &str = "XIAOHU_NATIVE_REFLEX_OWN_LEAD";

/// `XIAOHU_NATIVE_REFLEX_OWN_LEAD` (on by itself since 4.3.1; `0`: NVIDIA's sleep): with Reflex "on", without generated pictures and without V-Sync, hold ticks by
/// our own depth rule ([`super::lead_depth`]) instead of NVIDIA's sleep, keeping driver low-latency mode off and latency markers on. Standing in the city on an RTX
/// 4070 (1 January 2027) a frame was 1.07 ms shorter, give or take 0.28, and the card was through 35.5 ms after its tick began, against 33.3 with NVIDIA's and
/// 44.5 with Reflex off. Beside generated pictures, whoever makes
/// them, everything is as without it, until a run has shown that it does no harm there.
pub(super) fn own_lead() -> bool {
    OWN_LEAD.on()
}

/// Whether it is wanted in this run at all, held off just now or not.
pub(super) fn own_lead_there() -> bool {
    OWN_LEAD.on() || OWN_LEAD.is_in_place()
}

/// Whether what our own reckoning knows is of another time, now that somebody else holds the ticks, or the same one otherwise. Not where only the turns of a run
/// change that, or [`super::lead_depth::wins`]: it goes on learning meanwhile ([`super::lead_depth`]).
fn forgets(before: u8, given: u8, turns: bool) -> bool {
    !alike(before, given) && !(turns && before != NOTHING && before & !HOW == given & !HOW)
}

/// Whether [`own_lead`] takes over the wait: only without generated pictures and without V-Sync (`lead_depth` stops holding under V-Sync, while
/// driver `low_latency` would be off).
fn own_active(own: bool, generates: bool, refresh_interval: u32) -> bool {
    own && !generates && refresh_interval == 0
}

/// Whether the setting leaves the ticks to [`own_lead`]: "On" alone. "On + Boost" is the driver's as ever, for our wait goes without boost ([`boosted`]).
fn own_meant(mode: u8) -> bool {
    mode == ON
}

/// Whether [`lead`] (rather than [`hold`]) holds ticks when [`ours`] is active (`hold` acts only while we generate pictures).
pub(super) fn lead_waits(hold_on: bool, generates: bool) -> bool {
    !(hold_on && generates)
}

/// `XIAOHU_NATIVE_REFLEX_LEAD=1` (off by default): use `lead.rs` (with pipeline-aware `FLOOR` and frame-cap awareness) for Reflex `On` without
/// generated pictures, while leaving Reflex `On + Boost` on the driver's wait so clock boost is preserved.
pub(super) fn lead_always() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_REFLEX_LEAD"))
}

/// A mode that is on, and who sees to the wait. While generating frames (or with `own_lead`), both `On` and `On + Boost` use our wait; with
/// `XIAOHU_NATIVE_REFLEX_LEAD=1` without frame generation, only `On` uses our wait so `On + Boost` keeps the driver's clock boost.
fn waited(mode: u8, generates: bool, own_lead: bool, lead_on: bool) -> u8 {
    let ours = match mode {
        ON => generates || own_lead || lead_on,
        BOOST => generates || own_lead,
        _ => false,
    };
    if ours { mode | OURS } else { mode }
}

/// The driver does not know that word: it is not said again.
static NOT_WITHIN: AtomicBool = AtomicBool::new(false);

/// A mode, and whether the driver is to look within a frame too: only where it is the one who holds the ticks.
fn within(mode: u8, asked: bool) -> u8 {
    if asked && mode != OFF && mode & OURS == 0 { mode | WITHIN } else { mode }
}

/// A mode, and whether the driver is to leave our markers aside: as [`within`].
fn plain(mode: u8, asked: bool) -> u8 {
    if asked && mode != OFF && mode & OURS == 0 { mode | PLAIN } else { mode }
}

/// The device whose frames NVIDIA's driver is told of by us; none where nobody is told, or by somebody else.
pub(super) fn device_told() -> Option<usize> {
    if !ACTIVE.load(Relaxed) || BY_STREAMLINE.load(Relaxed) {
        return None;
    }
    API.get()?.as_ref().ok().map(|api| api.device)
}

/// How the ticks are held just now, for the log.
pub(super) fn how() -> String {
    let given = GIVEN.load(Relaxed);
    let words = [(OURS, "the wait is ours"), (WITHIN, "within a frame too"), (PLAIN, "not by our markers")];
    let said: Vec<&str> = words.iter().filter(|(bit, _)| given != NOTHING && given & bit != 0).map(|(_, word)| *word).collect();
    if said.is_empty() { "as ever".into() } else { said.join(", ") }
}

/// Whether the driver is asked for the card's highest clock. Not beside our own wait: asked for it with the low latency mode off, it held pictures back
/// at 3x on an RTX 40, for a minute or two after each menu (v2026.12.26.01; with the mode "on" it did not).
fn boosted(mode: u8, ours: bool) -> bool {
    mode == BOOST && !ours
}

fn api() -> Option<Way> {
    let generates = GENERATES.load(Relaxed);
    // (Nor under a limit of the frame rate: [`super::lead_depth::limited`].)
    let own = own_active(own_lead() && own_meant(WANTED.load(Relaxed)), generates || streamline::needs_reflex(), super::refresh::interval()) && !super::lead_depth::limited() && super::lead_depth::wins();
    let lead_on = lead_always();
    let asked = || lifted(meant(WANTED.load(Relaxed), needed(streamline::needs_reflex(), generates, CHOSEN.load(Relaxed))), LIGHT.load(Relaxed), ACTIVE.load(Relaxed), generates || own || lead_on);
    let wanted = if RESTS.load(Relaxed) { OFF } else { waited(asked(), generates, own, lead_on) };
    let wanted = plain(within(wanted, (MIN_QUEUE.on() || super::lead_depth::gave_up()) && !NOT_WITHIN.load(Relaxed)), UNMARKED.on());
    if GIVEN.load(Acquire) != wanted {
        give(wanted);
    }
    if RESTS.load(Relaxed) {
        return INTELS.lock().unwrap_or_else(PoisonError::into_inner).clone().map(Way::Intel);
    }
    if !ACTIVE.load(Relaxed) {
        return None;
    }
    if BY_STREAMLINE.load(Relaxed) { Some(Way::Streamline) } else { Some(Way::Driver(API.get()?.as_ref().ok()?)) }
}

#[cold]
fn give(wanted: u8) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let before = GIVEN.load(Relaxed);
    if before == wanted {
        return;
    }
    let given = wanted;
    let (wanted, ours) = (given & !HOW, given & OURS != 0);
    let mut looks_within = given & WITHIN != 0;
    let on = wanted != OFF;
    let through = streamline::has_reflex();
    let api = match through {
        true => None,
        false if on => Some(API.get_or_init(load)),
        false => API.get(),
    };
    let active = match api {
        None if through => {
            let answer = streamline::reflex_set(wanted.into());
            let raised = if on && WANTED.load(Relaxed) == OFF { " (its generated pictures need it, so it is on although the setting says off)" } else { "" };
            tracing::info!("Reflex by Streamline: low latency mode {}{raised}, answer {answer}", ["off", "on", "on, with boost"][usize::from(wanted.min(BOOST))]);
            let on = on && answer == 0;
            HOLDS_NOBODY.store(on && streamline_own_lead() && holds_nobody(wanted == BOOST), Relaxed);
            on
        }
        None => {
            HOLDS_NOBODY.store(false, Relaxed);
            false
        }
        Some(Err(why)) => {
            HOLDS_NOBODY.store(false, Relaxed);
            if on {
                tracing::info!("Reflex: not there: {why}");
            }
            false
        }
        Some(Ok(api)) => {
            HOLDS_NOBODY.store(false, Relaxed);
            let boost = boosted(wanted, ours);
            let mut mode = SleepMode {
                version: version::<SleepMode>(),
                // (Its own way to wait would only come on top of ours.)
                low_latency: (on && !ours).into(),
                boost: boost.into(),
                least_us: 0,
                markers: (given & PLAIN == 0).into(),
                least_queue_time: looks_within.into(),
                rest: [0; 30],
            };
            // SAFETY: the renderer's device, and a structure of the version it names.
            let mut answer = unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) };
            if answer != 0 && looks_within {
                // (An older driver has that byte among those that have to be nought.)
                tracing::info!("Reflex: the driver refuses to look within a frame ({answer}): without that (XIAOHU_NATIVE_REFLEX_MIN_QUEUE)");
                NOT_WITHIN.store(true, Relaxed);
                (looks_within, mode.least_queue_time) = (false, 0);
                // SAFETY: as above.
                answer = unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) };
            }
            if answer != 0 {
                tracing::warn!("Reflex: the driver refuses the low latency mode: {answer}");
            } else {
                tracing::info!("Reflex: low latency mode {}{}{}", if boost { "on, with boost" } else if on { "on" } else { "off" }, match (ours, wanted == BOOST) {
                    (true, true) => ", and the wait is ours; boost rests as long",
                    (true, false) => ", and the wait is ours",
                    _ if looks_within => ", and the driver looks within a frame too",
                    _ => "",
                }, if given & PLAIN != 0 { ", and it does not go by our markers" } else { "" });
            }
            on && answer == 0
        }
    };
    if !active {
        forget();
    }
    if on && !active {
        // (Should it be the boost of light frames that is refused: not again before the next ones.)
        LIGHT.store(false, Relaxed);
    }
    if BY_STREAMLINE.swap(through, Relaxed) != through || forgets(before, given, OWN_LEAD.turns() || super::lead_depth::changes_hands()) {
        lead::anew();
    }
    *sleep_guard() = SleepGuard::default();
    ACTIVE.store(active, Relaxed);
    GIVEN.store(given, Release);
}

/// A sleep longer than this is no longer pacing: the whole of a frame at 4 fps.
const LONG_SLEEP: Duration = Duration::from_millis(250);
/// Consecutive long sleeps before the driver sleep is abandoned until mode or frame generation changes.
const LONG_SLEEPS: u32 = 5;

/// `XIAOHU_NATIVE_REFLEX_SLEEP_GUARD=1` (off by default): abandon driver/Streamline pre-tick Reflex sleeps
/// after [`LONG_SLEEPS`] consecutive sleeps exceeding [`LONG_SLEEP`], while keeping latency markers running.
fn sleep_guard_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_REFLEX_SLEEP_GUARD"))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SleepGuard {
    long: u32,
    given_up: bool,
    generating: bool,
}

impl SleepGuard {
    /// Records one completed driver/Streamline sleep. Returns `true` on the sleep that trips bailout.
    fn slept(&mut self, took: Duration) -> bool {
        self.long = if took > LONG_SLEEP { self.long + 1 } else { 0 };
        let give_up = !self.given_up && self.long >= LONG_SLEEPS;
        self.given_up |= give_up;
        give_up
    }

    /// Whether the driver/Streamline sleep may run now; resets when `asked` drops or `generating` toggles.
    fn may_sleep(&mut self, asked: bool, generating: bool) -> bool {
        if !asked || generating != self.generating {
            *self = Self { generating, ..Self::default() };
        }
        asked && !self.given_up
    }
}

fn sleep_guard() -> MutexGuard<'static, SleepGuard> {
    static GUARD: Mutex<SleepGuard> = Mutex::new(SleepGuard { long: 0, given_up: false, generating: false });
    GUARD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Streamline has the mode on, without which it generates nothing; the driver behind it is told to hold nobody, since we do. Its sleep then ends at once.
/// (`boost` rests as long, see [`boosted`].) `false`: it does not, and Streamline's sleep stays the one that waits.
#[cold]
fn holds_nobody(boost: bool) -> bool {
    let Ok(api) = API.get_or_init(load).as_ref().inspect_err(|why| tracing::warn!("Reflex: the wait stays Streamline's: {why}")) else { return false };
    let mut mode = SleepMode { version: version::<SleepMode>(), low_latency: 0, boost: 0, least_us: 0, markers: 1, least_queue_time: 0, rest: [0; 30] };
    // SAFETY: the renderer's device, and a structure of the version it names.
    let answer = unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) };
    if answer == 0 {
        tracing::info!("Reflex: the wait is ours, and the driver holds nobody behind Streamline{}", if boost { "; boost rests as long" } else { "" });
    } else {
        tracing::warn!("Reflex: the wait stays Streamline's: the driver refuses to hold nobody: {answer}");
    }
    answer == 0
}

fn load() -> Result<Api, String> {
    let device = &super::card::get().ok_or("there is no device")?.device;
    // SAFETY: plain queries about the card the device is of.
    let vendor = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(|e| format!("which card it is: {e}"))?;
        let card: IDXGIAdapter1 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).map_err(|e| format!("which card it is: {e}"))?;
        card.GetDesc1().map_err(|e| format!("which card it is: {e}"))?.VendorId
    };
    if vendor != NVIDIA {
        return Err("the card is not NVIDIA's".into());
    }
    let driver = Driver::load().map_err(|why| why.0)?;
    // SAFETY: the driver's functions of these numbers, with their signatures from `nvapi.h`.
    unsafe {
        Ok(Api {
            device: device.as_raw() as usize,
            set_sleep_mode: driver.get(SET_SLEEP_MODE).map_err(|why| why.0)?,
            sleep: driver.get(SLEEP).map_err(|why| why.0)?,
            marker: driver.get(SET_LATENCY_MARKER).map_err(|why| why.0)?,
            latency: driver.get(GET_LATENCY).ok(),
        })
    }
}

// ---- The frames' numbers ------------------------------------------------------------------------------------------------------------------

/// The last number given; the first is 1.
static LAST: AtomicU64 = AtomicU64::new(0);

fn number() -> u64 {
    LAST.fetch_add(1, Relaxed) + 1
}

/// The tick that runs, the last one that turned the heaps, and the frame that is built and that nobody draws yet (0: none).
static TICK: AtomicU64 = AtomicU64::new(0);
static TURNED: AtomicU64 = AtomicU64::new(0);
static BUILT: AtomicU64 = AtomicU64::new(0);
/// See [`frame`].
static FRAME: AtomicU64 = AtomicU64::new(0);

/// The number of the frame the card is being fed with now, which is the one in the markers of its present; it stays until the next frame begins.
/// 0: the mode is off, or not there.
#[allow(dead_code)]
pub(crate) fn frame() -> u64 {
    if counts() { FRAME.load(Relaxed) } else { 0 }
}

/// So many frames wait at the most; more are of items that never came.
const POSTED: usize = 4;

/// Numbers, and whether a tick gave them.
struct Submitting {
    posted: VecDeque<(u64, bool)>,
    current: Option<(u64, bool)>,
}

impl Submitting {
    const fn new() -> Submitting {
        Submitting { posted: VecDeque::new(), current: None }
    }

    /// The frame with number `built` is drawn from here on (0: nobody built it).
    fn post(&mut self, built: u64) {
        self.posted.push_back(if built != 0 { (built, true) } else { (number(), false) });
        while self.posted.len() > POSTED {
            self.posted.pop_front();
        }
    }

    fn begin(&mut self) -> u64 {
        let next = self.posted.pop_front().unwrap_or_else(|| (number(), false));
        self.current = Some(next);
        next.0
    }

    /// The number of the present that comes, and whether its frame has begun before.
    fn next(&mut self) -> (u64, bool) {
        let begun = self.current.is_some();
        (self.current.get_or_insert_with(|| (number(), false)).0, begun)
    }

    fn present(&mut self) -> (u64, bool) {
        self.current.take().unwrap_or_else(|| (number(), false))
    }
}

static SUBMITTING: Mutex<Submitting> = Mutex::new(Submitting::new());

fn submitting() -> MutexGuard<'static, Submitting> {
    SUBMITTING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Since the last line: sleeps, their microseconds, the longest; presents with a tick's number, and with one of their own; calls refused.
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// How long a tick was held back lately, in microseconds: each new one counts for a sixteenth.
static LATELY: AtomicU64 = AtomicU64::new(0);
/// Most recent inter-tick sleep for `long frame` when `slow::more()` is enabled.
static SLEEP_EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_SLEEP_AT: AtomicU64 = AtomicU64::new(0);
static LAST_SLEEP_US: AtomicU64 = AtomicU64::new(0);

fn sleep_epoch_us() -> u64 {
    SLEEP_EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

fn record_sleep(us: u64) {
    if !super::slow::more() {
        return;
    }
    LAST_SLEEP_US.store(us, Relaxed);
    LAST_SLEEP_AT.store(sleep_epoch_us() + 1, Release);
}

/// Latest inter-tick pacing sleep within `within` (when >= 1 ms and `slow::more()` is on).
pub(super) fn last_sleep(within: Duration) -> Option<String> {
    if !super::slow::more() {
        return None;
    }
    let at = LAST_SLEEP_AT.load(Acquire);
    if at == 0 {
        return None;
    }
    let age = sleep_epoch_us().saturating_sub(at - 1);
    let us = LAST_SLEEP_US.load(Relaxed);
    (age <= within.as_micros() as u64 && us >= 1_000).then(|| format!("tick sleep {:.1} ms", us as f64 / 1000.0))
}

fn lately(before: u64, slept: u64) -> u64 {
    (before * 15 + slept) / 16
}

/// So many milliseconds each frame waits lately before it begins, while the mode is on. That is where the processor waits for the card then: a
/// frame that has begun finds the card free. (With a limit of frames a second it waits for that too.)
pub(crate) fn holds() -> Option<f32> {
    ACTIVE.load(Relaxed).then(|| LATELY.load(Relaxed) as f32 / 1000.0)
}

fn mark(way: &Way, frame: u64, kind: Kind) {
    let answer = match way {
        Way::Streamline => streamline::mark(frame, kind as u32),
        Way::Intel(latency) => latency.mark(frame, kind as u32),
        Way::Driver(api) => {
            let mut marker = Marker { version: version::<Marker>(), frame, kind: kind as u32, rest: [0; 8] };
            // SAFETY: the renderer's device, and a structure of the version it names.
            unsafe { (api.marker)(api.device as *mut c_void, &mut marker) }
        }
    };
    COUNTS[5].fetch_add((answer != 0).into(), Relaxed);
}

/// Who holds the ticks now, for [`super::delay`].
fn held_by() -> super::delay::By {
    if ours() {
        super::delay::By::Ours
    } else if counts() {
        super::delay::By::Driver
    } else {
        super::delay::By::Nobody
    }
}

/// Of so many of the last frames, by the driver's own clock: milliseconds from the marker of the tick's beginning until the card was through.
fn of_report(frames: &[[u64; 30]]) -> Option<(usize, f64)> {
    let took: Vec<u64> = frames.iter().filter(|f| f[SIMULATION_STARTS] != 0).filter_map(|f| f[CARD_ENDS].checked_sub(f[SIMULATION_STARTS])).filter(|us| (1..500_000).contains(us)).collect();
    (!took.is_empty()).then(|| (took.len(), took.iter().sum::<u64>() as f64 / 1000.0 / took.len() as f64))
}

/// The same, asked of the driver. None where it is not told of the frames by us.
pub(super) fn drivers_delay() -> Option<(usize, f64)> {
    if !ACTIVE.load(Relaxed) || BY_STREAMLINE.load(Relaxed) {
        return None;
    }
    let api = API.get()?.as_ref().ok()?;
    let mut report = Box::new(Report { version: version::<Report>(), frames: [[0; 30]; 64], rest: [0; 32] });
    // SAFETY: the renderer's device, and a structure of the version it names.
    let answer = unsafe { (api.latency?)(api.device as *mut c_void, &mut *report) };
    if answer == 0 { of_report(&report.frames) } else { None }
}

fn tick_begins() {
    let Some(way) = api() else {
        let began = super::slow::more().then(Instant::now);
        // (No driver of NVIDIA's holds anything here. Of these two one at the most does.)
        hold::before_tick();
        antilag::tick();
        if let Some(began) = began {
            record_sleep(began.elapsed().as_micros() as u64);
        }
        return;
    };
    // (Intel's library on a card of AMD's, say: that holds the ticks now.)
    antilag::rests();
    if matches!(way, Way::Driver(_)) {
        super::cadence::tell();
    }
    let guard_on = sleep_guard_on();
    let driver_sleep = !ours() && matches!(way, Way::Streamline | Way::Driver(_));
    // (Asked before the guard is held: Streamline has locks of its own.)
    let generates = guard_on && (GENERATES.load(Relaxed) || streamline::needs_reflex());
    let may_driver_sleep = !guard_on || !driver_sleep || sleep_guard().may_sleep(true, generates);
    let began = Instant::now();
    let (answer, frame) = match &way {
        Way::Intel(latency) => {
            let frame = number();
            (latency.sleep(frame), frame)
        }
        // (Its sleep is told which frame it is for.)
        Way::Streamline => {
            let frame = number();
            if ours() {
                lead::waits(frame);
            }
            let answer = if may_driver_sleep { streamline::reflex_sleep(frame) } else { 0 };
            (answer, frame)
        }
        Way::Driver(_) if ours() => {
            let frame = number();
            // (One of them holds a tick, never both; `hold` acts only while we generate pictures.)
            if lead_waits(hold::on(), ours_generates()) {
                lead::waits(frame);
            }
            (0, frame)
        }
        // SAFETY: the renderer's device.
        Way::Driver(api) => (if may_driver_sleep { unsafe { (api.sleep)(api.device as *mut c_void) } } else { 0 }, number()),
    };
    let sleep_took = began.elapsed();
    if guard_on && driver_sleep && may_driver_sleep && sleep_guard().slept(sleep_took) {
        tracing::warn!(
            through_streamline = matches!(way, Way::Streamline),
            "Reflex: the driver held the update thread for more than {} ms {LONG_SLEEPS} times in a row (the last for {:.0} ms); no more driver sleeps until mode or frame generation changes, markers go on (XIAOHU_NATIVE_REFLEX_SLEEP_GUARD=1)",
            LONG_SLEEP.as_millis(),
            sleep_took.as_secs_f64() * 1e3,
        );
    }
    // (It holds none unless we make the pictures, when the driver holds none.)
    hold::before_tick();
    let slept = began.elapsed().as_micros() as u64;
    record_sleep(slept);
    COUNTS[0].fetch_add(1, Relaxed);
    COUNTS[1].fetch_add(slept, Relaxed);
    COUNTS[2].fetch_max(slept, Relaxed);
    LATELY.store(lately(LATELY.load(Relaxed), slept), Relaxed);
    COUNTS[5].fetch_add((answer != 0).into(), Relaxed);
    TICK.store(frame, Relaxed);
    lead::begins(frame);
    mark(&way, frame, Kind::SimulationStart);
}

fn tick_ends() {
    hold::tick_ends();
    let frame = TICK.swap(0, Relaxed);
    if let Some(api) = api().filter(|_| frame != 0) {
        mark(&api, frame, Kind::SimulationEnd);
    }
}

/// Intel's library wants every part of each frame, also of one that no tick made.
fn untold(way: &Way, frame: u64) {
    if let Way::Intel(latency) = way {
        latency.sleep(frame);
        mark(way, frame, Kind::SimulationStart);
        mark(way, frame, Kind::SimulationEnd);
    }
}

/// The frame heaps turn: the tick has built its frame. (Outside of a tick, and at its second turn, nothing.)
pub(super) fn frame_built() {
    hold::frame_built();
    super::delay::frame_built();
    let frame = TICK.load(Relaxed);
    if frame != 0 && TURNED.swap(frame, Relaxed) != frame {
        lead::built(frame);
        BUILT.store(frame, Relaxed);
    }
}

/// The thread that feeds the card begins a frame.
pub(super) fn submit_begin() {
    hold::submit_begin();
    super::delay::submit_begins();
    let Some(api) = api() else { return };
    let (frame, ticked) = {
        let mut s = submitting();
        (s.begin(), s.current.is_some_and(|(_, ticked)| ticked))
    };
    FRAME.store(frame, Relaxed);
    if !ticked {
        untold(&api, frame);
    }
    mark(&api, frame, Kind::SubmitStart);
}

/// The number the next present will have, for who is told of its frame before it (0: nobody is told of any).
pub(super) fn next_present() -> u64 {
    let Some(way) = api() else { return 0 };
    let (frame, begun) = submitting().next();
    if !begun {
        untold(&way, frame);
        mark(&way, frame, Kind::SubmitStart);
    }
    frame
}

/// Right before the window's present: the frame's number for [`present_end`] (0: the mode is off).
pub(super) fn present_begin() -> u64 {
    antilag::end_of_frame();
    let Some(api) = api() else { return 0 };
    let (frame, ticked) = submitting().present();
    FRAME.store(frame, Relaxed);
    COUNTS[if ticked { 3 } else { 4 }].fetch_add(1, Relaxed);
    mark(&api, frame, Kind::SubmitEnd);
    mark(&api, frame, Kind::PresentStart);
    frame
}

pub(super) fn present_end(frame: u64) {
    if let Some(api) = api().filter(|_| frame != 0) {
        mark(&api, frame, Kind::PresentEnd);
    }
}

/// What was counted since the last line; none while the mode is off.
pub(super) fn line() -> Option<String> {
    let [sleeps, slept, longest, ticked, own, refused] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    counts().then(|| {
        let who = if RESTS.load(Relaxed) { "XeLL" } else { "Reflex" };
        let each = slept as f64 / 1000.0 / sleeps.max(1) as f64;
        format!(
            "{who}: {sleeps} sleeps before a tick, {each:.1} ms each, the longest {:.1} ms; {ticked} presents with a tick's number, {own} with one of their own; {refused} calls refused",
            longest as f64 / 1000.0
        )
    })
}

// ---- What the engine calls ----------------------------------------------------------------------------------------------------------------

static TICKING: AtomicUsize = AtomicUsize::new(0);
static POSTING: AtomicUsize = AtomicUsize::new(0);

/// In place of the engine's tick of the game in play, which reads the pads, moves the world and builds the frame.
extern "system" fn ticking(state: usize) -> usize {
    // SAFETY: what the detour left there: the engine's function, with this signature.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(TICKING.load(Acquire)) };
    tick_begins();
    gap::ticks();
    super::delay::tick_begins(held_by);
    let done = super::tick::timed(|| original(state));
    super::delay::tick_ends();
    tick_ends();
    done
}

/// In place of the engine's function by which the thread that draws begins a frame. `token`: 0 for a new one; one that is shown again has its own, and no
/// beginning on the thread that feeds the card. (The upscaler asks for its resets here: a function's place can be taken once.)
extern "system" fn posting(token: u64) -> u64 {
    // SAFETY: as above.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(POSTING.load(Acquire)) };
    gap::pass(At::Posting);
    super::upscaler::frame_begins();
    let built = BUILT.swap(0, Relaxed);
    hold::frame_posted(token);
    if token == 0 {
        super::delay::posted();
    }
    if token == 0 && counts() {
        lead::drawn(built);
        submitting().post(built);
    }
    gap::pass(At::Posted);
    original(token)
}

/// Without the first there is no sleep, without the second frames have numbers of their own: the game runs either way.
///
/// # Safety
/// `base` is where the program of `hooks` is mapped; nothing of it runs yet.
pub unsafe fn install(base: usize, hooks: &'static Hooks) {
    for (f, ours, original, what) in [
        (&hooks.ingame_tick, ticking as *const () as usize, &TICKING, "the tick of the game"),
        (&hooks.post_frame_token, posting as *const () as usize, &POSTING, "the beginning of a frame that is drawn"),
    ] {
        let Some(f) = f else {
            tracing::warn!("Reflex: {what} is not in the table for this build");
            continue;
        };
        // SAFETY: by contract; the bytes are compared.
        if let Err(e) = unsafe { xiaohu_native_loader::detour(base + f.rva, f.entry, f.rip_relative, ours, original) } {
            tracing::warn!("Reflex: {what} at +{:#x}: {e}", f.rva);
        }
    }
}

/// A tick as the engine has them, whose frame begins to be drawn if `drawn`.
#[cfg(test)]
pub(super) fn a_tick(drawn: bool) {
    tick_begins();
    frame_built();
    tick_ends();
    let built = BUILT.swap(0, Relaxed);
    if drawn && counts() {
        submitting().post(built);
        submit_begin();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_has_three_values_and_is_off_by_itself() {
        assert_eq!([None, Some(0.0), Some(1.0), Some(2.0)].map(mode), [OFF, OFF, ON, BOOST]);
    }

    #[test]
    fn generated_pictures_of_streamlines_need_the_mode_and_leave_boost() {
        assert_eq!([OFF, ON, BOOST].map(|m| meant(m, true)), [ON, ON, BOOST]);
        assert_eq!([OFF, ON, BOOST].map(|m| meant(m, false)), [OFF, ON, BOOST]);
    }

    #[test]
    fn the_wait_is_ours_while_we_make_pictures_and_the_mode_is_on() {
        assert_eq!([OFF, ON, BOOST].map(|m| waited(m, false, false, false)), [OFF, ON, BOOST]);
        assert_eq!([OFF, ON, BOOST].map(|m| waited(m, true, false, false)), [OFF, ON | OURS, BOOST | OURS]);
        assert_eq!([OFF, ON, BOOST].map(|m| waited(m, false, true, false)), [OFF, ON | OURS, BOOST | OURS]);
        assert_eq!([OFF, ON, BOOST].map(|m| waited(m, false, false, true)), [OFF, ON | OURS, BOOST]);
        assert_eq!([OFF, ON, BOOST].map(|m| waited(m, true, false, true)), [OFF, ON | OURS, BOOST | OURS]);
        assert_eq!([OFF, ON, BOOST].map(|m| boosted(m, false)), [false, false, true]);
        assert_eq!([OFF, ON, BOOST].map(|m| boosted(m, true)), [false; 3]);
        assert_eq!([(false, false), (true, false), (false, true), (true, true)].map(|(h, g)| lead_waits(h, g)), [true, true, true, false]);
        assert_eq!([(false, false, 0), (true, false, 0), (true, false, 1), (true, true, 0)].map(|(o, g, r)| own_active(o, g, r)), [false, true, false, false]);
    }

    #[test]
    fn behind_streamline_the_wait_is_ours_only_once_the_driver_holds_nobody() {
        // Without Streamline: follows OURS bit alone.
        assert!(leads(ON | OURS, false, false) && leads(ON | OURS, false, true));
        assert!(!leads(ON, false, true) && !leads(BOOST, false, true) && !leads(OFF, false, true));
        // Behind Streamline: only when active (ON or BOOST) and driver holds nobody.
        assert!(!leads(ON, true, false) && leads(ON, true, true));
        assert!(!leads(BOOST, true, false) && leads(BOOST, true, true));
        assert!(!leads(OFF, true, true) && !leads(OFF | OURS, true, true));
        // Setting OFF lifted to ON by Streamline's need still uses our wait once driver holds nobody.
        assert!(leads(meant(OFF, true), true, true));
    }

    #[test]
    fn light_frames_lift_the_mode_that_is_on_and_no_other() {
        assert_eq!([OFF, ON, BOOST].map(|m| lifted(m, true, true, false)), [OFF, BOOST, BOOST]);
        assert_eq!([(false, true, false), (true, false, false), (true, true, true)].map(|(l, a, g)| lifted(ON, l, a, g)), [ON; 3]);
        assert!(alike(ON, BOOST) && alike(BOOST, ON) && alike(ON | OURS, BOOST | OURS));
        assert!(!alike(NOTHING, ON) && !alike(OFF, ON) && !alike(ON, ON | OURS) && !alike(BOOST, OFF));
    }

    #[test]
    fn the_driver_looks_within_a_frame_only_where_it_holds_the_ticks() {
        assert_eq!([OFF, ON, BOOST, ON | OURS, BOOST | OURS].map(|m| within(m, true)), [OFF, ON | WITHIN, BOOST | WITHIN, ON | OURS, BOOST | OURS]);
        assert_eq!([OFF, ON, BOOST, ON | OURS].map(|m| within(m, false)), [OFF, ON, BOOST, ON | OURS]);
        // It is no mode of its own: the same one goes on, and nothing that is known is of another time.
        assert!(alike(ON, ON | WITHIN) && alike(ON | WITHIN, BOOST) && !alike(OFF, ON | WITHIN) && !alike(ON | WITHIN, ON | OURS));
        assert!(!forgets(ON, ON | WITHIN, false) && !forgets(ON | WITHIN, ON | OURS, true) && forgets(ON | WITHIN, ON | OURS, false));
        assert!(!leads(ON | WITHIN, false, false) && leads(ON | WITHIN, true, true) && !leads(ON | WITHIN, true, false));
        assert!(ON | WITHIN != NOTHING && BOOST | HOW != NOTHING);
        // The byte lies where NVIDIA's header has it, behind the one for markers.
        assert_eq!(std::mem::offset_of!(SleepMode, least_queue_time), 13);
    }

    #[test]
    fn the_driver_leaves_our_markers_aside_only_where_it_holds_the_ticks() {
        assert_eq!([OFF, ON, BOOST, ON | OURS, ON | WITHIN].map(|m| plain(m, true)), [OFF, ON | PLAIN, BOOST | PLAIN, ON | OURS, ON | WITHIN | PLAIN]);
        assert_eq!([OFF, ON, BOOST, ON | OURS].map(|m| plain(m, false)), [OFF, ON, BOOST, ON | OURS]);
        // No mode of its own either, and no bit of another's.
        assert!(alike(ON, ON | PLAIN) && !alike(ON | PLAIN, ON | OURS) && !forgets(ON | WITHIN, ON | PLAIN, false));
        assert!(BOOST | HOW != NOTHING && (ON | BOOST) & HOW == 0 && OURS & WITHIN == 0 && PLAIN & (OURS | WITHIN) == 0);
    }

    #[test]
    fn pictures_of_ours_keep_their_wait_unless_off_was_chosen() {
        // (What the setting says, as the value it has; whether we make pictures; what the ticks get.)
        for (value, generates, is) in [
            (None, false, OFF),
            (None, true, ON | OURS),
            (Some(0.0), true, OFF),
            (Some(1.0), true, ON | OURS),
            (Some(2.0), true, BOOST | OURS),
        ] {
            assert_eq!(waited(meant(mode(value), needed(false, generates, value.is_some())), generates, false, false), is, "{value:?} {generates}");
        }
        // Streamline's need it even so.
        assert_eq!(meant(mode(Some(0.0)), needed(true, false, true)), ON);
    }

    #[test]
    fn on_is_ours_and_on_with_boost_the_drivers() {
        assert_eq!([OFF, ON, BOOST].map(own_meant), [false, true, false]);
        let given = |mode| waited(mode, false, own_active(own_meant(mode), false, 0), false);
        assert_eq!([OFF, ON, BOOST].map(given), [OFF, ON | OURS, BOOST]);
        // So the driver gets boost with the clock.
        assert!(boosted(given(BOOST), given(BOOST) & OURS != 0));
        // Generated pictures and V-Sync are not for it.
        assert!(!own_active(own_meant(ON), true, 0) && !own_active(own_meant(ON), false, 1));
    }

    #[test]
    fn only_a_turn_of_our_own_lead_keeps_what_is_known() {
        // Without turns everything as ever: who holds the ticks changed, so all begins anew.
        assert!(forgets(ON, ON | OURS, false) && forgets(ON | OURS, ON, false) && !forgets(ON, BOOST, false));
        // With turns the driver and we hold them one after the other.
        assert!(!forgets(ON, ON | OURS, true) && !forgets(BOOST | OURS, BOOST, true));
        // The mode itself, or the first word of all, is another time even so.
        assert!(forgets(OFF, ON | OURS, true) && forgets(ON | OURS, OFF, true) && forgets(NOTHING, ON, true) && forgets(NOTHING, ON | OURS, true));
    }

    #[test]
    fn structures_say_their_size_and_lie_as_the_driver_has_them() {
        assert_eq!((version::<SleepMode>(), version::<Marker>()), (0x1_002c, 0x1_0058));
        assert_eq!((std::mem::offset_of!(SleepMode, least_us), std::mem::offset_of!(SleepMode, markers)), (8, 12));
        assert_eq!((std::mem::offset_of!(Marker, frame), std::mem::offset_of!(Marker, kind)), (8, 16));
    }

    #[test]
    fn the_drivers_report_is_read_where_its_header_has_it() {
        assert_eq!((std::mem::offset_of!(Report, frames), version::<Report>()), (8, 0x1_3c28));
        let frame = |starts: u64, ends: u64| {
            let mut f = [0u64; 30];
            (f[SIMULATION_STARTS], f[CARD_ENDS]) = (starts, ends);
            f
        };
        // Empty ones, one that is not through yet, and one that says an hour are none.
        assert_eq!(of_report(&[frame(0, 0), frame(5_000, 0), frame(1_000, 3_600_000_000)]), None);
        assert_eq!(of_report(&[frame(0, 0), frame(1_000, 31_000), frame(17_000, 49_000)]), Some((2, 31.0)));
    }

    #[test]
    fn a_ticks_number_arrives_at_its_present() {
        let mut s = Submitting::new();
        // Two frames on their way: the older one is first.
        s.post(1001);
        s.post(1002);
        assert_eq!((s.begin(), s.present()), (1001, (1001, true)));
        assert_eq!((s.begin(), s.present()), (1002, (1002, true)));
        // Nobody built it, or it never began: a number of its own, each time another.
        s.post(0);
        let own = s.begin();
        assert_eq!(s.present(), (own, false));
        assert!(s.present().0 > own);
        // Who asks for the number before the present gets the one the present has.
        let (next, begun) = s.next();
        assert_eq!((begun, s.next(), s.present()), (false, (next, true), (next, false)));
        // Items that never came are dropped, the oldest first.
        (1..=6).for_each(|n| s.post(2000 + n));
        assert_eq!((s.posted.len(), s.begin()), (POSTED, 2003));
    }

    #[test]
    fn how_long_a_tick_waits_is_known_after_a_while() {
        let after = |frames: usize| (0..frames).fold(0, |before, _| lately(before, 37_000));
        assert!((2_000..3_000).contains(&after(1)) && after(100) > 35_000 && after(1000) <= 37_000);
    }

    #[test]
    fn heaps_that_turn_outside_of_a_tick_build_nothing() {
        frame_built();
        assert_eq!(BUILT.load(Relaxed), 0);
        TICK.store(7, Relaxed);
        frame_built();
        assert_eq!(BUILT.swap(0, Relaxed), 7);
        frame_built();
        assert_eq!(BUILT.load(Relaxed), 0, "its second turn");
        TICK.store(0, Relaxed);
        assert_eq!(frame(), 0, "the mode is off");
    }

    #[test]
    fn reflex_sleep_guard_defaults_off_and_bails_out_only_on_repeated_hangs() {
        if std::env::var_os("XIAOHU_NATIVE_REFLEX_SLEEP_GUARD").is_none() {
            assert!(!sleep_guard_on());
        }
        let mut guard = SleepGuard::default();
        for i in 0..50_000u64 {
            assert!(!guard.slept(Duration::from_micros(i % 250_001)));
        }
        assert_eq!(guard, SleepGuard::default());
        for _ in 0..20 {
            for _ in 1..LONG_SLEEPS {
                assert!(!guard.slept(Duration::from_secs(2)));
            }
            assert!(!guard.slept(LONG_SLEEP), "exact boundary is not over");
            assert!(!guard.given_up);
        }
        let said: Vec<bool> = (0..LONG_SLEEPS + 2).map(|_| guard.slept(Duration::from_millis(251))).collect();
        assert_eq!(said.iter().position(|&s| s), Some(LONG_SLEEPS as usize - 1));
        assert_eq!(said.iter().filter(|&&s| s).count(), 1);
        assert!(guard.given_up);
        assert!(!guard.slept(Duration::ZERO) && guard.given_up);
    }

    #[test]
    fn reflex_sleep_guard_resets_when_mode_or_frame_generation_changes() {
        let mut guard = SleepGuard::default();
        assert!(guard.may_sleep(true, true) && !guard.may_sleep(false, true));
        let hang = |guard: &mut SleepGuard, generating| {
            for _ in 0..LONG_SLEEPS {
                assert!(guard.may_sleep(true, generating));
                guard.slept(Duration::from_secs(1));
            }
            assert!(!guard.may_sleep(true, generating) && !guard.may_sleep(true, generating));
        };
        hang(&mut guard, true);
        assert!(!guard.may_sleep(false, false));
        assert!(guard.may_sleep(true, true));
        hang(&mut guard, true);
        assert!(guard.may_sleep(true, false));
        hang(&mut guard, false);
        assert!(guard.may_sleep(true, true));
    }
}
