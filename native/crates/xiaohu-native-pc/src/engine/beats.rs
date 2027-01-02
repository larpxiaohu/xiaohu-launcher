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
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::*};
use std::time::Instant;

use super::parts::{BEATS_APART, BEATS_EVEN, REST_SLOW, REST_SLOW_LESS};
use super::probe_rest::Step;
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

/// Notes the start of `stage` on the update thread and returns whether an earlier stage already ran a scheduled `Step::Due` turn in this frame.
pub(super) fn earlier_due(stage: Stage) -> bool {
    let idx = stage as u8;
    if idx <= STAGE_LAST.swap(idx, Relaxed) {
        STAGE_DUE.store(0, Relaxed);
    }
    (STAGE_DUE.load(Relaxed) & ((1u8 << idx) - 1)) != 0
}

/// Records whether `stage` ran as a scheduled `Step::Due` turn in this frame (continuous `Step::Lamp`/`Calm`/`Held` runs do not mark the frame busy).
pub(super) fn note_due(stage: Stage, step: Step) {
    if step == Step::Due {
        STAGE_DUE.fetch_or(1u8 << (stage as u8), Relaxed);
    }
}

/// The three that rest in turns while the frames are slow, in the order in which the title asks for them in a frame, on one thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Three {
    Caches,
    Gather,
    Mirrors,
}

/// The number of the frame, for these three alone, and who of them asked last.
static NUMBER: AtomicU64 = AtomicU64::new(0);
static LAST: AtomicU8 = AtomicU8::new(u8::MAX);

/// Whether a frame begins as `who` asks, `last` having asked before: whoever does not come behind the last is the first of a new one. So it needs none of the
/// three in particular. (Without ray tracing the caches' part is not there, and where a switch leaves another out, neither is that.)
fn begins(last: u8, who: Three) -> bool {
    who as u8 <= last
}

/// Where somebody stands among the three in a frame, and how often they rest: [`REST_SLOW_LESS`] or [`REST_SLOW`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place {
    number: u64,
    who: Three,
    less: bool,
}

/// That, asked by each of the three once a frame. `None`: neither part is on, and nobody rests while the frames are slow. (With both it is the one that
/// rests more.)
pub(super) fn place(who: Three) -> Option<Place> {
    if begins(LAST.swap(who as u8, Relaxed), who) {
        NUMBER.fetch_add(1, Relaxed);
    }
    let (more, less) = (REST_SLOW.on(), REST_SLOW_LESS.on());
    (more || less).then(|| Place { number: NUMBER.load(Relaxed), who, less: !more })
}

/// Whether the frames have been so slow for a while that the console's pace leaves next to nothing to rest, and the three rest in turns instead.
///
/// It goes by a mean, for single frames go to and fro: one with a rest is shorter than the one behind it. It begins where the rests by the clock end
/// (`probe_rest`'s `SLOW_US`) and goes on until the frames are clearly shorter than what the rests themselves take off them, so that it does not turn itself
/// off. At the other end it leaves those alone who have their frames held to 30 a second: they would get older light and no frame more.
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

    /// Whether the three rest in turns in this frame. `place`: [`place`].
    pub(super) fn is_on(&self, place: Option<Place>, took_us: u64) -> bool {
        place.is_some() && self.on && took_us <= Self::HITCH_US
    }

    /// Whether whoever stands there rests in it then: in his own frames, and never in two on end, whatever became of the count.
    pub(super) fn rests(&self, place: Option<Place>, rested: bool) -> bool {
        place.is_some_and(|place| {
            let own = if place.less { place.number % self.one_in() == place.who as u64 } else { place.number % 2 == u64::from(place.who == Three::Gather) };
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

/// For the log: in how many frames since the last time the two fell together.
pub(crate) fn line() -> Option<String> {
    told_with_even(
        FRAMES.each_ref().map(|n| n.swap(0, Relaxed)),
        FOGS.each_ref().map(|n| n.swap(0, Relaxed)),
        EVEN.each_ref().map(|n| n.swap(0, Relaxed)),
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
                beat.stands_at(less.map(|less| Place { number: n, who: ALL[who], less }));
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
        let place = Some(Place { number: 0, who: Three::Caches, less: false });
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
            let place = Some(Place { number: 0, who: Three::Caches, less });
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
}
