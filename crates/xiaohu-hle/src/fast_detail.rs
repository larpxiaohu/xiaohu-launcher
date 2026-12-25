//! `XIAOHU_FAST_DETAIL` (off): less object detail while driving fast.
//!
//! The title reads its world LOD scale (`object_detail_distance`) and the size
//! under which small objects are left out from two globals, every frame, when it
//! prepares the frame's views. Here the scale goes down with speed, from the
//! usual at [`SLOW_KMH`] to [`LOWEST`] of it at [`FAST_KMH`], and comes back
//! within about three seconds. Nothing goes through the settings' hand-over,
//! which would start the frame's history anew.
//!
//! Full detail always: on foot, in the air, while aiming, in a cutscene or a
//! cinematic camera (the title itself takes no less than 1 there), in menus,
//! while the camera looks aside, and whenever the moment is not known.
//!
//! - `0`: off, nothing is read or written.
//! - `1`: object detail distance (buildings, props, plants).
//! - `2`: small objects vanish a little sooner too.
//!
//! Vehicles' own bias (`vehicle_lod_bias`) is left alone: the title works some
//! switch distances out from it once, when a model has loaded, and would keep
//! those of a fast moment for good.

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use xiaohu_gpu::moment::{self, Moment, Ramp};

const SWITCH: &str = "XIAOHU_FAST_DETAIL";

const SLOW_KMH: f32 = 40.0;
const FAST_KMH: f32 = 120.0;
/// The part of the usual detail distance left at full speed.
const LOWEST: f32 = 0.7;
/// Up to so many degrees off the way of travel the camera looks ahead, and
/// from the second on aside: full detail. In between a part of the way.
const AHEAD_DEGREES: f32 = 25.0;
const ASIDE_DEGREES: f32 = 45.0;
/// Seconds for the whole way down and up, and the change not worth making.
const DOWN_SECONDS: f32 = 1.5;
const UP_SECONDS: f32 = 3.0;
const DEAD: f32 = 0.05;
/// So many times faster back up when the player aims. (In a cutscene, a menu or
/// Photo Mode it is back at once: [`stepped`].)
const HURRY: f32 = 3.0;
/// As the settings menu's own limits for the two values.
const DETAIL_LIMITS: [f32; 2] = [0.15, 4.0];
const SMALL_LIMITS: [f32; 2] = [0.0, 4.0];
/// Lines in the log about a stretch driven fast.
const LINES: u32 = 16;

/// Where the title keeps the two values (0: not known, nothing is done).
static DETAIL_AT: AtomicUsize = AtomicUsize::new(0);
static SMALL_AT: AtomicUsize = AtomicUsize::new(0);

fn level_of(value: Option<&str>) -> u8 {
    match value.map(|v| xiaohu_core::switch::unquoted(v.trim()).trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => 1,
        Some("2") => 2,
        _ => 0,
    }
}

/// The menu's "Less detail while driving fast": 0 off, 1 on, or never chosen
/// there (the switch decides).
static ASKED: AtomicU8 = AtomicU8::new(NOT_ASKED);
const NOT_ASKED: u8 = u8::MAX;
/// Where the two values are, once [`install`] knows.
static KNOWN: OnceLock<(usize, usize)> = OnceLock::new();

/// What the switch says, read once; `None`: nothing.
fn said() -> Option<u8> {
    static SAID: OnceLock<Option<u8>> = OnceLock::new();
    *SAID.get_or_init(|| {
        std::env::var(SWITCH).ok().filter(|v| !v.trim().is_empty()).map(|value| level_of(Some(value.as_str())))
    })
}

/// The level in force: the menu's, and 2 stays 2 when it is turned on there.
/// While the brain wants less detail (`xiaohu_gpu::brain`) it is on, unless the
/// player himself has turned it off, there or by the switch.
fn level() -> u8 {
    in_force(ASKED.load(Ordering::Relaxed), said(), xiaohu_gpu::brain::cuts_detail())
}

fn in_force(asked: u8, said: Option<u8>, brain: bool) -> u8 {
    match (asked, said) {
        (NOT_ASKED, Some(said)) => said,
        (NOT_ASKED, None) => u8::from(brain || xiaohu_core::menu_defaults::FAST_DETAIL),
        (0, _) => 0,
        (_, said) => said.unwrap_or(0).max(1),
    }
}

/// Turns it on or off, also while the title runs. Off, the detail is back
/// within the usual seconds ([`frame`] goes on and gives it back).
pub fn ask(on: bool) {
    if ASKED.swap(u8::from(on), Ordering::Relaxed) == u8::from(on) {
        return;
    }
    tracing::info!(on, "fast detail ({SWITCH}), as the settings have it");
    start();
}

/// Begins to hold the title's values, if the switch is on and they are known.
fn start() {
    let level = level();
    let Some(&(detail_at, small_at)) = KNOWN.get() else { return };
    if level == 0 {
        return;
    }
    moment::want();
    if level >= 2 {
        SMALL_AT.store(small_at, Ordering::Relaxed);
    }
    if DETAIL_AT.swap(detail_at, Ordering::AcqRel) == 0 {
        tracing::info!(
            "{SWITCH}={level}: object detail down to {:.0}% between {SLOW_KMH} and {FAST_KMH} km/h{}",
            LOWEST * 100.0,
            if level >= 2 { ", small objects with it" } else { "" }
        );
    }
}

/// Before the title runs: where its two values are. Nothing is done with them
/// until the switch is on.
/// `each_frame`: whether the title's frame calls [`frame`].
pub fn install(detail_at: usize, small_at: usize, each_frame: bool) {
    if !each_frame {
        if level() != 0 {
            tracing::warn!("{SWITCH}: the title's frame is not watched, detail stays as it is");
        }
        return;
    }
    let _ = KNOWN.set((detail_at, small_at));
    start();
}

/// Whether [`frame`] holds the title's object detail distance: from the first
/// time the switch is on, for the rest of the run.
pub(crate) fn on() -> bool {
    if DETAIL_AT.load(Ordering::Relaxed) == 0 && xiaohu_gpu::brain::cuts_detail() && level() != 0 {
        start();
    }
    DETAIL_AT.load(Ordering::Relaxed) != 0
}

/// The part of the usual detail this moment asks for.
fn wanted(moment: Option<Moment>) -> f32 {
    let Some(m) = moment else { return 1.0 };
    if !m.playing || !m.vehicle || m.aircraft || m.cinematic || m.zoomed || m.jumped {
        return 1.0;
    }
    // Without a camera nobody knows where the player looks.
    let Some(off) = m.look_off else { return 1.0 };
    let fast = ((m.kmh() - SLOW_KMH) / (FAST_KMH - SLOW_KMH)).clamp(0.0, 1.0);
    let ahead = ((ASIDE_DEGREES - off) / (ASIDE_DEGREES - AHEAD_DEGREES)).clamp(0.0, 1.0);
    1.0 - (1.0 - LOWEST) * fast * ahead
}

/// Whether full detail is wanted soon rather than unseen.
fn hurries(moment: Option<Moment>) -> bool {
    moment.is_some_and(|m| m.zoomed || m.cinematic || !m.playing)
}

/// The part of the usual detail for this frame. Whole at once where the title
/// is left to its own way (`xiaohu_gpu::guard`): a cutscene, a menu, Photo Mode.
fn stepped(ramp: &mut Ramp, own_way: bool, goal: f32, dt: f32) -> f32 {
    if own_way { ramp.snap_high() } else { ramp.step(goal, dt) }
}

/// One value of the title's that is held at a part of what it would be.
///
/// The usual value is the one found there, as long as it is not ours: the
/// title's settings write it whenever they are applied, and then that is the
/// usual one from there on.
#[derive(Clone, Copy, Debug, Default)]
struct Held {
    usual: f32,
    wrote: Option<u32>,
}

impl Held {
    /// What to write over `found`, if anything. `asked`: the usual value the
    /// layer's own option asks for. `factor` 1 gives the usual value back.
    fn next(&mut self, found: f32, asked: Option<f32>, factor: f32, limits: [f32; 2]) -> Option<f32> {
        if self.wrote != Some(found.to_bits()) {
            self.usual = found;
            self.wrote = None;
        }
        if let Some(asked) = asked {
            self.usual = asked;
        }
        if !self.usual.is_finite() || self.usual <= 0.0 {
            return None;
        }
        let value = if factor == 1.0 {
            self.usual
        } else {
            // A usual value outside the limits is the player's own: not moved
            // the other way by them.
            let limits = [limits[0].min(self.usual), limits[1].max(self.usual)];
            (self.usual * factor).clamp(limits[0], limits[1])
        };
        if value.to_bits() == found.to_bits() {
            return None;
        }
        self.wrote = (factor != 1.0).then_some(value.to_bits());
        Some(value)
    }

    /// # Safety
    /// `at` is a `f32` global of the title's, or 0 for none.
    unsafe fn hold(&mut self, at: usize, asked: Option<f32>, factor: f32, limits: [f32; 2]) {
        if at == 0 {
            return;
        }
        // SAFETY: the caller's; aligned and of the width the title uses.
        unsafe {
            let found = (at as *const f32).read_volatile();
            if let Some(value) = self.next(found, asked, factor, limits) {
                (at as *mut f32).write_volatile(value);
            }
        }
    }
}

struct State {
    ramp: Ramp,
    /// The usual distance the layer's options asked for in the last frame.
    asked: Option<f32>,
    detail: Held,
    small: Held,
    last: Option<Instant>,
    lowered: bool,
    lowest: f32,
    said: u32,
}

impl State {
    const fn new() -> Self {
        State {
            ramp: Ramp::new(LOWEST, 1.0, DOWN_SECONDS, UP_SECONDS, DEAD),
            asked: None,
            detail: Held { usual: 0.0, wrote: None },
            small: Held { usual: 0.0, wrote: None },
            last: None,
            lowered: false,
            lowest: 1.0,
            said: 0,
        }
    }

    /// Writes the usual values back where ours stand; whether any did.
    ///
    /// # Safety
    /// Each place is a `f32` global of the title's, or 0 for none.
    unsafe fn give_back(&mut self, detail_at: usize, small_at: usize) -> bool {
        if self.detail.wrote.is_none() && self.small.wrote.is_none() {
            return false;
        }
        self.ramp.snap_high();
        // SAFETY: the caller's.
        unsafe {
            self.detail.hold(detail_at, self.asked, 1.0, DETAIL_LIMITS);
            self.small.hold(small_at, None, 1.0, SMALL_LIMITS);
        }
        true
    }
}

static STATE: Mutex<State> = Mutex::new(State::new());

/// Gives the usual values back now, from the thread that asks: for a pause or
/// Photo Mode in which the title's frame does not call [`frame`].
pub(crate) fn give_back() {
    let detail_at = DETAIL_AT.load(Ordering::Acquire);
    if detail_at == 0 {
        return;
    }
    // Taken: the title's frame is in [`frame`], which does the same.
    let Ok(mut state) = STATE.try_lock() else { return };
    // SAFETY: `install` got the addresses from the table of this very build.
    if unsafe { state.give_back(detail_at, SMALL_AT.load(Ordering::Relaxed)) } {
        xiaohu_gpu::brain::note_detail(1.0);
    }
}

/// One frame of the title, while [`on`]: `asked` is the object detail distance
/// the layer's own options ask for (`None`: the title's).
pub(crate) fn frame(asked: Option<f32>) {
    // Two frames at once do not happen; if they did, one is enough.
    let Ok(mut state) = STATE.try_lock() else { return };
    let state = &mut *state;
    state.asked = asked;
    let at = Instant::now();
    let dt = state.last.replace(at).map_or(0.0, |last| at.duration_since(last).as_secs_f32());
    let moment = moment::now();
    let dt = if hurries(moment) { dt.min(0.1 / HURRY) * HURRY } else { dt };
    let goal = if level() == 0 { 1.0 } else { wanted(moment) };
    let factor = stepped(&mut state.ramp, xiaohu_gpu::guard::own_way_in_tick(), goal, dt);
    // SAFETY: `install` got the addresses from the table of this very build.
    unsafe {
        // The load governor's part of the same value: the lower one counts.
        let part = factor.min(xiaohu_gpu::load_governor::detail());
        state.detail.hold(DETAIL_AT.load(Ordering::Acquire), asked, part, DETAIL_LIMITS);
        state.small.hold(SMALL_AT.load(Ordering::Relaxed), None, 1.0 / factor, SMALL_LIMITS);
    }
    xiaohu_gpu::brain::note_detail(factor);
    state.lowest = state.lowest.min(factor);
    let lowered = factor < 1.0;
    if lowered != state.lowered {
        state.lowered = lowered;
        if state.said < LINES {
            state.said += 1;
            if lowered {
                tracing::info!("fast detail: going down, {:.0} km/h", moment.map_or(0.0, |m| m.kmh()));
            } else {
                tracing::info!("fast detail: full again, was down to {:.0}%", state.lowest * 100.0);
            }
        }
        if !lowered {
            state.lowest = 1.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At the wheel of a car, looking ahead.
    fn at(kmh: f32) -> Moment {
        Moment {
            speed: kmh / 3.6,
            look_off: Some(5.0),
            playing: true,
            vehicle: true,
            drives: true,
            ..Moment::default()
        }
    }

    #[test]
    fn the_switch_has_three_levels() {
        for off in [None, Some("0"), Some(""), Some("off"), Some("3")] {
            assert_eq!(level_of(off), 0, "{off:?}");
        }
        assert_eq!(level_of(Some(" on ")), 1);
        assert_eq!(level_of(Some("1")), 1);
        assert_eq!(level_of(Some("2")), 2);
    }

    #[test]
    fn the_menu_goes_over_the_switch_and_keeps_its_second_level() {
        for brain in [false, true] {
            for said in 0..=2 {
                assert_eq!(in_force(NOT_ASKED, Some(said), brain), said);
                assert_eq!(in_force(0, Some(said), brain), 0);
            }
            assert_eq!(in_force(0, None, brain), 0, "turned off in the menu");
            assert_eq!([0, 1, 2].map(|said| in_force(1, Some(said), brain)), [1, 1, 2]);
            assert_eq!(in_force(1, None, brain), 1);
        }
    }

    /// The brain (`xiaohu_gpu::brain`) has it only where the player said nothing.
    #[test]
    fn a_chosen_off_wins_over_the_brain() {
        assert_eq!(in_force(NOT_ASKED, None, true), 1);
        assert_eq!(in_force(NOT_ASKED, None, false), u8::from(xiaohu_core::menu_defaults::FAST_DETAIL));
        assert_eq!(in_force(NOT_ASKED, Some(0), true), 0);
        assert_eq!(in_force(0, None, true), 0);
    }

    #[test]
    fn detail_goes_down_with_speed() {
        assert_eq!(wanted(Some(at(0.0))), 1.0);
        assert_eq!(wanted(Some(at(39.0))), 1.0);
        assert!((wanted(Some(at(80.0))) - 0.85).abs() < 1e-3);
        assert!((wanted(Some(at(120.0))) - LOWEST).abs() < 1e-3);
        assert!((wanted(Some(at(250.0))) - LOWEST).abs() < 1e-6);
    }

    #[test]
    fn full_detail_wherever_the_player_may_look_closely() {
        assert_eq!(wanted(None), 1.0);
        let fast = at(150.0);
        for m in [
            Moment { vehicle: false, drives: false, ..fast },
            Moment { aircraft: true, ..fast },
            Moment { cinematic: true, ..fast },
            Moment { zoomed: true, ..fast },
            Moment { playing: false, ..fast },
            Moment { jumped: true, ..fast },
            Moment { look_off: None, ..fast },
            Moment { look_off: Some(60.0), ..fast },
            Moment { look_off: Some(180.0), ..fast },
        ] {
            assert_eq!(wanted(Some(m)), 1.0, "{m:?}");
        }
        assert!((wanted(Some(Moment { look_off: Some(35.0), ..fast })) - 0.85).abs() < 1e-3);
        assert!(hurries(Some(Moment { zoomed: true, ..fast })) && !hurries(Some(fast)) && !hurries(None));
    }

    #[test]
    fn it_is_down_in_a_second_and_a_half_and_back_in_three() {
        let mut ramp = Ramp::new(LOWEST, 1.0, DOWN_SECONDS, UP_SECONDS, DEAD);
        let mut frames = 0;
        while ramp.step(wanted(Some(at(130.0))), 0.025) > LOWEST {
            frames += 1;
            assert!(frames < 65);
        }
        assert!(frames > 50);
        frames = 0;
        while ramp.step(wanted(Some(at(10.0))), 0.025) < 1.0 {
            frames += 1;
            assert!(frames < 125);
        }
        assert!(frames > 110);
        // A little faster and slower at a steady speed moves nothing.
        let mut ramp = Ramp::new(LOWEST, 1.0, DOWN_SECONDS, UP_SECONDS, DEAD);
        for _ in 0..100 {
            ramp.step(wanted(Some(at(90.0))), 0.025);
        }
        let steady = ramp.now();
        for kmh in [95.0, 85.0, 99.0, 80.0] {
            assert_eq!(ramp.step(wanted(Some(at(kmh))), 0.025), steady);
        }
    }

    /// One frame of a cutscene, a menu or Photo Mode and three: whole detail in
    /// each, and behind them down again as slowly as ever.
    #[test]
    fn a_cutscene_has_whole_detail_from_its_first_frame() {
        for trip in [1, 3] {
            let mut ramp = Ramp::new(LOWEST, 1.0, DOWN_SECONDS, UP_SECONDS, DEAD);
            for _ in 0..100 {
                stepped(&mut ramp, false, wanted(Some(at(130.0))), 0.025);
            }
            assert_eq!(ramp.now(), LOWEST);
            for _ in 0..trip {
                assert_eq!(stepped(&mut ramp, true, wanted(Some(at(130.0))), 0.025), 1.0);
            }
            let next = stepped(&mut ramp, false, wanted(Some(at(130.0))), 0.025);
            assert!(next < 1.0 && next > 0.99, "{next}");
        }
    }

    #[test]
    fn the_usual_value_is_kept_and_given_back() {
        let mut held = Held::default();
        assert_eq!(held.next(1.0, None, 1.0, DETAIL_LIMITS), None, "nothing to do, nothing written");
        assert_eq!(held.next(1.0, None, 0.75, DETAIL_LIMITS), Some(0.75));
        assert_eq!(held.next(0.75, None, 0.75, DETAIL_LIMITS), None);
        assert_eq!(held.next(0.75, None, 0.5, DETAIL_LIMITS), Some(0.5));
        // The title's settings were applied: a new usual value.
        assert_eq!(held.next(2.0, None, 0.5, DETAIL_LIMITS), Some(1.0));
        assert_eq!(held.next(1.0, None, 1.0, DETAIL_LIMITS), Some(2.0));
        assert_eq!(held.next(2.0, None, 1.0, DETAIL_LIMITS), None);
        // The layer's own option is the usual value, also at full detail.
        assert_eq!(held.next(1.0, Some(0.8), 1.0, DETAIL_LIMITS), Some(0.8));
        assert_eq!(held.next(0.8, Some(0.8), 0.5, DETAIL_LIMITS), Some(0.4));
        assert_eq!(held.next(0.4, Some(0.8), 1.0, DETAIL_LIMITS), Some(0.8));
        // The title's 0 while it starts a part anew is not ours to change.
        assert_eq!(held.next(0.0, None, 0.7, DETAIL_LIMITS), None);
        // A value beyond the limits is not pulled to them.
        assert_eq!(held.next(0.125, None, 0.5, DETAIL_LIMITS), None);
    }

    /// A pause or Photo Mode in which the title's frame stands still: the
    /// render thread gives the usual values back, once, and the next drive
    /// goes down from there.
    #[test]
    fn lowered_values_go_back_without_a_frame_of_the_title() {
        let mut cells = [1.0f32, 0.2];
        let [detail, small] = [0, 1].map(|i: usize| std::ptr::addr_of_mut!(cells[i]));
        // SAFETY: two f32 of this test.
        let read = || unsafe { [detail.read_volatile(), small.read_volatile()] };
        let mut state = State::new();
        // SAFETY: as above.
        unsafe {
            assert!(!state.give_back(detail as usize, small as usize), "nothing of ours there");
            assert_eq!(read(), [1.0, 0.2]);
            for asked in [None, Some(0.8)] {
                state.asked = asked;
                state.detail.hold(detail as usize, asked, 0.5, DETAIL_LIMITS);
                state.small.hold(small as usize, None, 2.0, SMALL_LIMITS);
                assert_eq!(read(), [asked.unwrap_or(1.0) * 0.5, 0.4]);
                assert!(state.give_back(detail as usize, small as usize));
                assert_eq!(read(), [asked.unwrap_or(1.0), 0.2]);
                assert_eq!(state.ramp.now(), 1.0);
                assert!(!state.give_back(detail as usize, small as usize));
            }
        }
    }

    #[test]
    fn the_values_are_written_where_the_title_reads_them() {
        let mut cell = 1.0f32;
        let place = std::ptr::addr_of_mut!(cell);
        let mut held = Held::default();
        // SAFETY: a f32 of this test; 0 is none.
        unsafe {
            held.hold(place as usize, None, 0.5, DETAIL_LIMITS);
            assert_eq!(place.read_volatile(), 0.5);
            held.hold(place as usize, None, 1.0, DETAIL_LIMITS);
            assert_eq!(place.read_volatile(), 1.0);
            held.hold(0, None, 0.5, DETAIL_LIMITS);
        }
    }
}
