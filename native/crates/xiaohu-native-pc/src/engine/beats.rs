//! Whose turn it is in which frame: the light caches, the gathering of the light around, the reflections and the fog (`XIAOHU_NATIVE_PC_BEATS_APART=1`, the
//! part `beats_apart`; also goes on together with [`super::probe_rest`] unless its own switch is set or taking turns).
//!
//! [`super::probe_rest`], [`super::gather_rest`] and [`super::fog_rest`] each do 30 times a second what the title does in every frame, so at 60 frames a second
//! each rests in every other one. The first two were meant to take turns: the one counts a period from the last frame in which it had to run, the other a
//! period and a half. That holds while both last had to in the same frame. Behind a load they do not: in five runs of the parking save (1 Jan 2027) the gathering
//! went on 18 to 28 frames before the caches. And in play a turn of the view makes the gathering run but not the caches, and a lamp near by the caches but not
//! the gathering. From then on it is chance whether they fall into the same frame, and a dear frame then follows a cheap one. One frame of more than 25 ms puts
//! it right, as all have to run in it.
//!
//! **How.** With the part all go by one period that never moves: the caches' turns lie at its beginning, the gathering's in its middle ([`HALF_US`]), and the
//! fog's with the gathering's. Whoever had to run has its next turn at its next place that is half a period away or more ([`next_place`]), so after 17 to 50 ms.
//! Over 60 frames a second no frame then has both, and under 60 no more than there have to be.
//!
//! The reflections keep their own count: what rests of them is a tenth of a millisecond.
//!
//! **Under 40 frames a second** nothing rests by itself, and then the frames get longer still: once over 25.5 ms they stay there. With
//! `XIAOHU_NATIVE_PC_REST_SLOW=1` (the part `rest_slow`, off by itself: the light is then made 16 to 20 times a second and not 30) the caches and the
//! reflections rest in every second frame between 31 and 40 a second, and the gathering in the others ([`Slow`]).
//! `XIAOHU_NATIVE_PC_REST_SLOW_LESS=1` (the part `rest_slow_less`, off by itself) is the way between: each of the three rests in every third frame, in the
//! fourth, fifth or sixth as they get slower, so that its light is made 25 times a second or more, and no two of them rest in the same frame.
//!
//! The line `the beats:` counts with the part and without it, so that a run says what there was to win.
//!
//! With `XIAOHU_NATIVE_PC_BEATS_EVEN=1` (the part `beats_even`, off by itself) all four resting passes share the common period with distinct phases: light
//! caches at `0`, our own light (`estimate_rest`) at [`THIRD_US`], gathering (including `probes_slow`) at [`HALF_US`], and reflections (`mirror_rest`) at
//! [`TWO_THIRDS_US`].
use std::sync::{Mutex, OnceLock, PoisonError};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::*};
use std::time::Instant;

use super::parts::{BEATS_APART, BEATS_BALANCE, BEATS_EVEN, REST_SLOW, REST_SLOW_EVEN, REST_SLOW_LESS};
use super::probe_rest::{PAUSE_US, Step};
use super::water_rest::PERIOD_US;

/// The middle of the period.
pub(super) const HALF_US: u64 = 16_667;
/// A third and two thirds of the period, for [`BEATS_EVEN`].
pub(super) const THIRD_US: u64 = PERIOD_US / 3;
pub(super) const TWO_THIRDS_US: u64 = 2 * PERIOD_US / 3;
/// `BEATS_APART`'s own environment switch (`engine/parts.rs`).
const APART_SWITCH: &str = "XIAOHU_NATIVE_PC_BEATS_APART";

/// One clock for all of them (microseconds).
pub(crate) fn now_us() -> u64 {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    BEGAN.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// Whether all four resting passes share the common period with separated phases ([`BEATS_EVEN`]).
pub(super) fn even() -> bool {
    BEATS_EVEN.on()
}

/// Whether [`BEATS_BALANCE`] spreads heavy resting passes (`0 / 1/3 / 2/3` and heavy-only deferral) on top of [`BEATS_EVEN`].
pub(super) fn balance() -> bool {
    even() && BEATS_BALANCE.on()
}

/// Whether all go by one period just now: with [`BEATS_EVEN`], [`BEATS_APART`], or together with [`super::probe_rest`] unless `XIAOHU_NATIVE_PC_BEATS_APART`
/// was set explicitly or takes turns.
pub(super) fn common() -> bool {
    if even() {
        return true;
    }
    static SAID: OnceLock<bool> = OnceLock::new();
    static WITH_CACHES: OnceLock<()> = OnceLock::new();
    let overruled = *SAID.get_or_init(|| std::env::var_os(APART_SWITCH).is_some()) || BEATS_APART.turns();
    let caches_pace = super::probe_rest::paces();
    if is_common(false, overruled, caches_pace) {
        WITH_CACHES.get_or_init(|| tracing::info!("the engine: beats_apart: on with probe_rest ({APART_SWITCH}=0: not)"));
        return true;
    }
    is_common(BEATS_APART.on(), overruled, caches_pace)
}

fn is_common(apart: bool, overruled: bool, caches_pace: bool) -> bool {
    apart || (!overruled && caches_pace)
}

/// The first time at `place` in a period that is half a period or more from now.
pub(super) fn next_place(now_us: u64, place_us: u64) -> u64 {
    let (from, place) = (now_us + HALF_US - 1, place_us % PERIOD_US);
    place + from.saturating_sub(place).div_ceil(PERIOD_US) * PERIOD_US
}

/// The first time at `place_us` in a fixed `period_us` grid that is at least half a period from `now_us`.
pub(super) fn next_place_in(now_us: u64, place_us: u64, period_us: u64) -> u64 {
    if period_us <= PERIOD_US {
        return next_place(now_us, place_us);
    }
    let half = period_us / 2;
    let (from, place) = (now_us.saturating_add(half - 1), place_us % period_us);
    place + from.saturating_sub(place).div_ceil(period_us) * period_us
}

/// The first time at `place_us` in the common period that is at least `period_us - HALF_US` (and at least [`HALF_US`]) from `now_us`, so slower resting
/// passes (such as `probes_slow` at 15 Hz) keep their phase and average rate.
pub(super) fn next_slow_place(now_us: u64, place_us: u64, period_us: u64) -> u64 {
    let guard = period_us.saturating_sub(HALF_US).max(HALF_US);
    let (from, place) = (now_us.saturating_add(guard - 1), place_us % PERIOD_US);
    place + from.saturating_sub(place).div_ceil(PERIOD_US) * PERIOD_US
}

/// Order of the four resting passes on the update thread within one frame, for [`BEATS_EVEN`] deferral when periods differ (such as `motion_rest` at speed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Fog = 0,
    Caches = 1,
    Gather = 2,
    Mirrors = 3,
}

static STAGE_LAST: AtomicU8 = AtomicU8::new(u8::MAX);
static STAGE_DUE: AtomicU8 = AtomicU8::new(0);
/// Stages that actually ran (`step != Step::Rests`, including `Step::Lamp` wakes) in the current frame.
static STAGE_RAN: AtomicU8 = AtomicU8::new(0);
/// Most recent active period (us) of `Stage::Caches`, published when `Caches` queries [`busy_for`] so `Mirrors` can scale anti-coincidence
/// deferral when `motion_rest` stretches `Caches` to `50 ms` while `Mirrors` stays on `33.3 ms`.
static CACHES_PERIOD_US: AtomicU64 = AtomicU64::new(PERIOD_US);
/// Telemetry for [`BEATS_BALANCE`] since the last log line: `[frames, all3_heavy, m_due, m_with_c, g_with_c, deferred]`.
static BALANCE_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Frame-time thresholds (us) for [`BEATS_BALANCE`] heavy-pass deferral:
/// * `<= 19_000` (>= 52.6 fps, >= 2 frames/period): `Gather` and `Mirrors` defer off `Caches` (covers 55 fps = 18.18 ms too).
/// * `<= 13_500` (>= 74.1 fps, >= 3 frames/period): `Mirrors` also defers off `Gather` so all three heavy passes run in separate frames.
/// * `> 19_000` (40-52 fps): relies on the `0 / 1/3 / 2/3` phase grid and defers `Mirrors` only when both `Caches` and `Gather` already ran.
pub(super) const TWO_PER_PERIOD_US: u64 = 19_000;
const THREE_PER_PERIOD_US: u64 = 13_500;
/// Maximum frame time (us, ~48.8 fps at 30 Hz) at which default `beats_even` (`!balance`) defers heavy passes; above this the `0 / 1/3 / 2/3` grid
/// holds steady without pushing a pass onto the next frame's other two passes or starving a 23/27 ms waver to 20 Hz.
const EVEN_DEFER_US: u64 = 20_500;

/// Scales a 30 Hz frame-time threshold proportionally when a pass runs on a slower fixed grid (e.g. `50 ms` driving pace).
#[inline]
pub(super) fn scale_threshold_us(base_us: u64, period_us: u64) -> u64 {
    if period_us > PERIOD_US {
        period_us.saturating_mul(base_us) / PERIOD_US
    } else {
        base_us
    }
}

/// Pure heavy-only deferral rule for [`BEATS_BALANCE`]: `Fog` never triggers deferral for `Caches`, `Gather`, or `Mirrors`.
#[cfg(test)]
pub(super) fn defer_for_balance(stage: Stage, ran_mask: u8, took_us: u64) -> bool {
    defer_for_balance_in(stage, ran_mask, took_us, PERIOD_US)
}

/// As `defer_for_balance`, scaling `Gather`'s two-per-period threshold for slower driving grids (`50 ms` `GATHER_PACE`).
#[cfg(test)]
pub(super) fn defer_for_balance_in(stage: Stage, ran_mask: u8, took_us: u64, period_us: u64) -> bool {
    defer_for_balance_with_caches(stage, ran_mask, took_us, period_us, PERIOD_US)
}

/// As `defer_for_balance_in`, also scaling `Mirrors` deferral off `Caches` when `motion_rest` stretches `Caches` (`50 ms`).
pub(super) fn defer_for_balance_with_caches(stage: Stage, ran_mask: u8, took_us: u64, period_us: u64, caches_period_us: u64) -> bool {
    let caches = (ran_mask & (1u8 << Stage::Caches as u8)) != 0;
    let gather = (ran_mask & (1u8 << Stage::Gather as u8)) != 0;
    let two_us = scale_threshold_us(TWO_PER_PERIOD_US, period_us);
    let mirror_caches_us = scale_threshold_us(TWO_PER_PERIOD_US, period_us.max(caches_period_us));
    match stage {
        Stage::Fog | Stage::Caches => false,
        Stage::Gather => caches && took_us <= two_us,
        Stage::Mirrors => (caches && gather) || (caches && took_us <= mirror_caches_us) || (gather && took_us <= THREE_PER_PERIOD_US),
    }
}

/// Pure heavy-only deferral rule for default [`BEATS_EVEN`] (`!balance`): checks actual `STAGE_RAN` (including `Step::Lamp` / `Step::Turned`
/// wakes, not only `Step::Due`), ignores light `Fog`, always blocks 3-way `Caches + Gather + Mirrors` stacks, and scales `Mirrors` deferral
/// off `Caches` by `caches_period_us` so `50 ms` `motion_rest` caches do not beat into `33.3 ms` mirrors at native 1440p (44-48 fps).
pub(super) fn defer_for_even_in(stage: Stage, ran_mask: u8, took_us: u64, period_us: u64, caches_period_us: u64) -> bool {
    let caches = (ran_mask & (1u8 << Stage::Caches as u8)) != 0;
    let gather = (ran_mask & (1u8 << Stage::Gather as u8)) != 0;
    match stage {
        Stage::Fog | Stage::Caches => false,
        Stage::Gather => caches && took_us <= scale_threshold_us(EVEN_DEFER_US, period_us),
        Stage::Mirrors => {
            (caches && gather)
                || (caches && took_us <= scale_threshold_us(EVEN_DEFER_US, period_us.max(caches_period_us)))
                || (gather && took_us <= scale_threshold_us(TWO_PER_PERIOD_US, period_us))
        }
    }
}

/// Whether `Stage::Caches` actually ran (`step != Step::Rests`) earlier in the current update frame.
pub(super) fn caches_ran_this_frame() -> bool {
    STAGE_LAST.load(Relaxed) >= Stage::Caches as u8 && (STAGE_RAN.load(Relaxed) & (1u8 << Stage::Caches as u8)) != 0
}

/// Notes the start of `stage` on the update thread and returns whether an earlier stage already ran a scheduled `Step::Due` turn in this frame.
pub(super) fn earlier_due(stage: Stage) -> bool {
    let idx = stage as u8;
    if idx <= STAGE_LAST.swap(idx, Relaxed) {
        STAGE_DUE.store(0, Relaxed);
        STAGE_RAN.store(0, Relaxed);
    }
    (STAGE_DUE.load(Relaxed) & ((1u8 << idx) - 1)) != 0
}

/// Notes the start of `stage` on the update thread once per frame and returns whether a scheduled `Step::Due` turn should defer.
/// Uses the stage's active `period_us` so `50 ms` driving grids scale deferral cleanly and light `Fog` never pushes `Caches` onto `Gather + Mirrors`
/// in default `beats_even`.
pub(super) fn busy_for(stage: Stage, took_us: u64, period_us: u64) -> bool {
    let idx = stage as u8;
    if idx <= STAGE_LAST.swap(idx, Relaxed) {
        STAGE_DUE.store(0, Relaxed);
        STAGE_RAN.store(0, Relaxed);
    }
    if stage == Stage::Caches {
        CACHES_PERIOD_US.store(period_us.max(PERIOD_US), Relaxed);
    }
    let earlier = (1u8 << idx) - 1;
    let ran = STAGE_RAN.load(Relaxed) & earlier;
    let caches_period = CACHES_PERIOD_US.load(Relaxed);
    if balance() {
        let defer = defer_for_balance_with_caches(stage, ran, took_us, period_us, caches_period);
        if defer {
            BALANCE_COUNTS[5].fetch_add(1, Relaxed);
        }
        defer
    } else {
        defer_for_even_in(stage, ran, took_us, period_us, caches_period)
    }
}

/// Records whether `stage` ran as a scheduled `Step::Due` turn (or ran at all for [`BEATS_BALANCE`]) in this frame.
pub(super) fn note_due(stage: Stage, step: Step) {
    let bit = 1u8 << (stage as u8);
    if step == Step::Due {
        STAGE_DUE.fetch_or(bit, Relaxed);
    }
    if step != Step::Rests {
        STAGE_RAN.fetch_or(bit, Relaxed);
    }
    if stage == Stage::Mirrors && balance() {
        let ran = STAGE_RAN.load(Relaxed);
        let caches = (ran & (1u8 << Stage::Caches as u8)) != 0;
        let gather = (ran & (1u8 << Stage::Gather as u8)) != 0;
        let mirrors = step != Step::Rests;
        BALANCE_COUNTS[0].fetch_add(1, Relaxed);
        BALANCE_COUNTS[1].fetch_add(u64::from(caches && gather && mirrors), Relaxed);
        if step == Step::Due {
            BALANCE_COUNTS[2].fetch_add(1, Relaxed);
            BALANCE_COUNTS[3].fetch_add(u64::from(caches), Relaxed);
        }
        if caches && gather {
            BALANCE_COUNTS[4].fetch_add(1, Relaxed);
        }
    }
}

/// Those that rest in turns while the frames are slow, in the order in which the title asks for them in a frame, on one thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Three {
    Fog = 0,
    Caches = 1,
    Gather = 2,
    Mirrors = 3,
}

/// Maps the three legacy slow-rest participants (`REST_SLOW` / `REST_SLOW_LESS`) to `0..3`; `Fog` participates only under [`REST_SLOW_EVEN`].
fn three_index(who: Three) -> Option<u64> {
    match who {
        Three::Fog => None,
        Three::Caches => Some(0),
        Three::Gather => Some(1),
        Three::Mirrors => Some(2),
    }
}

/// Which slow-frame rule governs a [`Place`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlowMode {
    More,
    Less,
    Even,
}

/// Hitch guard and EMA cap for [`REST_SLOW_EVEN`] (microseconds).
pub(super) const EVEN_HITCH_US: u64 = 55_000;
const EVEN_MOST_US: u64 = 60_000;
/// Smoothed frame-time band for [`REST_SLOW_EVEN`]: enters at 24.0–39.2 fps and stays active across 23.3–41.7 fps (1.5 ms hysteresis; `allows_waver`
/// already keeps 30 Hz clock resting active across 24–25.5 ms so 42–45 fps never self-locks into slow mode after a single hitch).
const EVEN_BEGINS_US: std::ops::Range<u64> = 25_500..41_700;
const EVEN_GOES_ON_US: std::ops::Range<u64> = 24_000..43_000;
/// Sub-band hysteresis for 1–2 pass sets (such as Ray Reconstruction) so every pass still refreshes >= 15–16 Hz down to 24 fps.
const EVEN_BELOW_30_ENTER_US: u64 = 34_000;
const EVEN_BELOW_30_EXIT_US: u64 = 31_000;
/// Frame duration above which a frame counts as below ~39.2 fps in the [`REST_SLOW_EVEN`] log line.
const BELOW_39_US: u64 = 25_500;

/// How [`super::sky_rest`] behaves under [`REST_SLOW_EVEN`], published atomically once per frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SkySlow {
    /// Keep default `SLOW_US` (`25_500`) and `MOST`.
    Off = 0,
    /// Above 39 fps mean: raise single-frame slow guard to [`EVEN_HITCH_US`] so 25 ms waver does not spike all passes.
    Waver = 1,
    /// Active at 30–45 fps: rest at most every other frame (`15–22.5 Hz`), hitch guard [`EVEN_HITCH_US`].
    Half = 2,
    /// Active at 24–30 fps: rest at most 1 in 3 frames (`16–20 Hz`), hitch guard [`EVEN_HITCH_US`].
    Third = 3,
}

/// Three-sample median filter so a single hitch frame cannot spike the smoothed frame-time EMA into slow mode.
fn median3(a: u64, b: u64, c: u64) -> u64 {
    a + b + c - a.min(b).min(c) - a.max(b).max(c)
}

/// Shared per-frame EMA and hysteresis for [`REST_SLOW_EVEN`]: updated once per frame on the update thread so all passes in a frame agree.
#[derive(Clone, Copy, Debug)]
struct EvenSlow {
    last_us: Option<u64>,
    took_us: u64,
    recent: [u64; 2],
    samples: u8,
    mean_us: u64,
    on: bool,
    below_30: bool,
}

impl EvenSlow {
    const fn new() -> EvenSlow {
        EvenSlow { last_us: None, took_us: 0, recent: [0; 2], samples: 0, mean_us: 0, on: false, below_30: false }
    }

    fn step(&mut self, now_us: u64) {
        let Some(last) = self.last_us.replace(now_us) else {
            self.took_us = u64::MAX;
            return;
        };
        self.took_us = now_us.saturating_sub(last);
        let clamped = self.took_us.min(EVEN_MOST_US);
        let filtered = if self.samples < 2 {
            self.recent[self.samples as usize] = clamped;
            self.samples += 1;
            clamped
        } else {
            let med = median3(self.recent[0], self.recent[1], clamped);
            self.recent = [self.recent[1], clamped];
            med
        };
        self.mean_us = (7 * self.mean_us + filtered) / 8;
        let within = if self.on { EVEN_GOES_ON_US } else { EVEN_BEGINS_US };
        self.on = within.contains(&self.mean_us);
        self.below_30 = if self.below_30 {
            self.mean_us >= EVEN_BELOW_30_EXIT_US
        } else {
            self.mean_us > EVEN_BELOW_30_ENTER_US
        };
    }

    fn waver(&self) -> bool {
        !self.on && self.mean_us < EVEN_BEGINS_US.end
    }

    fn sky_rule(&self) -> SkySlow {
        if self.on {
            if self.below_30 { SkySlow::Third } else { SkySlow::Half }
        } else if self.waver() {
            SkySlow::Waver
        } else {
            SkySlow::Off
        }
    }
}

/// Picks at most one pass of `{Fog, Caches, Gather, Mirrors}` to rest in frame `number` under [`REST_SLOW_EVEN`].
/// Never puts two passes at rest in one frame, never rests any pass twice on end, and keeps every pass refreshed at >= 15–16 Hz across 24–45 fps
/// (20–31 Hz at 27–33 ms when all four run; 15–18.5 Hz at 27–33 ms for the 2-pass `{Caches, Fog}` set under Ray Reconstruction).
fn slot_owner(number: u64, mask: u8, below_30: bool) -> Option<Three> {
    const ALL_FOUR: u8 = 0b1111;
    const FOUR_ORDER: [Three; 6] = [Three::Caches, Three::Gather, Three::Mirrors, Three::Caches, Three::Gather, Three::Fog];
    if mask == ALL_FOUR {
        return Some(FOUR_ORDER[(number % 6) as usize]);
    }
    const ORDER: [Three; 4] = [Three::Caches, Three::Gather, Three::Mirrors, Three::Fog];
    let mut active = [Three::Caches; 4];
    let mut len = 0usize;
    for who in ORDER {
        if (mask & (1u8 << (who as u8))) != 0 {
            active[len] = who;
            len += 1;
        }
    }
    match len {
        0 => None,
        1 => {
            let period = if below_30 { 3 } else { 2 };
            (number % period == 0).then_some(active[0])
        }
        2 => {
            let period = if below_30 { 3 } else { 2 };
            let slot = (number % period) as usize;
            (slot < 2).then_some(active[slot])
        }
        3 => Some(active[(number % 3) as usize]),
        _ => Some(FOUR_ORDER[(number % 6) as usize]),
    }
}

struct EvenTracker {
    slow: EvenSlow,
    prev_mask: u8,
    cur_mask: u8,
    cur_below_39: bool,
    cur_rest_mask: u8,
}

impl EvenTracker {
    const fn new() -> EvenTracker {
        EvenTracker { slow: EvenSlow::new(), prev_mask: 0, cur_mask: 0, cur_below_39: false, cur_rest_mask: 0 }
    }

    fn begin_frame(&mut self, now_us: u64, active: bool) {
        if self.cur_below_39 {
            SLOW_EVEN_FRAMES.fetch_add(1, Relaxed);
            let n = self.cur_rest_mask.count_ones();
            if n >= 1 {
                SLOW_EVEN_ANY.fetch_add(1, Relaxed);
            }
            if n >= 2 {
                SLOW_EVEN_TWO.fetch_add(1, Relaxed);
            }
        }
        self.prev_mask = self.cur_mask;
        self.cur_mask = 0;
        self.cur_rest_mask = 0;
        self.slow.step(now_us);
        self.cur_below_39 = active && self.slow.took_us > BELOW_39_US && self.slow.took_us < PAUSE_US;
        SLOW_EVEN_ACTIVE.store(active && self.slow.on, Relaxed);
        SKY_SLOW.store(if active { self.slow.sky_rule() as u8 } else { SkySlow::Off as u8 }, Relaxed);
    }
}

static EVEN_TRACKER: Mutex<EvenTracker> = Mutex::new(EvenTracker::new());
static SLOW_EVEN_ACTIVE: AtomicBool = AtomicBool::new(false);
static SKY_SLOW: AtomicU8 = AtomicU8::new(SkySlow::Off as u8);
/// Below-39-fps telemetry for [`REST_SLOW_EVEN`]: slow frames seen, frames with >=1 rest, frames with >=2 rests (invariant: 0), and per-pass rests `[Fog, Caches, Gather, Mirrors, Sky]`.
static SLOW_EVEN_FRAMES: AtomicU64 = AtomicU64::new(0);
static SLOW_EVEN_ANY: AtomicU64 = AtomicU64::new(0);
static SLOW_EVEN_TWO: AtomicU64 = AtomicU64::new(0);
static SLOW_EVEN_BY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The number of the frame, for these alone, and who of them asked last.
static NUMBER: AtomicU64 = AtomicU64::new(0);
static LAST: AtomicU8 = AtomicU8::new(u8::MAX);

/// Whether a frame begins as `who` asks, `last` having asked before: whoever does not come behind the last is the first of a new one. So it needs none of the
/// passes in particular. (Without ray tracing the caches' part is not there, and where a switch leaves another out, neither is that.)
fn begins(last: u8, who: Three) -> bool {
    who as u8 <= last
}

/// Where somebody stands among the resting passes in a frame, and which slow-frame rule governs it ([`REST_SLOW`], [`REST_SLOW_LESS`] or [`REST_SLOW_EVEN`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place {
    number: u64,
    who: Three,
    mode: SlowMode,
    mask: u8,
    even_on: bool,
    even_below_30: bool,
    even_waver: bool,
    even_took_us: u64,
}

impl Place {
    fn legacy(number: u64, who: Three, less: bool) -> Place {
        Place { number, who, mode: if less { SlowMode::Less } else { SlowMode::More }, mask: 0, even_on: false, even_below_30: false, even_waver: false, even_took_us: 0 }
    }

    fn even(number: u64, who: Three, mask: u8, slow: &EvenSlow) -> Place {
        Place { number, who, mode: SlowMode::Even, mask, even_on: slow.on, even_below_30: slow.below_30, even_waver: slow.waver(), even_took_us: slow.took_us }
    }
}

/// That, asked by each participant once a frame (`eligible`: mode-level eligibility, e.g. `false` for gather/mirrors while Ray Reconstruction is on).
pub(super) fn place_for(who: Three, eligible: bool) -> Option<Place> {
    let new_frame = begins(LAST.swap(who as u8, Relaxed), who);
    if new_frame {
        NUMBER.fetch_add(1, Relaxed);
    }
    let more = REST_SLOW.on();
    let even_asked = !more && REST_SLOW_EVEN.is_asked_for();
    let even_on = even_asked && REST_SLOW_EVEN.on();
    let less = !more && !even_on && REST_SLOW_LESS.on();
    if even_asked {
        let mut t = EVEN_TRACKER.lock().unwrap_or_else(PoisonError::into_inner);
        if new_frame {
            t.begin_frame(now_us(), even_on);
        }
        if eligible {
            t.cur_mask |= 1u8 << (who as u8);
        }
        if even_on {
            return Some(Place::even(NUMBER.load(Relaxed), who, t.prev_mask, &t.slow));
        }
    } else if new_frame {
        SLOW_EVEN_ACTIVE.store(false, Relaxed);
        SKY_SLOW.store(SkySlow::Off as u8, Relaxed);
    }
    if !more && !less {
        return None;
    }
    three_index(who)?;
    Some(Place::legacy(NUMBER.load(Relaxed), who, !more))
}

/// Advances [`EVEN_TRACKER`] when `sky_rest` runs via `probe_rest::tell_sky` with none of `{Fog, Caches, Gather, Mirrors}` installed.
pub(super) fn note_sky_frame(now_us: u64) {
    if !REST_SLOW_EVEN.is_asked_for() || LAST.load(Relaxed) != u8::MAX {
        return;
    }
    let active = !REST_SLOW.on() && REST_SLOW_EVEN.on();
    EVEN_TRACKER.lock().unwrap_or_else(PoisonError::into_inner).begin_frame(now_us, active);
}

/// Whether [`REST_SLOW_EVEN`] is actively rotating passes below 39 fps right now (used by `render/gi_pace.rs` so `gi_cache_spread` does not halve
/// the schedule cell budget while `probe_rest` is already slowed to 15–26 Hz).
pub(crate) fn slow_even_active() -> bool {
    !REST_SLOW.on() && REST_SLOW_EVEN.on() && SLOW_EVEN_ACTIVE.load(Relaxed)
}

/// Current slow-frame rule for [`super::sky_rest`].
pub(super) fn sky_slow_rule() -> SkySlow {
    if REST_SLOW.on() || !REST_SLOW_EVEN.on() {
        return SkySlow::Off;
    }
    match SKY_SLOW.load(Relaxed) {
        1 => SkySlow::Waver,
        2 => SkySlow::Half,
        3 => SkySlow::Third,
        _ => SkySlow::Off,
    }
}

/// Records a rested pass on the update thread for the below-39-fps log counter.
pub(super) fn note_slow_rest(who: Three, rested: bool) {
    if !rested || !REST_SLOW_EVEN.on() {
        return;
    }
    let mut t = EVEN_TRACKER.lock().unwrap_or_else(PoisonError::into_inner);
    if t.cur_below_39 {
        t.cur_rest_mask |= 1u8 << (who as u8);
        SLOW_EVEN_BY[who as usize].fetch_add(1, Relaxed);
    }
}

/// Records a rested `sky_rest` frame below 39 fps.
pub(super) fn note_sky_slow_rest(rested_below_39: bool) {
    if rested_below_39 && REST_SLOW_EVEN.on() {
        SLOW_EVEN_BY[4].fetch_add(1, Relaxed);
    }
}

/// Whether the frames have been so slow for a while that the console's pace leaves next to nothing to rest, and the passes rest in turns instead.
///
/// It goes by a mean, for single frames go to and fro: one with a rest is shorter than the one behind it. It begins where the rests by the clock end
/// (`probe_rest`'s `SLOW_US`) and goes on until the frames are clearly shorter than what the rests themselves take off them, so that it does not turn itself
/// off. At the other end it leaves those alone who have their frames held to 30 a second (legacy `REST_SLOW` / `REST_SLOW_LESS`); [`REST_SLOW_EVEN`] covers
/// 24 to 45 fps with a shared per-frame EMA and strict 1-pass-per-frame rotation.
#[derive(Debug)]
pub(super) struct Slow {
    mean_us: u64,
    on: bool,
}

impl Slow {
    const BEGINS_US: std::ops::Range<u64> = 25_500..32_000;
    const GOES_ON_US: std::ops::Range<u64> = 22_500..33_000;
    /// A frame this long is a hitch: nothing rests behind it. And no frame counts for more than this in the mean.
    const HITCH_US: u64 = 40_000;
    const MOST_US: u64 = 50_000;
    /// With [`REST_SLOW_LESS`] light is made this often at the least, 25 times a second.
    const LIGHT_US: u64 = 40_000;

    pub(super) const fn new() -> Slow {
        Slow { mean_us: 0, on: false }
    }

    /// The last frame took so long.
    pub(super) fn frame(&mut self, took_us: u64) {
        self.mean_us = (7 * self.mean_us + took_us.min(Self::MOST_US)) / 8;
        let within = if self.on { Self::GOES_ON_US } else { Self::BEGINS_US };
        self.on = within.contains(&self.mean_us);
    }

    /// Smoothed frame duration (microseconds) tracked by this beat.
    pub(super) fn mean_us(&self) -> u64 {
        self.mean_us
    }

    /// Whether the passes rest in turns in this frame. `place`: [`place_for`].
    pub(super) fn is_on(&self, place: Option<Place>, took_us: u64) -> bool {
        match place {
            Some(p) if p.mode == SlowMode::Even => p.even_on && p.even_took_us <= EVEN_HITCH_US && took_us <= EVEN_HITCH_US,
            Some(_) => self.on && took_us <= Self::HITCH_US,
            None => false,
        }
    }

    /// Under [`REST_SLOW_EVEN`], while the smoothed mean is faster than the slow-mode floor (e.g. wavering around 25 ms), individual frames below
    /// [`EVEN_HITCH_US`] keep normal clock pacing instead of waking every pass at 25.5 ms.
    pub(super) fn allows_waver(place: Option<Place>, took_us: u64) -> bool {
        place.is_some_and(|p| p.mode == SlowMode::Even && p.even_waver && p.even_took_us <= EVEN_HITCH_US && took_us <= EVEN_HITCH_US)
    }

    /// Whether whoever stands there rests in it then: in his own frames, and never in two on end, whatever became of the count.
    pub(super) fn rests(&self, place: Option<Place>, rested: bool) -> bool {
        place.is_some_and(|place| {
            let own = match place.mode {
                SlowMode::More => three_index(place.who).is_some_and(|idx| place.number % 2 == u64::from(idx == 1)),
                SlowMode::Less => three_index(place.who).is_some_and(|idx| place.number % self.one_in() == idx),
                SlowMode::Even => slot_owner(place.number, place.mask, place.even_below_30) == Some(place.who),
            };
            own && !rested
        })
    }

    /// One frame in so many may rest for the light to be made every [`Self::LIGHT_US`] on average: with n of them n - 1 make it, so n is the least with
    /// n / (n - 1) frames in that time. Three or more, for each of the three has one to itself.
    fn one_in(&self) -> u64 {
        Self::LIGHT_US.div_ceil(Self::LIGHT_US.saturating_sub(self.mean_us).max(1)).max(3)
    }
}

// ---------------------------------------------------------------------------
// The count.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) enum Who {
    Fog,
    Caches,
    Gather,
}

/// Of a frame, two bits for each [`Who`]: it ran, and it was free to rest.
const RAN: u8 = 1;
const FREE: u8 = 2;

fn bits(who: Who, step: Step) -> u8 {
    let ran = if step == Step::Rests { 0 } else { RAN };
    let free = if matches!(step, Step::Rests | Step::Due) { FREE } else { 0 };
    (ran | free) << (2 * who as u8)
}

/// What a frame counts as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Had {
    /// One of the two had to run, or is not there.
    Bound,
    Neither,
    One,
    Both,
}

fn had(frame: u8) -> Had {
    let of = |who: Who| (frame >> (2 * who as u8)) & 3;
    let (caches, gather) = (of(Who::Caches), of(Who::Gather));
    if (caches & gather & FREE) == 0 {
        return Had::Bound;
    }
    match (caches & RAN) + (gather & RAN) {
        0 => Had::Neither,
        1 => Had::One,
        _ => Had::Both,
    }
}

/// Whether the fog was made at its turn in the frame, and then whether the caches ran in it too.
fn fog(frame: u8) -> Option<bool> {
    ((frame & 3) == (RAN | FREE)).then_some(((frame >> (2 * Who::Caches as u8)) & RAN) != 0)
}

static FRAME: AtomicU8 = AtomicU8::new(0);
static CACHES_RAN: AtomicBool = AtomicBool::new(false);
static CACHES_WOKE_US: AtomicU64 = AtomicU64::new(0);
/// Since the last line: frames by [`Had`]; those in which the fog was made at its turn, and of them those with the caches; and while [`BEATS_EVEN`] is on,
/// frames in which our own light or the reflections ran at their turn and of them those with the caches.
static FRAMES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static FOGS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static EVEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Whether `step` means the light caches woke for a scene change (lamp, calm settle, or hold) rather than their steady cadence.
fn is_cache_wake(step: Step) -> bool {
    matches!(step, Step::Calm | Step::Lamp | Step::Held)
}

/// Timestamp ([`now_us`]) when [`Who::Caches`] last woke for a scene change (`Step::Calm`, `Step::Lamp`, or `Step::Held`); `0` if never.
pub(crate) fn caches_woke_us() -> u64 {
    CACHES_WOKE_US.load(Relaxed)
}

/// Notes a whole-light or cut wake when [`super::probe_rest`] is not installed so `render/gi_pace.rs` (`gi_check_rest`) still runs full checks.
pub(super) fn note_cache_wake(now_us: u64) {
    CACHES_WOKE_US.store(now_us.max(1), Relaxed);
}

/// What one of them does in the frame that begins. (The title asks in the order of [`Who`], on one thread; the gathering is the last.)
pub(super) fn chose(who: Who, step: Step) {
    if matches!(who, Who::Caches) {
        CACHES_RAN.store(step != Step::Rests, Relaxed);
        if is_cache_wake(step) {
            CACHES_WOKE_US.store(now_us().max(1), Relaxed);
        }
    }
    let frame = FRAME.load(Relaxed) | bits(who, step);
    if !matches!(who, Who::Gather) {
        return FRAME.store(frame, Relaxed);
    }
    FRAME.store(0, Relaxed);
    FRAMES[had(frame) as usize].fetch_add(1, Relaxed);
    if let Some(beside) = fog(frame) {
        FOGS[0].fetch_add(1, Relaxed);
        FOGS[1].fetch_add(beside.into(), Relaxed);
    }
}

/// Counts our own light without rays when [`BEATS_EVEN`] is on (called right behind [`Who::Gather`] on the update thread).
pub(super) fn chose_estimate(ran: bool, gather_step: Step) {
    if ran && matches!(gather_step, Step::Due | Step::Rests) {
        EVEN[0].fetch_add(1, Relaxed);
        EVEN[1].fetch_add(CACHES_RAN.load(Relaxed).into(), Relaxed);
    }
}

/// Counts solid reflections when [`BEATS_EVEN`] is on (called behind [`Who::Gather`] on the update thread).
pub(super) fn chose_mirror(step: Step) {
    if step == Step::Due {
        EVEN[2].fetch_add(1, Relaxed);
        EVEN[3].fetch_add(CACHES_RAN.load(Relaxed).into(), Relaxed);
    }
}

/// For the log: how often [`BEATS_BALANCE`] kept heavy resting passes spread across frames.
pub(crate) fn balance_line() -> Option<String> {
    format_balance_line(BALANCE_COUNTS.each_ref().map(|n| n.swap(0, Relaxed)))
}

fn format_balance_line([frames, all3, m_due, m_with_c, g_with_c, deferred]: [u64; 6]) -> Option<String> {
    (frames > 0).then(|| {
        format!(
            "beats_balance: {frames} frames (3-way C+G+M {all3}, mirrors due {m_due} with caches {m_with_c}, gather with caches {g_with_c}, deferred {deferred}; XIAOHU_NATIVE_PC_BEATS_BALANCE=0: not)"
        )
    })
}

/// For the log: in how many frames since the last time the two fell together, and how many slow frames (< 39 fps) rested under [`REST_SLOW_EVEN`].
pub(crate) fn line() -> Option<String> {
    told_with_slow(
        FRAMES.each_ref().map(|n| n.swap(0, Relaxed)),
        FOGS.each_ref().map(|n| n.swap(0, Relaxed)),
        EVEN.each_ref().map(|n| n.swap(0, Relaxed)),
        (
            SLOW_EVEN_FRAMES.swap(0, Relaxed),
            SLOW_EVEN_ANY.swap(0, Relaxed),
            SLOW_EVEN_TWO.swap(0, Relaxed),
            SLOW_EVEN_BY.each_ref().map(|n| n.swap(0, Relaxed)),
        ),
    )
}

fn told([bound, neither, one, both]: [u64; 4], [fogs, beside]: [u64; 2]) -> Option<String> {
    let free = neither + one + both;
    (free > 0).then(|| {
        let fog = if fogs > 0 { format!("; the fog was made at its turn in {fogs}, {beside} of them with the caches") } else { String::new() };
        format!(
            "the beats: of {free} frames in which the light caches and the gathering were both free to rest {both} had both, {one} one of them and {neither} neither \
             ({bound} more in which one had to run){fog}"
        )
    })
}

fn told_with_even(frames: [u64; 4], fogs: [u64; 2], [est, est_caches, mir, mir_caches]: [u64; 4]) -> Option<String> {
    let tail = (est > 0 || mir > 0).then(|| {
        format!("beats_even: our light at its turn in {est} ({est_caches} with the caches), reflections at theirs in {mir} ({mir_caches} with the caches)")
    });
    match (told(frames, fogs), tail) {
        (Some(base), Some(tail)) => Some(format!("{base}; {tail}")),
        (Some(base), None) => Some(base),
        (None, Some(tail)) => Some(format!("the beats: {tail}")),
        (None, None) => None,
    }
}

fn told_with_slow(frames: [u64; 4], fogs: [u64; 2], even: [u64; 4], (slow_frames, any, two, [fog, caches, gather, mirrors, sky]): (u64, u64, u64, [u64; 5])) -> Option<String> {
    let slow_tail = (slow_frames > 0 || fog + caches + gather + mirrors + sky > 0).then(|| {
        format!(
            "rest_slow_even: rested below 39 fps in {any} of {slow_frames} slow frames (caches {caches}, gather {gather}, mirrors {mirrors}, fog {fog}, sky {sky}; {two} with two together; XIAOHU_NATIVE_PC_REST_SLOW_EVEN=0: not)"
        )
    });
    match (told_with_even(frames, fogs, even), slow_tail) {
        (Some(base), Some(tail)) => Some(format!("{base}; {tail}")),
        (Some(base), None) => Some(base),
        (None, Some(tail)) => Some(format!("the beats: {tail}")),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::probe_rest::{Beat, Change};
    use super::*;

    /// The caches, the gathering and the fog over `frames` of `frame_us`; `has_to(n)`: whether each has to run in this one. The frames by [`Had`], and in how
    /// many the fog was made, and with the caches.
    fn plays(frame_us: u64, frames: u64, common: bool, has_to: impl Fn(u64) -> [bool; 3]) -> ([u64; 4], [u64; 2]) {
        let mut beats = [Beat::new(0), Beat::new(HALF_US), Beat::placed(0, HALF_US)];
        let (mut counts, mut fogs) = ([0; 4], [0; 2]);
        for n in 1..frames {
            let now = n * frame_us;
            let mut frame = 0;
            for ((beat, must), who) in beats.iter_mut().zip(has_to(n)).zip([Who::Caches, Who::Gather, Who::Fog]) {
                beat.frame(now, false);
                frame |= bits(who, beat.choose_in(now, true, Change::Nothing, must, common));
            }
            if now > 5_000_000 {
                counts[had(frame) as usize] += 1;
                if let Some(beside) = fog(frame) {
                    fogs[0] += 1;
                    fogs[1] += u64::from(beside);
                }
            }
        }
        (counts, fogs)
    }

    #[test]
    fn a_place_is_half_a_period_away_or_more_and_never_one_and_a_half() {
        for now in (0..200_000).step_by(37) {
            for place in [0, HALF_US] {
                let next = next_place(now, place);
                assert_eq!(next % PERIOD_US, place, "{now}");
                assert!((HALF_US - 1..HALF_US + PERIOD_US).contains(&(next - now)), "{now} {place}: {next}");
            }
        }
    }

    /// As in the parking save: the gathering goes on some frames before the caches, and nobody has to run any more.
    #[test]
    fn with_the_part_a_load_does_not_bring_them_together() {
        let load = |lead: u64| move |n: u64| [n < 200 + lead, n < 200, n < 200];
        for lead in 0..40 {
            for frame_us in [16_260, 16_600, 13_333, 11_111] {
                let ([_, _, one, both], [fogs, beside]) = plays(frame_us, 2_000, true, load(lead));
                assert!(both <= one / 50, "{lead}, {frame_us}: {both} with both, {one} with one");
                assert!(fogs > 100 && beside <= fogs / 50, "{lead}, {frame_us}: {beside} of {fogs} fogs with the caches");
            }
        }
        // And without it there is a lead with which they run in the same frames nearly always.
        let worst = (0..40).map(|lead| plays(16_667, 2_000, false, load(lead)).0[Had::Both as usize]).max();
        assert!(worst > Some(700), "{worst:?}");
    }

    /// In play the one or the other has to run now and then.
    #[test]
    fn with_the_part_lamps_and_turns_of_the_view_do_not_either() {
        let has_to = |n: u64| [n % 97 == 0, n % 131 < 20, false];
        let (apart, _) = plays(16_260, 20_000, true, has_to);
        let (chance, _) = plays(16_260, 20_000, false, has_to);
        assert!(apart[Had::Both as usize] * 20 < chance[Had::Both as usize], "{apart:?} {chance:?}");
    }

    /// Under 60 frames a second some have to have both, and none then has neither.
    #[test]
    fn under_sixty_no_more_have_both_than_must() {
        for frame_us in [18_000, 20_000, 23_000] {
            let ([_, neither, one, both], _) = plays(frame_us, 4_000, true, |_| [false; 3]);
            let must = 2.0 * frame_us as f64 / PERIOD_US as f64 - 1.0;
            let have = both as f64 / (neither + one + both) as f64;
            assert!((have - must).abs() < 0.03 && neither <= one / 50, "{frame_us}: {have} {must} {neither}");
        }
    }

    /// Each still runs 30 times a second, and waits no longer than the gathering may today.
    #[test]
    fn with_the_part_nobody_rests_more() {
        for frame_us in [8_333, 11_111, 16_260, 16_667, 20_000] {
            for place in [0, HALF_US] {
                // (From the third second on: the first two are calm, as behind a load.)
                let (mut beat, mut ran, mut last, mut longest) = (Beat::new(place), 0, 0, 0);
                let frames = 23_000_000 / frame_us;
                for n in 1..frames {
                    let now = n * frame_us;
                    beat.frame(now, false);
                    if beat.choose_in(now, true, Change::Nothing, n % 173 == 0, true) != Step::Rests {
                        ran += u64::from(now > 3_000_000);
                        longest = longest.max(now - last);
                        last = now;
                    }
                }
                assert!((595..=605 + 2 * frames / 173).contains(&ran), "{frame_us} {place}: {ran}");
                assert!(longest < HALF_US + PERIOD_US + frame_us, "{frame_us} {place}: {longest}");
            }
        }
    }

    const ALL: [Three; 3] = [Three::Caches, Three::Gather, Three::Mirrors];

    /// What the last thousand of two thousand frames of `took(n)` microseconds had. `less`: which of the two parts; none: neither.
    #[derive(Debug, PartialEq)]
    struct Played {
        /// How many each of the three rested in.
        rested: [u64; 3],
        /// Frames in which none, one, two and all of them rested.
        together: [u64; 4],
        /// The most frames on end in which one of them rested.
        on_end: u64,
    }

    fn slowly(less: Option<bool>, took: impl Fn(u64) -> u64) -> Played {
        let (mut beats, mut on_end, mut now) = ([Beat::new(0), Beat::new(HALF_US), Beat::new(0)], [0; 3], 0);
        let mut played = Played { rested: [0; 3], together: [0; 4], on_end: 0 };
        for n in 0..2_000 {
            now += took(n);
            let mut rest = 0;
            for (who, beat) in beats.iter_mut().enumerate() {
                beat.stands_at(less.map(|less| Place::legacy(n, ALL[who], less)));
                beat.frame(now, false);
                let rests = beat.choose_in(now, true, Change::Nothing, false, false) == Step::Rests;
                on_end[who] = if rests { on_end[who] + 1 } else { 0 };
                if n >= 1_000 && rests {
                    played.rested[who] += 1;
                    played.on_end = played.on_end.max(on_end[who]);
                    rest += 1;
                }
            }
            played.together[rest] += u64::from(n >= 1_000);
        }
        played
    }

    #[test]
    fn slow_frames_rest_in_turns_with_the_part_and_never_without_it() {
        for took in [26_000, 27_200, 29_400, 31_500] {
            assert_eq!(slowly(Some(false), |_| took), Played { rested: [500; 3], together: [0, 500, 500, 0], on_end: 1 }, "{took}");
            assert_eq!(slowly(None, |_| took).rested, [0; 3], "{took}");
        }
        // With a little to and fro, as frames are, and one shorter for the rests of the other.
        let played = slowly(Some(false), |n| 27_500 + n * 7_919 % 1_800 - 2_000 * (n % 2));
        assert_eq!(played, Played { rested: [500; 3], together: [0, 500, 500, 0], on_end: 1 });
    }

    #[test]
    fn with_the_lesser_part_light_is_made_25_times_a_second_and_one_rests_at_a_time() {
        for took in (25_750..31_800).step_by(250) {
            let played = slowly(Some(true), |_| took);
            assert!(played.on_end == 1 && played.together[2..] == [0; 2], "{took}: {played:?}");
            for rested in played.rested {
                let a_second = (1_000 - rested) as f64 * 1_000.0 / took as f64;
                assert!(rested >= 199 && (24.9..29.5).contains(&a_second), "{took}: {rested} rested, {a_second} a second");
            }
        }
        let played = slowly(Some(true), |n| 28_000 + n * 7_919 % 1_800);
        assert!(played.on_end == 1 && played.rested.iter().all(|rested| (230..340).contains(rested)), "{played:?}");
    }

    #[test]
    fn fast_frames_and_those_held_to_thirty_or_forty_are_as_without_the_parts() {
        for took in [8_333, 11_111, 16_667, 20_000, 22_000, 25_000, 33_333, 36_000, 50_000] {
            for less in [false, true] {
                assert_eq!(slowly(Some(less), |_| took), slowly(None, |_| took), "{took} {less}");
            }
        }
    }

    /// The rests take up to 3.6 ms off a frame at 2560x1440. That alone must not end them, and real speed must.
    #[test]
    fn it_does_not_turn_itself_off() {
        let mut slow = Slow::new();
        (0..60).for_each(|_| slow.frame(25_900));
        assert!(slow.on);
        (0..200).for_each(|n| slow.frame(if n % 2 == 0 { 22_300 } else { 24_400 }));
        assert!(slow.on, "{slow:?}");
        (0..60).for_each(|_| slow.frame(21_000));
        assert!(!slow.on);
        // One hitch among fast frames does not begin it, and behind one nothing rests.
        slow.frame(u64::MAX);
        assert!(!slow.on, "{slow:?}");
        (0..60).for_each(|_| slow.frame(28_000));
        let place = Some(Place::legacy(0, Three::Caches, false));
        assert!(slow.is_on(place, 28_000) && !slow.is_on(place, 45_000) && !slow.is_on(None, 28_000));
    }

    /// Whichever of the three are there: without ray tracing the caches are not.
    #[test]
    fn frames_are_counted_by_whoever_is_there() {
        let counts = |asks: &[Three]| {
            let (mut last, mut number) = (u8::MAX, 0);
            asks.iter().map(|&who| {
                number += u64::from(begins(last, who));
                last = who as u8;
                number
            }).collect::<Vec<_>>()
        };
        let [caches, gather, mirrors] = ALL;
        assert_eq!(counts(&[caches, gather, mirrors, caches, gather, mirrors]), [1, 1, 1, 2, 2, 2]);
        assert_eq!(counts(&[gather, mirrors, gather, mirrors]), [1, 1, 2, 2]);
        assert_eq!(counts(&[mirrors, mirrors, mirrors]), [1, 2, 3]);
        // One that is not asked in a frame shifts nobody.
        assert_eq!(counts(&[caches, gather, mirrors, gather, mirrors, caches, mirrors, caches]), [1, 1, 1, 2, 2, 3, 3, 4]);
    }

    #[test]
    fn with_a_count_that_stands_still_none_rests_twice_on_end() {
        let mut slow = Slow::new();
        (0..60).for_each(|_| slow.frame(28_000));
        for less in [false, true] {
            let place = Some(Place::legacy(0, Three::Caches, less));
            assert!(slow.rests(place, false) && !slow.rests(place, true));
        }
        assert!(!slow.rests(None, false));
    }

    #[test]
    fn the_line_is_there_only_where_both_may_rest() {
        assert_eq!(told([300, 0, 0, 0], [0, 0]), None);
        let line = told([10, 5, 280, 5], [140, 2]).unwrap();
        assert!(line.contains("of 290 frames") && line.contains("5 had both, 280 one") && line.ends_with("in 140, 2 of them with the caches"), "{line}");
        assert_eq!([had(0), had(bits(Who::Caches, Step::Calm) | bits(Who::Gather, Step::Due))], [Had::Bound; 2]);
    }

    #[test]
    fn beats_apart_goes_on_with_probe_rest_unless_overruled() {
        assert!(!is_common(false, false, false));
        assert!(is_common(false, false, true));
        assert!(!is_common(false, true, true));
        assert!(is_common(true, true, false));
        assert!(is_common(true, true, true));
    }

    #[test]
    fn with_the_part_reflections_stay_apart_from_the_gathering() {
        let has_to = |n: u64| [n % 131 < 20, n % 131 < 20];
        let (mut mirrors, mut gather) = (Beat::new(0), Beat::new(HALF_US));
        let (mut both, mut one) = (0u64, 0u64);
        for n in 1..10_000u64 {
            let now = n * 13_333;
            let [m_must, g_must] = has_to(n);
            mirrors.frame(now, false);
            gather.frame(now, false);
            let m = mirrors.choose_in(now, true, Change::Nothing, m_must, true);
            let g = gather.choose_in(now, true, Change::Nothing, g_must, true);
            if now > 5_000_000 && matches!(m, Step::Due | Step::Rests) && matches!(g, Step::Due | Step::Rests) {
                both += u64::from(m == Step::Due && g == Step::Due);
                one += u64::from((m == Step::Due) != (g == Step::Due));
            }
        }
        assert!(one > 500 && both <= one / 50, "{both} with both, {one} with one");
    }

    #[test]
    fn slow_place_keeps_phase_and_matches_next_place_at_thirty() {
        for now in (0..200_000).step_by(37) {
            for place in [0, THIRD_US, HALF_US, TWO_THIRDS_US] {
                assert_eq!(next_slow_place(now, place, PERIOD_US), next_place(now, place), "{now} {place}");
                for period in [PERIOD_US, 2 * PERIOD_US, 3 * PERIOD_US, 6 * PERIOD_US] {
                    let next = next_slow_place(now, place, period);
                    let guard = period.saturating_sub(HALF_US).max(HALF_US);
                    assert_eq!(next % PERIOD_US, place, "{now} {place} {period}");
                    assert!((guard - 1..guard - 1 + PERIOD_US).contains(&(next - now)), "{now} {place} {period}: {next}");
                }
            }
        }
    }

    #[test]
    fn live_place_change_moves_reflections_off_the_caches_and_back() {
        let (mut caches, mut mirrors) = (Beat::new(0), Beat::new(0));
        let (mut apart_both, mut apart_mir, mut back_both, mut back_mir) = (0u64, 0u64, 0u64, 0u64);
        for n in 1..2_000u64 {
            let now = n * 12_346;
            if n == 200 {
                mirrors.set_place(TWO_THIRDS_US);
            } else if n == 1_200 {
                mirrors.set_place(0);
            }
            caches.frame(now, false);
            mirrors.frame(now, false);
            let c = caches.choose_in(now, true, Change::Nothing, false, true);
            let m = mirrors.choose_in(now, true, Change::Nothing, false, true);
            if (400..1_200).contains(&n) && m == Step::Due {
                apart_mir += 1;
                apart_both += u64::from(c == Step::Due);
            } else if n >= 1_400 && m == Step::Due {
                back_mir += 1;
                back_both += u64::from(c == Step::Due);
            }
        }
        assert!(apart_mir > 250 && apart_both * 5 < apart_mir, "apart: {apart_both}/{apart_mir}");
        assert!(back_mir > 150 && back_both == back_mir, "back: {back_both}/{back_mir}");
    }

    #[test]
    fn with_beats_even_all_four_stay_apart_and_keep_their_rates() {
        use super::super::water_rest::Turn;
        for frame_us in [16_667u64, 13_333, 12_346, 11_111, 8_333] {
            let (mut caches, mut mirrors) = (Beat::new(0), Beat::new(TWO_THIRDS_US));
            let (mut light, mut slow_due) = (Turn { due_us: 0 }, 0u64);
            let (mut now, mut start_us, mut end_us) = (0u64, 0u64, 0u64);
            let (mut counts, mut pg, mut heavy2, mut heavy3) = ([0u64; 4], 0u64, 0u64, 0u64);
            for n in 1..=2_700u64 {
                let jitter = ((n.wrapping_mul(2_654_435_761) >> 24) as i64 % 2_401) - 1_200;
                now = now.saturating_add((frame_us as i64 + jitter).max(4_000) as u64);
                caches.frame(now, false);
                mirrors.frame(now, false);
                let c = caches.choose_in(now, true, Change::Nothing, false, true) == Step::Due;
                let g = now + 1_500 >= slow_due;
                if g {
                    let next = slow_due.saturating_add(2 * PERIOD_US);
                    slow_due = if slow_due % PERIOD_US == HALF_US && next >= now.saturating_add(HALF_US) {
                        next
                    } else {
                        next_slow_place(now, HALF_US, 2 * PERIOD_US)
                    };
                }
                let defer = g && now < light.due_us.saturating_add(HALF_US);
                let e = !defer && light.runs(false, now);
                if e && light.due_us % PERIOD_US != THIRD_US {
                    light.due_us = next_place(now, THIRD_US);
                }
                let m = mirrors.choose_in(now, true, Change::Nothing, false, true) == Step::Due;
                if n == 300 {
                    start_us = now;
                }
                if n > 300 {
                    end_us = now;
                    let ran = [c, g, e, m];
                    for i in 0..4 {
                        counts[i] += u64::from(ran[i]);
                    }
                    let heavy = u64::from(c) + u64::from(g) + u64::from(e);
                    pg += u64::from(c && g);
                    heavy2 += u64::from(heavy >= 2);
                    heavy3 += u64::from(heavy == 3);
                }
            }
            let secs = (end_us - start_us) as f64 / 1e6;
            let hz = counts.map(|c| c as f64 / secs);
            assert!((29.0..=31.0).contains(&hz[0]), "{frame_us}: caches {hz:?}");
            assert!((14.5..=15.5).contains(&hz[1]), "{frame_us}: gather {hz:?}");
            assert!((29.0..=31.0).contains(&hz[2]), "{frame_us}: estimate {hz:?}");
            assert!((29.0..=31.0).contains(&hz[3]), "{frame_us}: mirrors {hz:?}");
            assert_eq!(heavy3, 0, "{frame_us}: 3 heavy collided");
            if frame_us <= 13_333 {
                assert_eq!(pg, 0, "{frame_us}: probe+gather collided {pg} times");
            }
            if frame_us <= 8_333 {
                assert_eq!(heavy2, 0, "{frame_us}: two heavy passes collided {heavy2} times at 120 fps");
            }
        }
    }

    #[test]
    fn beats_even_tail_appears_only_when_active() {
        assert_eq!(told_with_even([10, 5, 280, 5], [140, 2], [0; 4]), told([10, 5, 280, 5], [140, 2]));
        assert_eq!(told_with_even([300, 0, 0, 0], [0, 0], [0; 4]), None);
        let line = told_with_even([10, 5, 280, 5], [0, 0], [100, 3, 95, 2]).unwrap();
        assert!(line.ends_with("; beats_even: our light at its turn in 100 (3 with the caches), reflections at theirs in 95 (2 with the caches)"), "{line}");
        let alone = told_with_even([300, 0, 0, 0], [0, 0], [50, 0, 50, 0]).unwrap();
        assert_eq!(alone, "the beats: beats_even: our light at its turn in 50 (0 with the caches), reflections at theirs in 50 (0 with the caches)");
    }

    #[test]
    fn next_place_in_aligns_on_fixed_50ms_grid() {
        let period = super::super::motion_rest::FAST_PERIOD_US;
        for now in (0..300_000).step_by(37) {
            for place in [0, period / 2] {
                let next = next_place_in(now, place, period);
                assert_eq!(next % period, place, "{now} {place}");
                assert!((period / 2 - 1..period / 2 + period).contains(&(next - now)), "{now} {place}: {next}");
            }
        }
    }

    #[test]
    fn beats_even_at_speed_keeps_fog_caches_gather_and_mirrors_apart() {
        let fast = super::super::motion_rest::FAST_PERIOD_US;
        for frame_us in [16_667u64, 14_085, 11_111, 8_333, 6_944, 5_000] {
            let (mut fog, mut caches, mut mirrors) = (Beat::placed(0, fast / 2), Beat::new(0), Beat::new(TWO_THIRDS_US));
            let mut slow_due = 0u64;
            let (mut now, mut start_us, mut end_us) = (0u64, 0u64, 0u64);
            let (mut counts, mut heavy2, mut heavy3) = ([0u64; 4], 0u64, 0u64);
            let frames = 22_000_000 / frame_us;
            let warm = 2_000_000 / frame_us + 20;
            for n in 1..=frames {
                now = now.saturating_add(frame_us);
                let mut due_mask = 0u8;
                fog.frame(now, false);
                let f = fog.choose_in_with_busy(now, true, Change::Nothing, false, true, fast, false);
                if f == Step::Due {
                    due_mask |= 1 << 0;
                }
                caches.frame(now, false);
                let c = caches.choose_in_with_busy(now, true, Change::Nothing, false, true, fast, (due_mask & 1) != 0);
                if c == Step::Due {
                    due_mask |= 1 << 1;
                }
                let g_due = now + 1_500 >= slow_due;
                let g_defer = g_due && (due_mask & 3) != 0 && now < slow_due.saturating_add(PERIOD_US + 4_000);
                let g = g_due && !g_defer;
                if g {
                    let next = slow_due.saturating_add(2 * PERIOD_US);
                    slow_due = if slow_due % PERIOD_US == HALF_US && next >= now.saturating_add(HALF_US) {
                        next
                    } else {
                        next_slow_place(now, HALF_US, 2 * PERIOD_US)
                    };
                    due_mask |= 1 << 2;
                }
                mirrors.frame(now, false);
                let m = mirrors.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, (due_mask & 7) != 0);
                if n == warm {
                    start_us = now;
                }
                if n > warm {
                    end_us = now;
                    let ran = [f == Step::Due, c == Step::Due, g, m == Step::Due];
                    for i in 0..4 {
                        counts[i] += u64::from(ran[i]);
                    }
                    let heavy = u64::from(ran[0]) + u64::from(ran[1]) + u64::from(ran[2]);
                    heavy2 += u64::from(heavy >= 2);
                    heavy3 += u64::from(heavy == 3);
                }
            }
            let secs = (end_us - start_us) as f64 / 1e6;
            let hz = counts.map(|c| c as f64 / secs);
            assert!((19.0..=21.0).contains(&hz[0]), "{frame_us}: fog {hz:?}");
            assert!((19.0..=21.0).contains(&hz[1]), "{frame_us}: caches {hz:?}");
            assert!((14.2..=15.8).contains(&hz[2]), "{frame_us}: gather {hz:?}");
            assert!((29.0..=31.0).contains(&hz[3]), "{frame_us}: mirrors {hz:?}");
            assert_eq!(heavy3, 0, "{frame_us}: 3 heavy passes collided {heavy3} times");
            assert_eq!(heavy2, 0, "{frame_us}: 2 heavy passes collided {heavy2} times");
        }
    }

    #[test]
    fn cache_wake_steps_mark_woke_timestamp_and_steady_steps_do_not() {
        assert!(is_cache_wake(Step::Calm));
        assert!(is_cache_wake(Step::Lamp));
        assert!(is_cache_wake(Step::Held));
        assert!(!is_cache_wake(Step::Due));
        assert!(!is_cache_wake(Step::Rests));
        chose(Who::Caches, Step::Lamp);
        assert!(caches_woke_us() > 0);
    }

    #[test]
    fn beats_balance_cuts_mirror_cache_collisions_and_evens_frame_work() {
        // Fog alone never defers Caches, Gather, or Mirrors.
        let fog_only = 1u8 << Stage::Fog as u8;
        for took in [8_333u64, 13_333, 16_667, 22_222] {
            for stage in [Stage::Fog, Stage::Caches, Stage::Gather, Stage::Mirrors] {
                assert!(!defer_for_balance(stage, fog_only, took), "{stage:?} {took}");
            }
        }
        let c_bit = 1u8 << Stage::Caches as u8;
        let g_bit = 1u8 << Stage::Gather as u8;
        assert!(!defer_for_balance(Stage::Gather, c_bit, 22_222));
        assert!(defer_for_balance(Stage::Gather, c_bit, 16_667));
        assert!(defer_for_balance(Stage::Mirrors, c_bit | g_bit, 22_222), "always blocks 3-way");
        assert!(!defer_for_balance(Stage::Mirrors, c_bit, 22_222), "45 fps holds 2/3 grid");
        assert!(defer_for_balance(Stage::Mirrors, c_bit, 16_667), "60 fps avoids Caches");
        assert!(!defer_for_balance(Stage::Mirrors, g_bit, 16_667), "60 fps pairs Mirrors+Gather opposite Caches");
        assert!(defer_for_balance(Stage::Mirrors, g_bit, 13_333), "75 fps separates all three");

        // End-to-end 30 Hz spread across 45, 50, 60, 75, and 90 fps with jitter: zero Hz loss, low M+C, low 3-way spikes.
        for frame_us in [22_222u64, 20_000, 16_667, 13_333, 11_111] {
            let (mut fog, mut caches, mut gather, mut mirrors) = (
                Beat::placed(0, THIRD_US),
                Beat::new(0),
                Beat::placed(0, THIRD_US),
                Beat::placed(0, TWO_THIRDS_US),
            );
            let (mut now, mut start_us, mut end_us) = (0u64, 0u64, 0u64);
            let (mut m_due, mut m_with_c, mut all3, mut counts) = (0u64, 0u64, 0u64, [0u64; 4]);
            for n in 1..=2_700u64 {
                let jitter = ((n.wrapping_mul(2_654_435_761) >> 24) as i64 % 2_001) - 1_000;
                now = now.saturating_add((frame_us as i64 + jitter).max(4_000) as u64);
                fog.frame(now, false);
                caches.frame(now, false);
                gather.frame(now, false);
                mirrors.frame(now, false);
                let mut ran = 0u8;
                let f = fog.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, false);
                if f != Step::Rests { ran |= 1 << Stage::Fog as u8; }
                let c = caches.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, defer_for_balance(Stage::Caches, ran, caches.took_us()));
                if c != Step::Rests { ran |= 1 << Stage::Caches as u8; }
                let g = gather.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, defer_for_balance(Stage::Gather, ran, gather.took_us()));
                if g != Step::Rests { ran |= 1 << Stage::Gather as u8; }
                let m = mirrors.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, defer_for_balance(Stage::Mirrors, ran, mirrors.took_us()));
                if n == 300 { start_us = now; }
                if n > 300 {
                    end_us = now;
                    for (i, step) in [f, c, g, m].into_iter().enumerate() {
                        counts[i] += u64::from(step != Step::Rests);
                    }
                    if m == Step::Due {
                        m_due += 1;
                        m_with_c += u64::from(c != Step::Rests);
                    }
                    all3 += u64::from(c != Step::Rests && g != Step::Rests && m != Step::Rests);
                }
            }
            let secs = (end_us - start_us) as f64 / 1e6;
            let hz = counts.map(|x| x as f64 / secs);
            for (i, rate) in hz.into_iter().enumerate() {
                assert!((28.0..=31.0).contains(&rate), "{frame_us} pass {i}: hz={hz:?}");
            }
            if frame_us <= 20_000 {
                assert_eq!(all3, 0, "{frame_us}: 3-way C+G+M collided {all3} times");
            } else {
                assert!(all3 <= 40, "{frame_us}: 3-way C+G+M collided {all3} times");
            }
            if frame_us <= 16_667 {
                assert!(m_with_c * 15 <= m_due, "{frame_us}: M+C={m_with_c}/{m_due}");
            } else {
                assert!(m_with_c * 100 <= m_due * 55, "{frame_us}: M+C={m_with_c}/{m_due}");
            }
        }

        assert_eq!(format_balance_line([0; 6]), None);
        assert_eq!(
            format_balance_line([300, 2, 180, 12, 60, 45]).as_deref(),
            Some("beats_balance: 300 frames (3-way C+G+M 2, mirrors due 180 with caches 12, gather with caches 60, deferred 45; XIAOHU_NATIVE_PC_BEATS_BALANCE=0: not)")
        );
    }

    const FOUR: [Three; 4] = [Three::Fog, Three::Caches, Three::Gather, Three::Mirrors];

    fn run_slow_even(
        mask: u8,
        frames: u64,
        warm: u64,
        took: impl Fn(u64) -> u64,
        event: impl Fn(u64, Three) -> (bool, Change, bool),
    ) -> ([u64; 4], [u64; 5], u64, u64, u64) {
        let mut beats = [Beat::placed(0, HALF_US), Beat::new(0), Beat::new(HALF_US), Beat::new(0)];
        let mut even = EvenSlow::new();
        let (mut rested, mut together, mut on_end, mut max_on_end) = ([0u64; 4], [0u64; 5], [0u64; 4], 0u64);
        let (mut now, mut flips, mut last_on, mut fog_calm_slow) = (0u64, 0u64, false, 0u64);
        for n in 1..=frames {
            now += took(n);
            even.step(now);
            if n > warm && even.on != last_on {
                flips += 1;
            }
            last_on = even.on;
            let mut in_frame = 0usize;
            for (i, beat) in beats.iter_mut().enumerate() {
                let who = FOUR[i];
                let eligible = (mask & (1u8 << (who as u8))) != 0;
                beat.stands_at(Some(Place::even(n, who, mask, &even)));
                let (anew, change, wanted) = event(n, who);
                beat.frame(now, anew || !eligible);
                let step = beat.choose_in(now, eligible, change, wanted, true);
                let rests = step == Step::Rests;
                on_end[i] = if rests { on_end[i] + 1 } else { 0 };
                if n > warm {
                    if rests {
                        rested[i] += 1;
                        max_on_end = max_on_end.max(on_end[i]);
                        in_frame += 1;
                    }
                    if i == 0 && step == Step::Calm && !anew && change != Change::Whole {
                        fog_calm_slow += 1;
                    }
                }
            }
            if n > warm {
                together[in_frame] += 1;
            }
        }
        (rested, together, max_on_end, flips, fog_calm_slow)
    }

    #[test]
    fn rest_slow_even_steady_27_30_33_and_41ms_never_doubles_and_keeps_rate() {
        for took_us in [27_000u64, 30_000, 33_000, 41_600] {
            let (rested, together, max_on_end, flips, fog_calm) = run_slow_even(0b1111, 1_300, 300, |_| took_us, |_, _| (false, Change::Nothing, false));
            assert_eq!(together, [0, 1_000, 0, 0, 0], "{took_us}: {together:?}");
            assert_eq!(max_on_end, 1, "{took_us}: rested twice on end");
            assert_eq!(flips, 0, "{took_us}: mode chattered");
            assert_eq!(fog_calm, 0, "{took_us}: fog dropped kept on slow frame");
            // Fog & Mirrors rest 1/6 (166..167), Caches & Gather rest 2/6 (333..334); every pass >= 15.8 Hz down to 24 fps, >= 20 Hz at 27..33 ms.
            assert!((165..=168).contains(&rested[0]) && (165..=168).contains(&rested[3]), "{took_us}: {rested:?}");
            assert!((332..=335).contains(&rested[1]) && (332..=335).contains(&rested[2]), "{took_us}: {rested:?}");
            for r in rested {
                let hz = (1_000 - r) as f64 * 1_000.0 / took_us as f64;
                assert!(hz >= 15.8, "{took_us}: {hz:.2} Hz below floor ({rested:?})");
                if took_us <= 33_000 {
                    assert!(hz >= 20.0, "{took_us}: {hz:.2} Hz below 20 Hz ({rested:?})");
                }
            }
        }
    }

    #[test]
    fn rest_slow_even_waver_around_25ms_has_no_chatter_and_no_cliff() {
        // 24 / 26 ms waver (mean 25.0 ms < 25.5 ms): stays out of slow mode with 0 flips and never triggers Step::Calm on 26 ms frames.
        let (rested, _, max_on_end, flips, fog_calm) = run_slow_even(0b1111, 1_300, 300, |n| if n % 2 == 0 { 24_000 } else { 26_000 }, |_, _| (false, Change::Nothing, false));
        assert_eq!((flips, fog_calm), (0, 0), "24/26 ms waver must neither chatter nor spike Calm");
        assert!(rested.iter().all(|&r| r >= 200) && max_on_end == 1, "{rested:?}");

        // 24.8 / 26.8 ms waver (mean 25.8 ms) engages once and stays engaged even after rests shorten frames by 1.5 ms (23.3 / 25.3 ms).
        let mut even = EvenSlow::new();
        let (mut now, mut flips, mut last) = (0u64, 0u32, false);
        for n in 1..=400u64 {
            let dt = if n <= 120 {
                if n % 2 == 0 { 24_800 } else { 26_800 }
            } else if n <= 260 {
                if n % 2 == 0 { 23_300 } else { 25_300 }
            } else {
                21_000
            };
            now += dt;
            even.step(now);
            if even.on != last {
                flips += 1;
                last = even.on;
            }
            if (80..=260).contains(&n) {
                assert!(even.on, "dropped out during waver/post-rest at frame {n}: {even:?}");
            }
        }
        assert!(!even.on && flips == 2, "expected single enter + single exit, got flips={flips}, {even:?}");
    }

    #[test]
    fn rest_slow_even_cut_lamp_room_flash_and_turn_wake_at_once_at_27_30_33ms() {
        for took_us in [27_000u64, 30_000, 33_000] {
            let mut beats = [Beat::placed(0, HALF_US), Beat::new(0), Beat::new(HALF_US), Beat::new(0)];
            let mut even = EvenSlow::new();
            let mut now = 0u64;
            for n in 1..=250u64 {
                now += took_us;
                even.step(now);
                for (i, beat) in beats.iter_mut().enumerate() {
                    beat.stands_at(Some(Place::even(n, FOUR[i], 0b1111, &even)));
                    beat.frame(now, false);
                    let _ = beat.choose_in(now, true, Change::Nothing, false, true);
                }
            }
            assert!(even.on, "{took_us}");

            // Cut wakes all four immediately on frame 0 and holds for full 2 s CALM_US, then resumes resting.
            let cut_at = now + took_us;
            let mut rested_during_calm = 0u32;
            let mut rested_after_calm = 0u32;
            for step_n in 0..160u64 {
                let n = 251 + step_n;
                now += took_us;
                even.step(now);
                for (i, beat) in beats.iter_mut().enumerate() {
                    beat.stands_at(Some(Place::even(n, FOUR[i], 0b1111, &even)));
                    beat.frame(now, step_n == 0);
                    let s = beat.choose_in(now, true, Change::Nothing, false, true);
                    if step_n == 0 {
                        assert_eq!(s, Step::Calm, "{took_us} cut frame must wake {i}");
                    } else if now < cut_at + super::super::probe_rest::CALM_US {
                        rested_during_calm += u32::from(s == Step::Rests);
                    } else {
                        rested_after_calm += u32::from(s == Step::Rests);
                    }
                }
            }
            assert_eq!(rested_during_calm, 0, "{took_us}: rested during 2 s calm");
            assert!(rested_after_calm >= 40, "{took_us}: did not resume resting after calm ({rested_after_calm})");

            // Lamp, turn, room/flash (Change::Whole), and hitch > EVEN_HITCH_US all wake on frame 0.
            let n = 420;
            now += took_us;
            even.step(now);
            for (i, beat) in beats.iter_mut().enumerate() {
                beat.stands_at(Some(Place::even(n, FOUR[i], 0b1111, &even)));
                beat.frame(now, false);
                let (chg, want) = if i == 1 { (Change::Lamp, false) } else if i == 2 { (Change::Nothing, true) } else { (Change::Nothing, false) };
                let s = beat.choose_in(now, true, chg, want, true);
                if i == 1 || i == 2 {
                    assert_eq!(s, Step::Lamp, "{took_us}: lamp/turn must wake pass {i}");
                }
            }
            now += took_us;
            even.step(now);
            for (i, beat) in beats.iter_mut().enumerate() {
                beat.stands_at(Some(Place::even(n + 1, FOUR[i], 0b1111, &even)));
                beat.frame(now, false);
                let chg = if i == 1 { Change::Whole } else { Change::Nothing };
                let s = beat.choose_in(now, true, chg, false, true);
                if i == 1 {
                    assert_eq!(s, Step::Calm, "{took_us}: room/flash Change::Whole must wake Caches");
                }
            }
            now += EVEN_HITCH_US + 1;
            even.step(now);
            for (i, beat) in beats.iter_mut().enumerate() {
                beat.stands_at(Some(Place::even(n + 2, FOUR[i], 0b1111, &even)));
                beat.frame(now, false);
                assert_eq!(beat.choose_in(now, true, Change::Nothing, false, true), Step::Calm, "{took_us}: hitch must wake {i}");
            }
        }
    }

    #[test]
    fn rest_slow_even_with_ray_reconstruction_rotates_caches_and_fog_and_respects_15hz_floor() {
        let rr_mask = (1u8 << (Three::Fog as u8)) | (1u8 << (Three::Caches as u8));
        // 27, 30, 33 ms: 2-slot [Caches, Fog], 50% each (15.2..18.5 Hz), never both together.
        for took_us in [27_000u64, 30_000, 33_000] {
            let (rested, together, max_on_end, flips, fog_calm) = run_slow_even(rr_mask, 1_300, 300, |_| took_us, |_, _| (false, Change::Nothing, false));
            assert_eq!(together, [0, 1_000, 0, 0, 0], "{took_us}: {together:?}");
            assert_eq!((rested[0], rested[1], rested[2], rested[3], max_on_end, flips, fog_calm), (500, 500, 0, 0, 1, 0, 0), "{took_us}");
            let hz = 500.0 * 1_000.0 / took_us as f64;
            assert!(hz >= 15.1, "{took_us}: {hz:.2} Hz");
        }
        // 37 ms and 41.6 ms (24–27 fps): below_30 shifts to 3-slot [Caches, Fog, None] so both stay >= 16.0 Hz.
        for took_us in [37_000u64, 41_600] {
            let (rested, together, max_on_end, flips, fog_calm) = run_slow_even(rr_mask, 1_300, 300, |_| took_us, |_, _| (false, Change::Nothing, false));
            assert_eq!(together[2..], [0, 0, 0], "{took_us}: {together:?}");
            assert!((332..=335).contains(&rested[0]) && (332..=335).contains(&rested[1]) && max_on_end == 1 && flips == 0 && fog_calm == 0, "{took_us}: {rested:?}");
            let hz = (1_000 - rested[1]) as f64 * 1_000.0 / took_us as f64;
            assert!(hz >= 15.9, "{took_us}: {hz:.2} Hz");
        }
    }

    #[test]
    fn rest_slow_even_log_line_reports_below_39_fps_rests() {
        assert_eq!(told_with_slow([300, 0, 0, 0], [0, 0], [0; 4], (0, 0, 0, [0; 5])), None);
        let line = told_with_slow([300, 0, 0, 0], [0, 0], [0; 4], (300, 294, 0, [48, 98, 98, 50, 150])).unwrap();
        assert_eq!(
            line,
            "the beats: rest_slow_even: rested below 39 fps in 294 of 300 slow frames (caches 98, gather 98, mirrors 50, fog 48, sky 150; 0 with two together; XIAOHU_NATIVE_PC_REST_SLOW_EVEN=0: not)"
        );
    }

    #[test]
    fn single_hitch_at_40_to_45_fps_never_latches_rest_slow_even() {
        for steady_us in [22_300u64, 22_700, 23_500, 24_500, 25_000] {
            for hitch_us in [35_000u64, 45_000, 50_000, 58_000] {
                let mut even = EvenSlow::new();
                let mut now = 0u64;
                for n in 1..=600u64 {
                    now += if n == 200 { hitch_us } else { steady_us };
                    even.step(now);
                }
                assert!(!even.on, "steady={steady_us}, hitch={hitch_us}: stayed latched ({even:?})");
            }
        }
    }

    #[test]
    fn deferral_preserves_30hz_at_40_to_45_fps_and_2_to_1_vsync() {
        // 40 and 45 fps under beats_even (Fog/Caches/Gather/Mirrors) and 60 Hz 2:1 V-Sync under beats_balance must never starve below 28 Hz.
        for (label, dts, balanced) in [
            ("40fps even", vec![25_000u64], false),
            ("45fps even", vec![22_222u64], false),
            ("40fps balance", vec![25_000u64], true),
            ("vsync60 2:1 balance", vec![16_667u64, 16_667, 33_333], true),
        ] {
            let (mut fog, mut caches, mut gather, mut mirrors) = (
                Beat::placed(0, if balanced { THIRD_US } else { TWO_THIRDS_US }),
                Beat::new(0),
                Beat::placed(0, if balanced { THIRD_US } else { HALF_US }),
                Beat::placed(0, TWO_THIRDS_US),
            );
            let (mut now, mut start_us, mut end_us) = (0u64, 0u64, 0u64);
            let mut counts = [0u64; 4];
            for n in 1..=900u64 {
                now += dts[(n as usize) % dts.len()];
                fog.frame(now, false);
                caches.frame(now, false);
                gather.frame(now, false);
                mirrors.frame(now, false);
                let (mut due, mut ran) = (0u8, 0u8);
                let f = fog.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, false);
                if f == Step::Due { due |= 1 << Stage::Fog as u8; }
                if f != Step::Rests { ran |= 1 << Stage::Fog as u8; }
                let c_defer = if balanced { defer_for_balance(Stage::Caches, ran & 1, caches.took_us()) } else { (due & 1) != 0 };
                let c = caches.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, c_defer);
                if c == Step::Due { due |= 1 << Stage::Caches as u8; }
                if c != Step::Rests { ran |= 1 << Stage::Caches as u8; }
                let g_defer = if balanced { defer_for_balance(Stage::Gather, ran & 3, gather.took_us()) } else { (due & 3) != 0 };
                let g = gather.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, g_defer);
                if g == Step::Due { due |= 1 << Stage::Gather as u8; }
                if g != Step::Rests { ran |= 1 << Stage::Gather as u8; }
                let m_defer = if balanced { defer_for_balance(Stage::Mirrors, ran & 7, mirrors.took_us()) } else { (due & 7) != 0 };
                let m = mirrors.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, m_defer);
                if n == 200 { start_us = now; }
                if n > 200 {
                    end_us = now;
                    for (i, step) in [f, c, g, m].into_iter().enumerate() {
                        counts[i] += u64::from(step != Step::Rests);
                    }
                }
            }
            let secs = (end_us - start_us) as f64 / 1e6;
            for (i, c) in counts.into_iter().enumerate() {
                let hz = c as f64 / secs;
                assert!((28.0..=31.5).contains(&hz), "{label} pass {i}: {hz:.2} Hz");
            }
        }
    }

    #[test]
    fn even_defer_scales_mirrors_off_50ms_caches_and_blocks_three_way_at_1440p() {
        let c_bit = 1u8 << Stage::Caches as u8;
        let g_bit = 1u8 << Stage::Gather as u8;
        let fast = super::super::motion_rest::FAST_PERIOD_US;
        // At 45 fps (22.2 ms): 33.3 ms grid does not disturb 0/1/3/2/3 spacing, but 50 ms Caches/Gather do defer and 3-way is always blocked.
        assert!(!defer_for_even_in(Stage::Gather, c_bit, 22_222, PERIOD_US, PERIOD_US));
        assert!(defer_for_even_in(Stage::Gather, c_bit, 22_222, fast, fast));
        assert!(!defer_for_even_in(Stage::Mirrors, c_bit, 22_222, PERIOD_US, PERIOD_US));
        assert!(defer_for_even_in(Stage::Mirrors, c_bit, 22_222, PERIOD_US, fast));
        assert!(defer_for_even_in(Stage::Mirrors, c_bit | g_bit, 24_000, PERIOD_US, PERIOD_US));

        // 45 fps cruising with 50 ms Caches + 50 ms Gather (at fast/2 = 25 ms) + 33.3 ms Mirrors: zero C+G or 3-way stacks, ~half M+C, full Hz.
        let (mut caches, mut gather, mut mirrors) = (Beat::new(0), Beat::placed(0, fast / 2), Beat::placed(0, TWO_THIRDS_US));
        let (mut now, mut start_us, mut end_us) = (0u64, 0u64, 0u64);
        let (mut cg, mut cm, mut all3, mut counts) = (0u64, 0u64, 0u64, [0u64; 3]);
        for n in 1..=1_200u64 {
            let jitter = ((n.wrapping_mul(2_654_435_761) >> 24) as i64 % 1_601) - 800;
            now = now.saturating_add((22_222i64 + jitter) as u64);
            caches.frame(now, false);
            gather.frame(now, false);
            mirrors.frame(now, false);
            let mut ran = 0u8;
            let c = caches.choose_in_with_busy(now, true, Change::Nothing, false, true, fast, false);
            if c != Step::Rests { ran |= c_bit; }
            let g_defer = defer_for_even_in(Stage::Gather, ran, gather.took_us(), fast, fast);
            let g = gather.choose_in_with_busy(now, true, Change::Nothing, false, true, fast, g_defer);
            if g != Step::Rests { ran |= g_bit; }
            let m_defer = defer_for_even_in(Stage::Mirrors, ran, mirrors.took_us(), PERIOD_US, fast);
            let m = mirrors.choose_in_with_busy(now, true, Change::Nothing, false, true, PERIOD_US, m_defer);
            if n == 200 { start_us = now; }
            if n > 200 {
                end_us = now;
                let [ca, ga, ma] = [c != Step::Rests, g != Step::Rests, m != Step::Rests];
                counts[0] += u64::from(ca);
                counts[1] += u64::from(ga);
                counts[2] += u64::from(ma);
                cg += u64::from(ca && ga);
                cm += u64::from(ca && ma);
                all3 += u64::from(ca && ga && ma);
            }
        }
        let secs = (end_us - start_us) as f64 / 1e6;
        let [c_hz, g_hz, m_hz] = counts.map(|x| x as f64 / secs);
        assert!((19.0..=21.0).contains(&c_hz) && (19.0..=21.0).contains(&g_hz) && (28.5..=31.0).contains(&m_hz), "{c_hz:.1}/{g_hz:.1}/{m_hz:.1}");
        assert_eq!((cg, all3), (0, 0), "C+G={cg}, all3={all3}");
        assert!(cm * 100 <= counts[2] * 25, "M+C too high: {cm}/{}", counts[2]);
    }
}
