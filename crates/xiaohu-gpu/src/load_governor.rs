//! `XIAOHU_LOAD_GOVERNOR` (off by default): while the card needs longer for a
//! frame than it should, give up step by step what is hardest to see, and take
//! it back when there is room.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! The steps ([`LEVELS`]), by what they win against what one sees:
//!
//! 1. Work the title made for 30 frames a second runs 30 times a second: the
//!    nets for faces, the check and the turnover of the light caches, the water
//!    while none is in the picture; the puddle map is left out while it would
//!    come out the same.
//! 2. The same at 22 a second. Not the faces: some of their nets step once a
//!    run and would be too slow under the console's rate.
//! 3. to 5. The distance of object detail in three parts, down to 0.76 (props,
//!    fences and parked cars turn simple sooner; 0.75 measured -0.5 ms a frame
//!    at equal draws, -1.1 as it ran). `xiaohu_hle::settings` writes it where
//!    the title reads it each frame, so there is no frame reset.
//!
//! Render size, trees, fog and shadows are not in it: the title takes them only
//! through its frame reset, which is seen, or no gain was measured.
//!
//! It must not swing ([`Governor::step`]): between "too long" and "room" lies a
//! band in which nothing happens, one step at a time, never two within two
//! seconds, and a step is taken back only if what it is worth fits in with half
//! as much again, for three seconds. A step that had to be taken anew soon
//! after makes the next return wait longer.
//!
//! What one could see change (steps 3 to 5) moves only while the camera moves.
//! We cannot tell what stands near it, so a camera at rest counts as one that
//! looks at something near: detail then stays as it is, up or down.
//!
//! In a cutscene, a menu and Photo Mode (`crate::guard`) none of it holds, from
//! their first frame: every rate is the one asked for, the detail is whole, and
//! the waiting starts anew. Behind it the step is the one from before, and the
//! detail goes down again at its slow pace.

use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::moment::Ramp;

/// Work with a rate of its own switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    Faces,
    LightCheck,
    LightCache,
    Water,
}

/// The switch of each and its alias.
const NAMES: [[&str; 2]; 4] = [
    ["XIAOHU_FACE_NET_HZ", "VICTORY_FACE_NET_HZ"],
    ["XIAOHU_LIGHT_CHECK_HZ", "VICTORY_LIGHT_CHECK_HZ"],
    ["XIAOHU_LIGHT_CACHE_HZ", "VICTORY_LIGHT_CACHE_HZ"],
    ["XIAOHU_WATER_UNSEEN_HZ", "VICTORY_WATER_UNSEEN_HZ"],
];

struct Level {
    /// Runs a second for the work above; 0: as its own switch says.
    hz: u32,
    faces_hz: u32,
    /// The part of the title's object detail distance.
    detail: f32,
    /// What the step to this level is worth, in the card's ms a frame
    /// (estimates of the notes on each; detail from a measured pair).
    worth_ms: f32,
}

const LEVELS: [Level; 6] = [
    Level { hz: 0, faces_hz: 0, detail: 1.0, worth_ms: 0.0 },
    Level { hz: 30, faces_hz: 30, detail: 1.0, worth_ms: 0.6 },
    Level { hz: 22, faces_hz: 30, detail: 1.0, worth_ms: 0.25 },
    Level { hz: 22, faces_hz: 30, detail: 0.92, worth_ms: 0.35 },
    Level { hz: 22, faces_hz: 30, detail: 0.84, worth_ms: 0.35 },
    Level { hz: 22, faces_hz: 30, detail: LEAST_DETAIL, worth_ms: 0.35 },
];
const LEAST_DETAIL: f32 = 0.76;

/// Frames a second to hold when neither a number nor a cap says another.
const FPS: f64 = 45.0;
/// A cap over this is no aim for the card.
const CAP_MOST: f64 = 60.0;
/// Too long: over the target by this part, for so many seconds.
const OVER: f32 = 1.03;
const OVER_SECONDS: f32 = 1.0;
/// Room: under this part of the target, with the step back in it.
const ROOM: f32 = 0.98;
const ROOM_SECONDS: f32 = 3.0;
/// What a step is worth counts this much more when it is to come back.
const MARGIN: f32 = 1.5;
/// Never two steps within this time.
const BETWEEN_SECONDS: f32 = 2.0;
/// A step taken anew this soon after its return was returned too early.
const TOO_SOON_SECONDS: f32 = 15.0;
const PATIENCE_MOST: f32 = 8.0;
/// The camera moves: metres or degrees a second.
const MOVES_SPEED: f32 = 0.5;
const MOVES_TURN: f32 = 3.0;

/// A frame as the rule sees it.
#[derive(Debug, Clone, Copy)]
struct Look {
    card_ms: f32,
    target_ms: f32,
    /// The camera moves, in play: detail may change.
    moves: bool,
}

#[derive(Debug, Clone, Copy)]
struct Governor {
    level: usize,
    over: f32,
    room: f32,
    since_step: f32,
    since_return: f32,
    /// How many times longer than [`ROOM_SECONDS`] a return waits.
    patience: f32,
}

impl Governor {
    const fn new() -> Self {
        Self { level: 0, over: 0.0, room: 0.0, since_step: 1e6, since_return: 1e6, patience: 1.0 }
    }

    /// `dt` seconds on. `None`: no frame of the world, nothing is known. The
    /// step taken: 1 down in quality, -1 back, 0 none.
    fn step(&mut self, look: Option<Look>, dt: f32) -> i32 {
        self.since_step = (self.since_step + dt).min(1e6);
        self.since_return = (self.since_return + dt).min(1e6);
        let Some(look) = look else {
            (self.over, self.room) = (0.0, 0.0);
            return 0;
        };
        if self.patience > 1.0 && self.since_step > 60.0 {
            self.patience = 1.0;
        }
        let too_long = look.card_ms > look.target_ms * OVER;
        let back = LEVELS[self.level].worth_ms * MARGIN;
        let fits = self.level > 0 && look.card_ms + back < look.target_ms * ROOM;
        self.over = if too_long { self.over + dt } else { 0.0 };
        self.room = if fits { self.room + dt } else { 0.0 };
        if self.since_step < BETWEEN_SECONDS {
            return 0;
        }
        if self.over >= OVER_SECONDS && self.level + 1 < LEVELS.len() && may(self.level, self.level + 1, look.moves) {
            if self.since_return < TOO_SOON_SECONDS {
                self.patience = (self.patience * 2.0).min(PATIENCE_MOST);
            }
            self.moved(self.level + 1);
            return 1;
        }
        if self.room >= ROOM_SECONDS * self.patience && may(self.level, self.level - 1, look.moves) {
            self.moved(self.level - 1);
            self.since_return = 0.0;
            return -1;
        }
        0
    }

    fn moved(&mut self, level: usize) {
        self.level = level;
        (self.over, self.room, self.since_step) = (0.0, 0.0, 0.0);
    }
}

/// Whether the step may be taken: one that changes detail, only while the
/// camera moves.
fn may(from: usize, to: usize, moves: bool) -> bool {
    moves || LEVELS[from].detail == LEVELS[to].detail
}

/// Reads the switch: `1` (or `on`) for the player's cap or 45 frames a second,
/// a number from 20 to 144 for that many. `Some(None)`: on without a number.
fn parse(raw: &str) -> Option<Option<f64>> {
    let raw = raw.trim().to_ascii_lowercase();
    if matches!(raw.as_str(), "1" | "on" | "true" | "yes") {
        return Some(None);
    }
    raw.parse::<f64>().ok().filter(|fps| (20.0..=144.0).contains(fps)).map(Some)
}

fn asked() -> Option<Option<f64>> {
    static ASKED: OnceLock<Option<Option<f64>>> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let raw = std::env::var("XIAOHU_LOAD_GOVERNOR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| xiaohu_core::menu_defaults::LOAD_GOVERNOR.then(|| "1".to_owned()))?;
        let asked = parse(&raw);
        match asked {
            Some(fps) => tracing::info!(?fps, "load governor: on (XIAOHU_LOAD_GOVERNOR; no number: the cap, or 45 frames a second)"),
            None => tracing::info!(value = raw.as_str(), "load governor: off (XIAOHU_LOAD_GOVERNOR)"),
        }
        asked
    })
}

/// Whether the switch is on. (With the brain on it stands back all the same:
/// [`frame`].)
pub fn on() -> bool {
    asked().is_some()
}

/// Asks for the moment if the switch is on. Once, before the title runs.
pub fn init() {
    if on() {
        crate::moment::want();
    }
}

/// The card's time a frame to hold, in ms.
fn target_ms(asked: Option<f64>, cap: Option<f64>) -> f32 {
    (1000.0 / asked.or(cap.map(|c| c.min(CAP_MOST))).unwrap_or(FPS)) as f32
}

/// The level in force and the part of the detail distance, `f32` bits.
static LEVEL: AtomicU8 = AtomicU8::new(0);
static DETAIL: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// The part of the title's object detail distance to use now; 1 when off.
#[inline]
pub fn detail() -> f32 {
    f32::from_bits(DETAIL.load(Relaxed))
}

/// Whether work of no use to the picture is left out now, asked for or not.
pub fn spares() -> bool {
    (LEVEL.load(Relaxed) > 0 && !crate::guard::own_way()) || crate::brain::rests()
}

fn rate_at(level: usize, who: Work, asked: Option<u32>) -> Option<u32> {
    let level = &LEVELS[level.min(LEVELS.len() - 1)];
    let most = if who == Work::Faces { level.faces_hz } else { level.hz };
    if most == 0 { asked } else { Some(asked.map_or(most, |hz| hz.min(most))) }
}

/// Whether the player's own switch for `who` says something else than a rate:
/// then it stays off.
fn told_off(who: Work) -> bool {
    static OFF: OnceLock<[bool; 4]> = OnceLock::new();
    OFF.get_or_init(|| {
        NAMES.map(|names| names.iter().any(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty())))
    })[who as usize]
}

/// How often a second `who` runs now, where its own switch `asked` for this;
/// `None`: every frame.
pub fn rate(who: Work, asked: Option<u32>) -> Option<u32> {
    // The brain's rate, unless the player's own switch says anything.
    if asked.is_none()
        && let Some(hz) = crate::brain::rate(who)
        && !told_off(who)
    {
        return Some(hz);
    }
    let level = LEVEL.load(Relaxed);
    if level == 0 || (asked.is_none() && told_off(who)) {
        return asked;
    }
    // The faces are queued in the game tick, ahead of the frame they are in.
    let own_way = if who == Work::Faces { crate::guard::own_way_in_tick() } else { crate::guard::own_way() };
    if own_way {
        return asked;
    }
    rate_at(usize::from(level), who, asked)
}

/// What the log line of the last seconds says.
#[derive(Debug, Default)]
struct Said {
    seconds: f32,
    known: f32,
    card: f32,
    down: u32,
    back: u32,
    /// Seconds in which the card took too long and only the resting camera
    /// kept the detail.
    held: f32,
}

/// The part of the detail distance after this frame; `None`: as it is.
fn detail_now(ramp: &mut Ramp, own_way: bool, moves: bool, goal: f32, dt: f32) -> Option<f32> {
    if own_way {
        return Some(ramp.snap_high());
    }
    // A way half gone waits too while the camera rests.
    moves.then(|| ramp.step(goal, dt))
}

struct State {
    governor: Governor,
    detail: Ramp,
    last: Instant,
    said: Said,
}

/// The frame as the rule sees it. Nothing where our wait for a minimized window lies in
/// it (`waited`): the card is at rest then, and what was taken from the picture would come
/// back in a scene that is too much for it.
fn look_at(moment: Option<crate::moment::Moment>, target_ms: f32, waited: bool) -> Option<Look> {
    moment.filter(|m| !waited && m.playing && !m.jumped && m.card_ms > 0.0).map(|m| Look {
        card_ms: m.card_ms,
        target_ms,
        moves: !m.cinematic && !m.zoomed && (m.speed >= MOVES_SPEED || m.turn >= MOVES_TURN),
    })
}

/// One frame of the title, behind `crate::moment::sample`, on its thread.
pub fn frame() {
    let Some(fps) = asked() else { return };
    static STATE: Mutex<Option<State>> = Mutex::new(None);
    let Ok(mut state) = STATE.try_lock() else { return };
    if crate::brain::governs() {
        // Never two masters: everything goes home at once, and it begins anew
        // when the brain is turned off.
        if state.take().is_some() {
            LEVEL.store(0, Relaxed);
            DETAIL.store(1.0f32.to_bits(), Relaxed);
            tracing::info!("load governor: stands back, the brain is on (XIAOHU_BRAIN)");
        }
        return;
    }
    let at = Instant::now();
    let state = state.get_or_insert_with(|| State {
        governor: Governor::new(),
        // The seconds are for the whole way: about one a step down, three back.
        detail: Ramp::new(LEAST_DETAIL, 1.0, 3.0, 9.0, 0.005),
        last: at,
        said: Said::default(),
    });
    let dt = at.duration_since(std::mem::replace(&mut state.last, at)).as_secs_f32().min(0.1);
    let target = target_ms(fps, crate::frame::asked_fps());
    let own_way = crate::guard::own_way_in_tick();
    let look = look_at(crate::moment::now(), target, own_way || crate::minimised::slowed());
    let step = state.governor.step(look, dt);
    let level = state.governor.level;
    if step != 0 {
        LEVEL.store(level as u8, Relaxed);
    }
    let moves = look.is_some_and(|l| l.moves);
    if let Some(detail) = detail_now(&mut state.detail, own_way, moves, LEVELS[level].detail, dt) {
        DETAIL.store(detail.to_bits(), Relaxed);
    }
    let said = &mut state.said;
    said.seconds += dt;
    if let Some(look) = look {
        said.known += dt;
        said.card += look.card_ms * dt;
        if state.governor.over >= OVER_SECONDS && !look.moves && level + 1 < LEVELS.len() {
            said.held += dt;
        }
    }
    said.down += u32::from(step > 0);
    said.back += u32::from(step < 0);
    if said.seconds >= 5.0 {
        let said = std::mem::take(said);
        if said.known > 0.0 {
            tracing::info!(
                level,
                card_ms = format_args!("{:.1}", said.card / said.known),
                target_ms = format_args!("{target:.1}"),
                detail = format_args!("{:.2}", state.detail.now()),
                down = said.down,
                back = said.back,
                held_s = format_args!("{:.1}", said.held),
                "load governor: 5 s (level 0 everything, 1 and 2 work at 30 and 22 a second, 3 to 5 detail)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 0.022;
    const TARGET: f32 = 22.0;

    fn look(card_ms: f32, moves: bool) -> Option<Look> {
        Some(Look { card_ms, target_ms: TARGET, moves })
    }

    /// Runs `seconds`; the times of the steps and their way.
    fn run(g: &mut Governor, seconds: f32, look: impl Fn(&Governor) -> Option<Look>) -> Vec<(f32, i32)> {
        let mut steps = Vec::new();
        for i in 0..(seconds / DT) as u32 {
            let now = look(g);
            let step = g.step(now, DT);
            if step != 0 {
                steps.push((i as f32 * DT, step));
            }
        }
        steps
    }

    /// The card's time where `load` is that of level 0 and each step is worth
    /// `part` of what the table says.
    fn card(g: &Governor, load: f32, part: f32) -> f32 {
        load - part * LEVELS[..=g.level].iter().map(|l| l.worth_ms).sum::<f32>()
    }

    #[test]
    fn the_switch_is_a_word_or_frames_a_second() {
        assert_eq!(parse(" ON "), Some(None));
        assert_eq!(parse("1"), Some(None));
        assert_eq!(parse("50"), Some(Some(50.0)));
        for off in ["0", "off", "no", "10", "500", "-45", "NaN", "x"] {
            assert_eq!(parse(off), None, "{off}");
        }
    }

    #[test]
    fn the_target_is_the_number_then_the_cap_then_45() {
        assert!((target_ms(None, None) - 22.22).abs() < 0.01);
        assert!((target_ms(None, Some(40.0)) - 25.0).abs() < 0.01);
        assert!((target_ms(None, Some(240.0)) - 16.67).abs() < 0.01);
        assert!((target_ms(Some(50.0), Some(40.0)) - 20.0).abs() < 0.01);
    }

    #[test]
    fn too_long_goes_down_one_step_at_a_time_two_seconds_apart() {
        let mut g = Governor::new();
        let steps = run(&mut g, 30.0, |_| look(30.0, true));
        assert_eq!(steps.len(), LEVELS.len() - 1);
        assert!(steps[0].0 > 0.9);
        assert!(steps.windows(2).all(|w| w[1].0 - w[0].0 >= BETWEEN_SECONDS - 2.0 * DT));
        assert_eq!(g.level, LEVELS.len() - 1);
    }

    #[test]
    fn inside_the_band_nothing_happens() {
        let mut g = Governor::new();
        assert!(run(&mut g, 60.0, |_| look(22.3, true)).is_empty());
        g.moved(2);
        assert!(run(&mut g, 60.0, |_| look(21.8, true)).is_empty());
    }

    #[test]
    fn a_steady_load_settles_and_never_swings() {
        // Steps worth a third of what the table says up to as much as the margin allows.
        for part in [0.3, 0.7, 1.0, 1.4] {
            for load in 0..40 {
                let load = 21.0 + load as f32 * 0.1;
                let mut g = Governor::new();
                run(&mut g, 60.0, |g| look(card(g, load, part), true));
                let later = run(&mut g, 120.0, |g| look(card(g, load, part), true));
                assert!(later.is_empty(), "load {load} part {part}: {later:?}");
            }
        }
    }

    #[test]
    fn with_room_everything_comes_back_after_three_seconds_a_step() {
        let mut g = Governor::new();
        run(&mut g, 30.0, |_| look(30.0, true));
        let steps = run(&mut g, 40.0, |_| look(15.0, true));
        assert_eq!(steps.len(), LEVELS.len() - 1);
        assert!(steps.iter().all(|s| s.1 == -1));
        assert!(steps.windows(2).all(|w| w[1].0 - w[0].0 >= ROOM_SECONDS - 2.0 * DT));
        assert_eq!(g.level, 0);
    }

    #[test]
    fn a_minimized_window_leaves_the_level_where_it_is() {
        let light = crate::moment::Moment { playing: true, card_ms: 9.0, speed: 10.0, ..Default::default() };
        let mut g = Governor::new();
        run(&mut g, 30.0, |_| look(30.0, true));
        let level = g.level;
        assert!(run(&mut g, 60.0, |_| look_at(Some(light), TARGET, true)).is_empty());
        assert_eq!(g.level, level);
        // The same frames in play: there is room.
        assert!(!run(&mut g, 60.0, |_| look_at(Some(light), TARGET, false)).is_empty());
    }

    #[test]
    fn a_step_returned_too_early_makes_the_next_return_wait_longer() {
        let mut g = Governor::new();
        run(&mut g, 1.5, |_| look(30.0, true));
        assert_eq!(g.level, 1);
        assert_eq!(run(&mut g, 4.0, |_| look(15.0, true)).len(), 1);
        assert_eq!(run(&mut g, 2.5, |_| look(30.0, true)).len(), 1);
        assert_eq!(g.level, 1);
        assert!(run(&mut g, 5.5, |_| look(15.0, true)).is_empty());
        assert_eq!(run(&mut g, 1.0, |_| look(15.0, true)).len(), 1);
    }

    #[test]
    fn a_camera_at_rest_never_sees_detail_change() {
        let mut g = Governor::new();
        run(&mut g, 60.0, |_| look(30.0, false));
        assert_eq!(g.level, 2, "what cannot be seen may go");
        run(&mut g, 1.0, |_| look(30.0, true));
        assert_eq!(g.level, 3);
        run(&mut g, 60.0, |_| look(12.0, false));
        assert_eq!(g.level, 3, "nor back");
        run(&mut g, 60.0, |_| look(12.0, true));
        assert_eq!(g.level, 0);
    }

    #[test]
    fn a_menu_or_a_load_starts_the_waiting_anew() {
        let mut g = Governor::new();
        for _ in 0..20 {
            assert!(run(&mut g, 0.8, |_| look(30.0, true)).is_empty());
            run(&mut g, 0.1, |_| None);
        }
        assert_eq!(g.level, 0);
    }

    /// A cutscene, a menu or Photo Mode of one frame and of three: whole detail
    /// from the first on, though the camera rests, and slowly down behind it.
    #[test]
    fn detail_is_whole_from_the_first_frame_of_the_titles_own_way() {
        for trip in [1, 3] {
            let mut ramp = Ramp::new(LEAST_DETAIL, 1.0, 3.0, 9.0, 0.005);
            for _ in 0..200 {
                detail_now(&mut ramp, false, true, LEAST_DETAIL, DT);
            }
            assert_eq!(ramp.now(), LEAST_DETAIL);
            assert_eq!(detail_now(&mut ramp, false, false, 1.0, DT), None, "as before while the camera rests");
            for _ in 0..trip {
                assert_eq!(detail_now(&mut ramp, true, false, LEAST_DETAIL, DT), Some(1.0));
            }
            let next = detail_now(&mut ramp, false, true, LEAST_DETAIL, DT).unwrap();
            assert!(next < 1.0 && next > 0.99, "{next}");
        }
    }

    #[test]
    fn the_rates_only_ever_go_down_and_faces_not_under_30() {
        for who in [Work::Faces, Work::LightCheck, Work::LightCache, Work::Water] {
            assert_eq!(rate_at(0, who, None), None);
            assert_eq!(rate_at(0, who, Some(40)), Some(40));
            assert_eq!(rate_at(1, who, None), Some(30));
            assert_eq!(rate_at(1, who, Some(20)), Some(20));
        }
        assert_eq!(rate_at(5, Work::Faces, None), Some(30));
        assert_eq!(rate_at(2, Work::Water, Some(30)), Some(22));
    }

    #[test]
    fn each_level_gives_up_more_than_the_last() {
        for w in LEVELS.windows(2) {
            assert!(w[1].detail <= w[0].detail && w[1].worth_ms > 0.0);
            assert!(w[0].hz == 0 || w[1].hz <= w[0].hz);
        }
        assert_eq!(LEVELS[0].detail, 1.0);
        assert_eq!(detail(), 1.0);
        assert!(!spares());
    }
}
