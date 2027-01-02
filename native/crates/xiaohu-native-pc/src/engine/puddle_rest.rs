//! The map of the puddles rests while nothing new can come of it (`XIAOHU_NATIVE_PC_PUDDLE_REST=1`; off until it is measured).
//!
//! Render phase 42 ([`RECORD`]) draws the ground around the player, or around the vehicle the player sits in, from above into a picture of 64 x 64 points
//! for 15 x 15 m, and a program packs that into 4,096 bytes. The processor reads them back ([`ANSWER`]) to know how deep a foot or a wheel stands in a puddle.
//! Nothing on the card reads the picture. The title does this in every frame, in dry weather and on dry ground too: some 100 draws.
//!
//! The title moves the map in whole points (0.23 m), so on foot most frames draw the same ground from the same place. And a map without one puddle in it
//! says more than that the feet are dry: none comes under them before they have gone the 7.5 m to its edge. So ([`Rest`]):
//!
//! * **There is water in the last answer:** the map is made at each new point, once more [`READ_AFTER`] frames later, and every [`REFRESH_US`] for ground that
//!   gets wet or streams in. The second time is for the answer: the title fetches what the card has done by then only while it records the phase.
//! * **The last answer is dry all over:** once in [`DRY_STEP`] metres and every [`REFRESH_US`]. That holds in a car too.
//! * **Behind a cut, a load or a long fall** it runs [`SETTLES`] frames on end, until the answer is one for the new place.
//!
//! The title reads the answer by the place the map has in this frame, not by the one it was drawn for. Of a dry one that is no matter; where there is water
//! the map is drawn as soon as the two differ by one point, so the answer is no further off than the title's own, but for the frames it is on its way.
//!
//! The function and its place are Classic's (`crates/xiaohu-game/src/puddle_map.rs`, `XIAOHU_PUDDLE_MAP_HOLD`), of the same build; the rule for dry ground is
//! new here.
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use xiaohu_native_game::hooks::Function;

use super::parts::{PUDDLE_AT_SPEED, PUDDLE_REST};

/// `record(phase, number)`: all of render phase 42 (push r15; push r14; push r12; push rsi; push rdi).
const RECORD: Function = Function { rva: 0x122_D9D0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57], rip_relative: &[] };
/// The view in the phase that the function draws with, and in it the camera's place (three floats; the fourth row of its matrix).
const VIEW: usize = 0x7B0;
const PLACE: usize = 0xF0;
/// The answer as the processor has it: a byte for each point, nought where there is no water.
const ANSWER: usize = 0x84D_B974;
const ANSWER_LEN: usize = 64 * 64;

/// The engine's code that says so, compared before anything is put in place.
const READ_BY: [(usize, &[u8]); 6] = [
    // lea rdx, [rcx+20h]; mov r8d, 730h; add rsi, 7B0h: the phase's view is copied for who records it.
    (0x200_DBE8, &[0x48, 0x8D, 0x51, 0x20, 0x41, 0xB8, 0x30, 0x07, 0x00, 0x00, 0x48, 0x81, 0xC6, 0xB0, 0x07, 0x00, 0x00]),
    // lea rcx, [rsi+7B0h], in `record`.
    (0x122_DAC1, &[0x48, 0x8D, 0x8E, 0xB0, 0x07, 0x00, 0x00]),
    // call 328EF50h, in `record`: the packing and the fetching.
    (0x122_E0FD, &[0xE8, 0x4E, 0x0E, 0x06, 0x02]),
    // mov r8d, 1000h, and lea rcx, [84DB974h], in there.
    (0x328_F439, &[0x41, 0xB8, 0x00, 0x10, 0x00, 0x00]),
    (0x328_F455, &[0x48, 0x8D, 0x0D, 0x18, 0xC5, 0x24, 0x05]),
    // lea rsi, [84DB974h], in what the feet and wheels ask.
    (0x52D_B9CB, &[0x48, 0x8D, 0x35, 0xA2, 0xFF, 0x1F, 0x03]),
];

/// So many frames after a map was drawn the card is done with it, and another run fetches it.
const READ_AFTER: u32 = 4;
/// The longest without a run.
const REFRESH_US: u64 = 250_000;
/// So far may the map lie from where it was drawn while all of it is dry. The answer in hand can be for the run before the last, and two steps of this are
/// still well within the 7.5 m to the map's edge.
const DRY_STEP: f32 = 2.0;
/// The same for the height, which the title does not step: with water in the map, and without. (It takes in 2 m above and below.)
const RISE: f32 = 0.1;
const DRY_RISE: f32 = 0.5;
/// What is farther in one go is another place, of which the answer in hand knows nothing.
const ELSEWHERE: f32 = 6.0;
/// So many runs on end until the answer is one for the new place.
const SETTLES: u32 = 5;
/// At driving speed ([`FAST_SPEED_MPS`] and above), [`PUDDLE_AT_SPEED`] widens the dry step to [`FAST_DRY_STEP`] m
/// (still strictly inside the 7.5 m map half-width even two steps old at 70 m/s = 250 km/h) and caps wet refreshes to 20 Hz ([`FAST_WET_US`]).
const FAST_SPEED_MPS: f32 = 10.0;
const FAST_DRY_STEP: f32 = 2.5;
const FAST_WET_US: u64 = 50_000;
const SPEED_ALPHA: f32 = 0.15;
const SPEED_MAX_DT_US: u64 = 250_000;

/// What the last runs drew and what came back.
#[derive(Debug)]
struct Rest {
    place: Option<[f32; 3]>,
    /// Last seen position and timestamp (every frame, for horizontal speed estimation).
    last_seen: Option<([f32; 3], u64)>,
    speed_mps: f32,
    /// Runs still to come on end.
    settles: u32,
    /// Frames since the last run.
    frames: u32,
    ran_us: u64,
    /// A new place was drawn and nobody has fetched its answer.
    unread: bool,
    dry: bool,
}

impl Rest {
    const fn new() -> Rest {
        Rest { place: None, last_seen: None, speed_mps: 0.0, settles: 0, frames: 0, ran_us: 0, unread: false, dry: false }
    }

    fn track_speed(&mut self, place: [f32; 3], now_us: u64) {
        if let Some((was, was_us)) = self.last_seen {
            let dt_us = now_us.saturating_sub(was_us);
            let dist = (place[0] - was[0]).hypot(place[1] - was[1]);
            if dt_us > SPEED_MAX_DT_US || dist >= ELSEWHERE || !dist.is_finite() {
                self.speed_mps = 0.0;
            } else if dt_us >= 1_000 {
                let inst = (dist / (dt_us as f32 * 1e-6)).min(80.0);
                self.speed_mps = if self.speed_mps == 0.0 { inst } else { self.speed_mps + (inst - self.speed_mps) * SPEED_ALPHA };
            }
        }
        self.last_seen = Some((place, now_us));
    }

    /// Whether the phase runs in this frame, with its camera at `place`. When in doubt, it does.
    #[cfg(test)]
    fn runs(&mut self, place: [f32; 3], now_us: u64) -> bool {
        self.runs_with(place, now_us, true, false).0
    }

    /// Like [`Self::runs`], returning `(due, skipped_by_speed)` for live-toggleable `rest_on` ([`PUDDLE_REST`]) and `speed_on` ([`PUDDLE_AT_SPEED`]).
    fn runs_with(&mut self, place: [f32; 3], now_us: u64, rest_on: bool, speed_on: bool) -> (bool, bool) {
        let sound = place.iter().all(|v| v.is_finite());
        let Some(was) = self.place.filter(|_| sound) else {
            *self = Rest { place: sound.then_some(place), last_seen: sound.then_some((place, now_us)), settles: SETTLES - 1, ran_us: now_us, ..Rest::new() };
            return (true, false);
        };
        self.track_speed(place, now_us);
        let (far, rise) = ((place[0] - was[0]).hypot(place[1] - was[1]), (place[2] - was[2]).abs());
        let new = far > 0.0 || rise >= RISE;
        self.frames = self.frames.saturating_add(1);
        if far.max(rise) >= ELSEWHERE {
            self.settles = SETTLES;
            self.dry = false;
        }
        let elapsed = now_us.saturating_sub(self.ran_us);
        let due_base = !rest_on
            || self.settles > 0
            || elapsed >= REFRESH_US
            || if self.dry { far >= DRY_STEP || rise >= DRY_RISE } else { new || (self.unread && self.frames >= READ_AFTER) };
        let fast = speed_on && self.speed_mps >= FAST_SPEED_MPS;
        let due_fast = self.settles > 0
            || elapsed >= REFRESH_US
            || if self.dry {
                far >= FAST_DRY_STEP || rise >= DRY_RISE
            } else {
                elapsed >= FAST_WET_US && (new || (self.unread && self.frames >= READ_AFTER))
            };
        let due = if fast { due_fast } else { due_base };
        if !due {
            return (false, fast && due_base);
        }
        self.settles = self.settles.saturating_sub(1);
        // (A run soon after another one at the same place fetches nothing yet.)
        self.unread = new || (self.unread && self.frames < READ_AFTER);
        (self.place, self.frames, self.ran_us) = (Some(place), 0, now_us);
        (true, false)
    }

    /// A run is over, and this is what the answer in hand says: whether there is no water in it. Until a new place has settled none is believed.
    fn came_back(&mut self, dry: bool) {
        let dry = dry && self.settles == 0;
        // (The first water may be in an answer for a place before the last one: the last one's is still to be fetched.)
        self.unread |= self.dry && !dry;
        self.dry = dry;
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static REST: Mutex<Rest> = Mutex::new(Rest::new());
/// Frames since the last line: run, left out, how many of both had a dry answer in hand, and extra skips by [`PUDDLE_AT_SPEED`].
static RAN: AtomicU64 = AtomicU64::new(0);
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);
static DRY: AtomicU64 = AtomicU64::new(0);
static SPEED_SKIPPED: AtomicU64 = AtomicU64::new(0);
static SPEED_MPS_X10: AtomicU32 = AtomicU32::new(0);

fn rest() -> MutexGuard<'static, Rest> {
    REST.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the answer in hand has no water in it.
fn is_dry() -> bool {
    let first = (BASE.load(Acquire) + ANSWER) as *const u8;
    // SAFETY: the title's own array. Only the function we stand in for writes it, once a frame, and for this frame it is done; all others only read.
    let answer = unsafe { std::slice::from_raw_parts(first, ANSWER_LEN) };
    answer.iter().fold(0, |all, &water| all | water) == 0
}

unsafe extern "system" fn record(phase: usize, number: usize) -> u64 {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    let now_us = BEGAN.get_or_init(Instant::now).elapsed().as_micros() as u64;
    // SAFETY: the phase's object, whose view the function is about to read itself; the title copies it there before the frame is recorded.
    let place = unsafe { ((phase + VIEW + PLACE) as *const [f32; 3]).read_unaligned() };
    let rest_on = PUDDLE_REST.is_in_place() && PUDDLE_REST.works();
    let speed_on = PUDDLE_AT_SPEED.is_in_place() && PUDDLE_AT_SPEED.works();
    let (due, by_speed) = {
        let mut rest = rest();
        let out = rest.runs_with(place, now_us, rest_on, speed_on);
        DRY.fetch_add(u64::from(rest.dry), Relaxed);
        SPEED_MPS_X10.store((rest.speed_mps * 10.0).round().clamp(0.0, 9999.0) as u32, Relaxed);
        out
    };
    if !due {
        LEFT_OUT.fetch_add(1, Relaxed);
        if by_speed {
            SPEED_SKIPPED.fetch_add(1, Relaxed);
        }
        return 0;
    }
    RAN.fetch_add(1, Relaxed);
    // SAFETY: the function this stands in for, with its two arguments.
    let said = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, usize) -> u64>(ORIGINAL.load(Acquire))(phase, number) };
    rest().came_back(is_dry());
    said
}

/// For the log: in how many frames since the last time the map was made and left out, and how often no puddle was near.
pub(crate) fn line() -> Option<String> {
    let [ran, left_out, dry, by_speed] = [&RAN, &LEFT_OUT, &DRY, &SPEED_SKIPPED].map(|n| n.swap(0, Relaxed));
    (ran + left_out > 0).then(|| {
        let speed = if PUDDLE_AT_SPEED.is_in_place() {
            format!("; at speed: left out {by_speed} more ({:.1} m/s; XIAOHU_NATIVE_PC_PUDDLE_AT_SPEED=0: not)", SPEED_MPS_X10.load(Relaxed) as f32 / 10.0)
        } else {
            String::new()
        };
        format!("the puddles: their map was made in {ran} frames and left out of {left_out}; no puddle was near in {dry}{speed}")
    })
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let want_rest = PUDDLE_REST.wanted();
    let want_speed = PUDDLE_AT_SPEED.wanted();
    if !want_rest && !want_speed {
        return;
    }
    // SAFETY: code of the program mapped at `base`, by contract.
    let other = READ_BY.iter().find(|(at, code)| unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) } != *code);
    if let Some((at, _)) = other {
        let why = format!("+{at:#x} is not the code expected");
        if want_rest {
            PUDDLE_REST.is_not(&why);
        }
        if want_speed {
            PUDDLE_AT_SPEED.is_not(&why);
        }
        return;
    }
    BASE.store(base, Release);
    // SAFETY: by contract; the bytes are compared, and ours takes and gives what the engine's does.
    match unsafe { super::before(base, &RECORD, record as *const () as usize, &ORIGINAL, "the puddles") } {
        Ok(()) => {
            if want_rest {
                PUDDLE_REST.is_there("the map of the puddles is made where something new can come of it");
            }
            if want_speed {
                PUDDLE_AT_SPEED.is_there("at driving speed the map of the puddles refreshes at 20 Hz when wet and every 3 m when dry");
            }
        }
        Err(e) => {
            if want_rest {
                PUDDLE_REST.is_not(&e);
            }
            if want_speed {
                PUDDLE_AT_SPEED.is_not(&e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPS: u64 = 60;
    /// The steps in which the title moves the map.
    const POINT: f32 = 15.0 / 64.0;

    /// Goes straight on for so many frames at `speed` metres a second, as the title steps the map, and says which frames ran. `wet`: each answer has water.
    fn goes(rest: &mut Rest, from: u64, frames: u64, speed: f32, wet: bool) -> Vec<bool> {
        (from..from + frames)
            .map(|n| {
                let x = (n as f32 * speed / FPS as f32 / POINT).floor() * POINT;
                let ran = rest.runs([x, 20.0, 3.0], n * 1_000_000 / FPS);
                if ran {
                    rest.came_back(!wet);
                }
                ran
            })
            .collect()
    }

    fn count(ran: &[bool]) -> usize {
        ran.iter().filter(|ran| **ran).count()
    }

    #[test]
    fn standing_it_settles_and_then_runs_four_times_a_second() {
        for wet in [false, true] {
            let ran = goes(&mut Rest::new(), 0, 600, 0.0, wet);
            assert!(ran[..SETTLES as usize].iter().all(|ran| *ran));
            assert!((40..=48).contains(&count(&ran)), "{wet}: {}", count(&ran));
        }
    }

    #[test]
    fn on_dry_ground_it_rests_on_foot_and_in_a_car() {
        // (Metres a second, and the most of 600 frames that may run.)
        for (speed, most) in [(1.5, 50), (5.0, 50), (14.0, 85), (30.0, 170)] {
            let ran = goes(&mut Rest::new(), 0, 600, speed, false);
            assert!(count(&ran) <= most, "{speed}: {}", count(&ran));
        }
    }

    #[test]
    fn by_water_every_new_point_is_drawn_at_once_and_fetched_once() {
        let mut rest = Rest::new();
        goes(&mut rest, 0, 60, 0.0, true);
        let ran: Vec<bool> = (0..9).map(|n| rest.runs([POINT, 20.0, 3.0], 1_000_000 + n * 16_000)).collect();
        assert_eq!(ran, [true, false, false, false, true, false, false, false, false]);
        // Walking, a point comes every nine frames, and two of them run. In a car each frame does, as ever.
        let walked = count(&goes(&mut Rest::new(), 0, 600, 1.5, true));
        assert!((120..=145).contains(&walked), "{walked}");
        assert_eq!(count(&goes(&mut Rest::new(), 0, 600, 15.0, true)), 600);
    }

    #[test]
    fn the_first_water_seen_has_its_place_fetched() {
        let mut rest = Rest::new();
        goes(&mut rest, 0, 60, 0.0, false);
        assert!(rest.dry && !rest.runs([1.0, 20.0, 3.0], 1_010_000), "a metre on dry ground is nothing new");
        assert!(rest.runs([2.0, 20.0, 3.0], 1_020_000));
        rest.came_back(false);
        let ran: Vec<bool> = (1..7).map(|n| rest.runs([2.0, 20.0, 3.0], 1_020_000 + n * 16_000)).collect();
        assert_eq!(ran, [false, false, false, true, false, false]);
    }

    #[test]
    fn a_dry_answer_is_used_up_before_its_edge_is_under_the_feet() {
        // An answer can be two steps old, with a frame's way at 250 km/h on top of each.
        const { assert!(2.0 * (DRY_STEP + 70.0 / 60.0) < 7.5) };
        const { assert!(ELSEWHERE < 7.5 && DRY_STEP < ELSEWHERE && 2.0 * DRY_RISE < 2.0) };
    }

    #[test]
    fn another_place_settles_and_believes_no_answer_till_then() {
        let mut rest = Rest::new();
        goes(&mut rest, 0, 60, 0.0, false);
        let mut ran = Vec::new();
        for n in 0..7 {
            ran.push(rest.runs([500.0, 20.0, 3.0], 1_000_000 + n * 16_000));
            if ran[n as usize] {
                rest.came_back(true);
            }
            assert_eq!(rest.dry, n + 1 >= u64::from(SETTLES), "{n}");
        }
        assert_eq!(ran, [true, true, true, true, true, false, false]);
    }

    #[test]
    fn height_counts_and_nonsense_always_runs() {
        let mut rest = Rest::new();
        goes(&mut rest, 0, 60, 0.0, false);
        assert!(!rest.runs([0.0, 20.0, 3.4], 1_010_000) && rest.runs([0.0, 20.0, 3.5], 1_020_000), "dry");
        goes(&mut rest, 62, 10, 0.0, true);
        assert!(!rest.runs([0.0, 20.0, 3.05], 1_190_000) && rest.runs([0.0, 20.0, 3.11], 1_200_000), "by water");
        assert!((0..20).all(|n| rest.runs([f32::NAN, 20.0, 3.0], 1_300_000 + n)));
    }

    /// What the displacement at the end of a piece of [`READ_BY`] reaches.
    fn reached(piece: usize) -> usize {
        let (rva, code) = READ_BY[piece];
        (rva + code.len()).wrapping_add_signed(i32::from_le_bytes(*code.last_chunk().unwrap()) as isize)
    }

    #[test]
    fn the_places_are_the_ones_the_engines_code_names() {
        assert_eq!([reached(4), reached(5)], [ANSWER; 2]);
        assert_eq!(reached(2), 0x328_EF50);
        let last = |piece: usize| u32::from_le_bytes(*READ_BY[piece].1.last_chunk().unwrap()) as usize;
        assert_eq!([last(0), last(1), last(3)], [VIEW, VIEW, ANSWER_LEN]);
    }

    #[test]
    fn at_driving_speed_wet_caps_at_20hz_and_dry_widens_safely() {
        // Two fast dry steps plus one frame at 250 km/h (70 m/s) stay within the 7.5 m half-width.
        const { assert!(2.0 * (FAST_DRY_STEP + 70.0 / 60.0) < 7.5) };
        let run_speed = |speed: f32, wet: bool, rest_on: bool, speed_on: bool| {
            let mut r = Rest::new();
            let (mut ran, mut by_speed) = (0usize, 0usize);
            for n in 0..600u64 {
                let x = (n as f32 * speed / FPS as f32 / POINT).floor() * POINT;
                let (due, extra) = r.runs_with([x, 20.0, 3.0], n * 1_000_000 / FPS, rest_on, speed_on);
                if due {
                    ran += 1;
                    r.came_back(!wet);
                }
                if extra {
                    by_speed += 1;
                }
            }
            (ran, by_speed)
        };
        // Walking at 1.5 m/s with puddle_at_speed alone leaves (nearly) every frame untouched: the place comes in whole points, and a step looks fast for a frame.
        let (walked, left) = run_speed(1.5, true, false, true);
        assert!(walked >= 597 && walked + left == 600, "walked={walked}, left={left}");
        // Driving at 25 m/s on wet roads: puddle_rest runs all 600 frames; puddle_at_speed cuts it to ~20 Hz (~200/600).
        let (wet_base, _) = run_speed(25.0, true, true, false);
        let (wet_fast, wet_extra) = run_speed(25.0, true, true, true);
        assert_eq!(wet_base, 600);
        assert!(wet_fast <= 220 && wet_extra >= 380, "wet_fast={wet_fast}, wet_extra={wet_extra}");
        // Driving at 25 m/s on dry roads: fewer runs than puddle_rest alone.
        let (dry_base, _) = run_speed(25.0, false, true, false);
        let (dry_fast, dry_extra) = run_speed(25.0, false, true, true);
        assert!(dry_fast < dry_base && dry_extra > 0, "dry_base={dry_base}, dry_fast={dry_fast}, dry_extra={dry_extra}");
    }
}
