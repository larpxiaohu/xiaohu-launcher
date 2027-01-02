//! The fog, the smoke and the light in the air rest in the frames between the console's (`XIAOHU_NATIVE_PC_FOG_REST=1`; off until it is measured and looked at).
//!
//! With ray tracing the console shows 30 frames a second and marches through its fog as often. Here a frame between two of those takes the fog of the last one,
//! carried over to where everything is now (`render/fog_rest.rs`); so it also rests while the view turns. Under 40 frames a second, for two seconds
//! behind a cut or a load, in cutscenes and without ray tracing (the console shows 60 then) the title makes it in every frame.
//!
//! **Nor where it would trail** ([`super::fog_trails`]): while a lamp near by comes, goes, moves or turns (the player's own headlights, a car that passes, a
//! torch, a shot), and while the view goes on so far in a frame that smoke close by would be somewhere else. Such a frame is the title's own and nothing is put
//! aside in it; the first one behind it is put aside, and the one behind that may rest. Another weather, lightning, another room and a jump of the clock
//! are another light: two seconds in every frame, as behind a cut. The log's line says how many frames each of them took.
//!
//! `XIAOHU_NATIVE_PC_FOG_REST_RAYLESS=1` (a part of its own, off by itself) does the same without ray tracing, where the console makes its fog 60 times a second:
//! for those who play without rays, as nearly everybody with a Radeon does. Each of the two switches is for its own case alone ([`told`]), and a change from
//! rays to none or back counts as a cut. No card has run it so.
//!
//! The way is taken over from another project (`native/NOTICE.md`).
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, PoisonError};

use super::beats::{self, Who};
use super::fog_trails::{self, Trails, WHYS, Why};
use super::gather_rest;
use super::parts::{FOG_DRIVE, FOG_REST, FOG_REST_RAYLESS, Part};
use super::probe_rest::{Beat, CUT, Change, PAUSE_US, RAYS, STEPS, Step, TIME_JUMPS, Title};
use crate::render::fog_rest::{self as passes, Chosen};

/// The title's call of the light caches' update, once a frame before anything of it is recorded, and where it goes.
const CALL: (usize, [u8; 5]) = (0x22_99E6, [0xE8, 0xB5, 0x31, 0, 0]);
const UPDATE: usize = 0x22_CBA0;

/// Why a frame ended in [`Step::Held`]: its own switch was held off (`PC_PARTS` or Photo Mode), only the other ray mode's switch is in place, or a cutscene
/// played.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeldWhy {
    Part,
    OtherMode,
    Cutscene,
}
const HELD_WHYS: usize = HeldWhy::Cutscene as usize + 1;

/// Speed thresholds (m/s) and soft ramp durations (s) for [`FOG_DRIVE`] with ray tracing on (matching `motion_rest`).
const DRIVE_ENGAGE_MPS: f32 = 12.0;
const DRIVE_DISENGAGE_MPS: f32 = 8.0;
const DRIVE_RAMP_IN_S: f32 = 0.50;
const DRIVE_RAMP_OUT_S: f32 = 0.35;
const DRIVE_CRASH_MPS: f32 = 1.5;
const DRIVE_CRASH_OUT_S: f32 = 0.10;

/// Soft speed ramp for [`FOG_DRIVE`] with ray tracing on, independent of rayless `motion_rest`.
struct FogPace {
    last_us: Option<u64>,
    engaged: bool,
    factor: f32,
}

impl FogPace {
    const fn new() -> FogPace {
        FogPace { last_us: None, engaged: false, factor: 0.0 }
    }

    fn reset(&mut self) {
        self.engaged = false;
        self.factor = 0.0;
    }

    fn step(&mut self, now_us: u64, speed_mps: f32, cut: bool, blocked: bool) -> (f32, bool) {
        let prev_us = self.last_us.replace(now_us);
        if blocked || cut || !speed_mps.is_finite() {
            self.reset();
            return (0.0, false);
        }
        let Some(before_us) = prev_us else {
            self.reset();
            return (0.0, false);
        };
        let dt_us = now_us.saturating_sub(before_us);
        if dt_us == 0 || dt_us >= PAUSE_US {
            self.reset();
            return (0.0, false);
        }
        let dt_s = dt_us as f32 * 1e-6;
        let speed = speed_mps.max(0.0);
        if self.engaged {
            if speed <= DRIVE_DISENGAGE_MPS {
                self.engaged = false;
            }
        } else if speed >= DRIVE_ENGAGE_MPS {
            self.engaged = true;
        }
        self.factor = if self.engaged {
            (self.factor + dt_s / DRIVE_RAMP_IN_S).min(1.0)
        } else {
            let out_s = if speed < DRIVE_CRASH_MPS { DRIVE_CRASH_OUT_S } else { DRIVE_RAMP_OUT_S };
            (self.factor - dt_s / out_s).max(0.0)
        };
        (self.factor, self.engaged)
    }
}

/// (Where all go by one period ([`beats`]) the fog is made in the frames in which the light caches rest, beside the gathering; with `beats_even` it takes its
/// own place ([`fog_place`]). By itself its turns lie a period behind the last frame in which it had to be made, so beside the one or the other as it happens.)
static STATE: Mutex<State> = Mutex::new(State { beat: Beat::placed(0, beats::HALF_US), trails: Trails::new(), pace: FogPace::new(), kept: false });
static BASE: AtomicUsize = AtomicUsize::new(0);
/// Frames since the last line, by [`Step`].
static FRAMES: [AtomicU64; STEPS] = [const { AtomicU64::new(0) }; STEPS];
/// Frames since the last line in which the fog was held (`Step::Held`), by [`HeldWhy`].
static HELD: [AtomicU64; HELD_WHYS] = [const { AtomicU64::new(0) }; HELD_WHYS];
/// Frames since the last line in which the fog was made because it would have trailed, by [`Why`]; and those with another light or weather.
static TRAILS: [AtomicU64; WHYS] = [const { AtomicU64::new(0) }; WHYS];
static OTHER_LIGHT: AtomicU64 = AtomicU64::new(0);
/// Of those at rest, the ones without ray tracing.
static RAYLESS: AtomicU64 = AtomicU64::new(0);
/// Telemetry for [`FOG_DRIVE`] since the last line: `[engaged_frames, rested_at_speed, day_skipped, peak_cm_s]`.
static DRIVE_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Whether the frame before had rays: 0 nobody knows, 1 none, 2 some.
static BEFORE: AtomicU8 = AtomicU8::new(0);
/// Output size and upscaler drawn share (`f32::to_bits`) seen on the previous update, so a resize or upscaler change triggers `anew` before `Fog::Marches` rests.
static LAST_SIZE: Mutex<Option<([u32; 2], u32)>> = Mutex::new(None);

/// What the last frame leaves for the next.
struct State {
    beat: Beat,
    trails: Trails,
    pace: FogPace,
    /// The last fog that was made was put aside. (A frame that would have trailed is not, and what was put aside before it is too old then.)
    kept: bool,
}

/// What a frame is told: whether it counts as one behind a cut, and whether the fog may rest in it at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Told {
    anew: bool,
    works: bool,
}

/// `rays`: whether the title traces rays in this frame; none: it is a cut, and nobody asked. `before`: the same of the last frame that was asked. `with`:
/// whether the fog rests with rays just now ([`FOG_REST`]). `without`: whether it does without them ([`FOG_REST_RAYLESS`]); none: that part is not in place,
/// and a frame without rays is what it always was, one behind a cut.
fn told(rays: Option<bool>, before: Option<bool>, with: bool, without: Option<bool>) -> Told {
    // (The fog of a frame with rays is not carried into one without: its programs and its pictures may be others.)
    let changed = rays.is_some() && before.is_some() && rays != before;
    match (rays, without) {
        (None, _) => Told { anew: true, works: with || without == Some(true) },
        (Some(true), _) => Told { anew: changed, works: with },
        (Some(false), None) => Told { anew: true, works: with },
        (Some(false), Some(works)) => Told { anew: changed, works },
    }
}

/// Whether the frame traces rays: `None` behind a cut or clock jump (where nobody asks); otherwise both our renderer ([`crate::render::finds_with_rays`])
/// and the title (`title.says(RAYS)`) must say so. Without rays in our renderer the title still answers yes, so asking the title alone leaves
/// [`FOG_REST_RAYLESS`] held off forever.
fn frame_rays(jumped: bool, finds_with_rays: bool, title_rays: impl FnOnce() -> bool) -> Option<bool> {
    if jumped { None } else { Some(finds_with_rays && title_rays()) }
}

/// Why a frame ended in [`Step::Held`] (`!works`): a cutscene when the mode's switch would otherwise have worked, the mode's switch held off (by `PC_PARTS`
/// or Photo Mode), or only the other ray mode's switch is in place.
fn held_why(rays: Option<bool>, with_in_place: bool, without_in_place: bool, told_works: bool, cutscene: bool) -> HeldWhy {
    if told_works && cutscene {
        return HeldWhy::Cutscene;
    }
    match rays {
        Some(true) if with_in_place => HeldWhy::Part,
        Some(true) => HeldWhy::OtherMode,
        Some(false) if without_in_place => HeldWhy::Part,
        Some(false) => HeldWhy::OtherMode,
        None if with_in_place || without_in_place => HeldWhy::Part,
        None => HeldWhy::OtherMode,
    }
}

/// Where in the common period the fog's turns lie: beside the gathering ([`beats::HALF_US`]) without `beats_even`; with `beats_even`, at `0` when the light
/// caches do not pace (default without rays, 16.7 ms from the gathering and 11.1 ms from both our own light and reflections), or at [`beats::TWO_THIRDS_US`]
/// beside the lightest resting pass (reflections) when the light caches occupy `0`.
fn fog_place(even: bool, caches_pace: bool) -> u64 {
    if !even {
        beats::HALF_US
    } else if caches_pace {
        beats::TWO_THIRDS_US
    } else {
        0
    }
}

/// As [`fog_place`], placing fog on a slower period (`50 ms` at driving speed or standing still): with `beats_even` and `probe_rest` at `2 * period_us / 3`
/// (`33.3 ms`) so caches (`0`), gather (`16.7 ms` under `gather_pace`/`still_rest`) and fog (`33.3 ms`) stay 16.7 ms apart instead of colliding at 8.3 ms.
fn fog_place_in(even: bool, caches_pace: bool, period_us: u64) -> u64 {
    if period_us > super::water_rest::PERIOD_US {
        return if !caches_pace { 0 } else if even { 2 * period_us / 3 } else { period_us / 2 };
    }
    fog_place(even, caches_pace)
}

/// Whether the output size or upscaler drawn share changed since the last frame: a resize changes the fog textures' dimensions, so it counts as a cut
/// (`anew`) before `Fog::Marches` can be skipped.
fn size_changed(last: &mut Option<([u32; 2], u32)>, output: Option<(u32, u32)>, part: f32) -> bool {
    let Some((w, h)) = output.filter(|&(w, h)| w > 0 && h > 0) else { return false };
    let part_bits = if part.is_finite() && part > 0.0 { part.to_bits() } else { 1.0f32.to_bits() };
    let now = ([w, h], part_bits);
    last.replace(now).is_some_and(|before| before != now)
}

unsafe extern "system" fn update() {
    let now_us = beats::now_us();
    let title = Title(BASE.load(Acquire));
    // SAFETY: we stand in for the title's own call, on its thread; questions it asks right behind it itself. (Behind a cut it is asked no more than it was.)
    let jumped = unsafe { title.says(CUT) || title.says(TIME_JUMPS) };
    let rays = frame_rays(jumped, crate::render::finds_with_rays(), || unsafe { title.says(RAYS) });
    let before = match rays {
        Some(rays) => BEFORE.swap(1 + u8::from(rays), Relaxed),
        None => BEFORE.load(Relaxed),
    };
    let (with_in_place, with_works) = (
        FOG_REST.is_in_place() || FOG_DRIVE.is_in_place(),
        (FOG_REST.is_in_place() && FOG_REST.works()) || (FOG_DRIVE.is_in_place() && FOG_DRIVE.works()),
    );
    let (without_in_place, without_works) = (FOG_REST_RAYLESS.is_in_place(), FOG_REST_RAYLESS.works());
    let told = told(rays, (before != 0).then_some(before == 2), with_in_place && with_works, without_in_place.then_some(without_works));
    let cutscene = crate::script_watch::cutscene_plays();
    let works = told.works && !cutscene;
    let resized = size_changed(
        &mut LAST_SIZE.lock().unwrap_or_else(PoisonError::into_inner),
        crate::settings::output(),
        crate::render::upscaler::drawn_part(),
    );
    let drive_in_place = FOG_DRIVE.is_in_place();
    let drive_active = rays == Some(true) && drive_in_place;
    let drive_works = drive_active && FOG_DRIVE.works() && !cutscene;
    let pace_blocked = !FOG_DRIVE.works() || cutscene || super::is_looked_at_closely() || super::is_aiming();
    let (step, chosen, drive_engaged, day_skipped, drive_speed) = {
        let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *state;
        let (drive_t, drive_engaged, drive_speed) = if drive_active {
            let speed = crate::render::samplers::camera_speed_mps();
            let (t, engaged) = state.pace.step(now_us, speed, told.anew || resized, pace_blocked);
            (t, engaged, speed)
        } else {
            state.pace.step(now_us, 0.0, true, true);
            (0.0, false, 0.0)
        };
        let speed_t = if rays == Some(false) {
            super::motion_rest::factor()
        } else if drive_works {
            drive_t
        } else {
            0.0
        };
        let still_us = if rays == Some(true) && super::motion_rest::still_active() { super::motion_rest::FAST_PERIOD_US } else { super::water_rest::PERIOD_US };
        let period_us = super::motion_rest::fog_period_us(speed_t).max(still_us);
        state.beat.set_place(fog_place_in(beats::even(), super::probe_rest::paces(), period_us));
        state.beat.frame(now_us, told.anew || resized);
        // SAFETY: we are on the thread of the update, and all it reads was found in its place (`install`).
        let (change, why, day_skipped) = unsafe { state.trails.look(title, works && state.beat.may_rest(now_us), speed_t) };
        if let Some(why) = why {
            TRAILS[why as usize].fetch_add(1, Relaxed);
        }
        OTHER_LIGHT.fetch_add((change == Change::Whole).into(), Relaxed);
        let _ = beats::earlier_due(beats::Stage::Fog);
        let (step, chosen) = state.chooses_with(now_us, works, change, passes::ready(), beats::common(), period_us);
        (step, chosen, drive_works && drive_engaged, drive_works && day_skipped, drive_speed)
    };
    passes::frame(chosen);
    beats::chose(Who::Fog, step);
    beats::note_due(beats::Stage::Fog, step);
    FRAMES[step as usize].fetch_add(1, Relaxed);
    if step == Step::Held {
        HELD[held_why(rays, with_in_place, without_in_place, told.works, cutscene) as usize].fetch_add(1, Relaxed);
    }
    RAYLESS.fetch_add(u64::from(step == Step::Rests && rays == Some(false)), Relaxed);
    if drive_in_place {
        DRIVE_STATS[0].fetch_add(u64::from(drive_engaged), Relaxed);
        DRIVE_STATS[1].fetch_add(u64::from(drive_engaged && step == Step::Rests), Relaxed);
        DRIVE_STATS[2].fetch_add(u64::from(day_skipped), Relaxed);
        if drive_speed.is_finite() && drive_speed > 0.0 {
            DRIVE_STATS[3].fetch_max((drive_speed.clamp(0.0, 999.9) * 100.0) as u64, Relaxed);
        }
    }
    // SAFETY: the function the title called, which has no arguments.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn()>(title.0 + UPDATE)() };
}

impl State {
    /// What a frame does, behind [`Beat::frame`]. `ready`: what was put aside last is whole and not too old.
    #[cfg(test)]
    fn chooses(&mut self, now_us: u64, works: bool, change: Change, ready: bool, common: bool) -> (Step, Chosen) {
        self.chooses_with(now_us, works, change, ready, common, super::water_rest::PERIOD_US)
    }

    fn chooses_with(&mut self, now_us: u64, works: bool, change: Change, ready: bool, common: bool, period_us: u64) -> (Step, Chosen) {
        let step = self.beat.choose_in_with(now_us, works, change, !(ready && self.kept), common, period_us);
        let chosen = chosen(step, change == Change::Lamp);
        self.kept = chosen != Chosen::Runs;
        match chosen {
            Chosen::Keeps => self.trails.note_made(true),
            Chosen::Runs => self.trails.note_made(false),
            Chosen::Rests => {}
        }
        (step, chosen)
    }
}

/// A frame that runs at its turn, or because nothing was put aside yet, is put aside for the next one. One that would trail is not: as like as not the next
/// one would too, and to put it aside costs something.
fn chosen(step: Step, trails: bool) -> Chosen {
    match step {
        Step::Rests => Chosen::Rests,
        Step::Lamp if trails => Chosen::Runs,
        Step::Due | Step::Lamp => Chosen::Keeps,
        Step::Held | Step::Calm => Chosen::Runs,
    }
}

/// For the log: in how many frames since the last time the fog was made, and why.
pub(crate) fn line() -> Option<String> {
    format_line(
        [0, 1, 2, 3, 4].map(|n: usize| FRAMES[n].swap(0, Relaxed)),
        HELD.each_ref().map(|n| n.swap(0, Relaxed)),
        TRAILS.each_ref().map(|n| n.swap(0, Relaxed)),
        OTHER_LIGHT.swap(0, Relaxed),
        RAYLESS.swap(0, Relaxed),
        FOG_REST_RAYLESS.is_in_place(),
        FOG_DRIVE.is_in_place(),
        DRIVE_STATS.each_ref().map(|n| n.swap(0, Relaxed)),
        passes::stopped(),
    )
}

fn format_line(
    [due, held, calm, lamp, rests]: [u64; STEPS],
    held_by: [u64; HELD_WHYS],
    trailed: [u64; WHYS],
    others: u64,
    rayless: u64,
    rayless_in_place: bool,
    drive_in_place: bool,
    drive_stats: [u64; 4],
    stopped: bool,
) -> Option<String> {
    let ran = due + held + calm + lamp;
    // (The two are counted one after the other, so a line that falls between them may be one apart.)
    let unkept = lamp.saturating_sub(trailed.iter().sum());
    (ran + rests > 0).then(|| {
        let mut line = format!(
            "the fog: made in {ran} of {} frames ({due} at their turn, {calm} without rays, in a slow frame or within two seconds of a load, a cut or another \
             light, {unkept} because none was put aside, {}, {} because it would have trailed), and carried over in {rests}{}",
            ran + rests,
            held_said(held, held_by),
            trailed.iter().sum::<u64>(),
            trails_said(trailed, others)
        );
        // (Only where that part is in place: everybody else's line is what it was.)
        if rayless_in_place {
            line.push_str(&format!(", {rayless} of them without ray tracing (XIAOHU_NATIVE_PC_FOG_REST_RAYLESS)"));
        }
        if drive_in_place {
            let [engaged, rested_fast, day_skipped, peak_cm_s] = drive_stats;
            line.push_str(&format!(
                "; fog_drive: at speed in {engaged} frames ({rested_fast} carried over, {day_skipped} day-skipped, peak {:.1} m/s; XIAOHU_NATIVE_PC_FOG_DRIVE)",
                peak_cm_s as f64 / 100.0
            ));
        }
        if stopped {
            line.push_str("; stopped earlier in this run");
        }
        line
    })
}

/// Breaks down `Step::Held` into switch/turn holds, other-ray-mode holds and cutscenes whenever any frame was held.
fn held_said(held: u64, [by_part, other_mode, cutscene]: [u64; HELD_WHYS]) -> String {
    if held == 0 {
        return "0 held off or in a cutscene".to_owned();
    }
    let mut parts = Vec::new();
    if by_part > 0 {
        parts.push(format!("{by_part} by switch/turn"));
    }
    if other_mode > 0 {
        parts.push(format!("{other_mode} for the other ray mode"));
    }
    if cutscene > 0 {
        parts.push(format!("{cutscene} in a cutscene"));
    }
    if parts.is_empty() {
        format!("{held} held off or in a cutscene")
    } else {
        format!("{held} held ({})", parts.join(", "))
    }
}

/// What the line says of the frames in which it would have trailed, and of another light. Nothing, where there was neither.
fn trails_said(trailed: [u64; WHYS], others: u64) -> String {
    let of = |why: Why| trailed[why as usize];
    let mut said = String::new();
    if trailed.iter().any(|n| *n > 0) {
        let (comes, moves, view) = (of(Why::Comes), of(Why::Moves), of(Why::View));
        said = format!("; it would have trailed in {comes} for a lamp that came or went near by or a step towards a door, in {moves} for one that moved or turned, in {view} because the view went on");
    }
    if others > 0 {
        said.push_str(&format!("; another light or weather in {others}"));
    }
    said
}

/// # Safety
/// See [`super::install`]; behind [`super::probe_rest`]'s, which looks at the call as it is.
pub(super) unsafe fn install(base: usize) {
    // (Each is asked once, and only what is wanted is spoken of: with neither nothing is looked at or changed.)
    let wanted: Vec<&Part> = [&FOG_REST, &FOG_REST_RAYLESS, &FOG_DRIVE]
        .into_iter()
        .filter(|part| (!std::ptr::eq(*part, &FOG_DRIVE) || crate::render::light::wanted()) && part.wanted())
        .collect();
    if wanted.is_empty() {
        return;
    }
    let is_not = |why: &str| wanted.iter().for_each(|part| part.is_not(why));
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if let Some((rva, _)) = gather_rest::shared_code().into_iter().find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
        return is_not(&format!("+{rva:#x} is not the code expected"));
    }
    // SAFETY: by contract.
    if let Err(why) = unsafe { fog_trails::is_there(base) } {
        return is_not(&format!("where it would trail cannot be told: {why}"));
    }
    BASE.store(base, Release);
    // SAFETY: by contract; a direct call, compared, of a function without arguments.
    match unsafe { xiaohu_native_loader::call_site(base + CALL.0, &CALL.1, update as *const () as usize) } {
        Ok(()) => {
            passes::asks();
            for part in &wanted {
                if std::ptr::eq(*part, &FOG_REST) {
                    part.is_there("the fog is made 30 times a second with ray tracing, and carried over in the frames between");
                } else if std::ptr::eq(*part, &FOG_DRIVE) {
                    part.is_there("with ray tracing the fog rests at 30 Hz and stretches to 20 Hz above 12 m/s with daytime headlight and doorway-slide tolerance");
                } else {
                    part.is_there("without ray tracing too the fog is made 30 times a second, and carried over in the frames between; the log's line \"the fog:\" says in how many");
                }
            }
        }
        Err(e) => is_not(&format!("+{:#x}: {e}", CALL.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_is_the_one_of_the_update() {
        let to = i32::from_le_bytes(CALL.1[1..].try_into().unwrap());
        assert_eq!((CALL.0 + 5).wrapping_add_signed(to as isize), UPDATE);
    }

    #[test]
    fn each_switch_is_for_its_own_case_alone() {
        let (rays, none) = (Some(true), Some(false));
        // Without the part for frames without rays everything is what it was: such a frame is one behind a cut, whatever the other part does.
        for with in [false, true] {
            assert_eq!(told(none, none, with, None), Told { anew: true, works: with });
            assert_eq!(told(rays, rays, with, None), Told { anew: false, works: with });
            assert_eq!(told(None, rays, with, None), Told { anew: true, works: with });
        }
        // With it a frame without rays may rest, and one with rays goes by the other switch alone.
        assert_eq!(told(none, none, false, Some(true)), Told { anew: false, works: true });
        assert_eq!(told(rays, rays, false, Some(true)), Told { anew: false, works: false });
        assert_eq!(told(rays, rays, true, Some(true)), Told { anew: false, works: true });
        // Held off in its turn, the title makes the fog in every frame, and no cut is made up.
        assert_eq!(told(none, none, true, Some(false)), Told { anew: false, works: false });
        // A change from rays to none or back is a cut, in both directions; the first frame of a run is none, and a cut stays one.
        assert!(told(none, rays, true, Some(true)).anew && told(rays, none, true, Some(true)).anew && told(rays, none, true, None).anew);
        assert!(!told(none, None, true, Some(true)).anew && !told(rays, None, true, Some(true)).anew);
        assert!(told(None, none, false, Some(true)).anew && told(None, None, false, Some(true)).works);
    }

    #[test]
    fn without_rays_the_fog_rests_in_the_frames_between_as_with_them() {
        // Sixty frames a second without rays: with the part about half of them rest once the two seconds behind the start are over, without it none.
        let rested = |without: Option<bool>| {
            let (mut beat, mut last, mut rested) = (Beat::new(0), Chosen::Runs, 0);
            for n in 1..600u64 {
                let (now, told) = (n * 16_667, told(Some(false), (n > 1).then_some(false), false, without));
                beat.frame(now, told.anew);
                let next = chosen(beat.choose(now, told.works, Change::Nothing, last == Chosen::Runs), false);
                assert!(next != Chosen::Rests || last != Chosen::Runs, "{n}");
                rested += u32::from(next == Chosen::Rests);
                last = next;
            }
            rested
        };
        assert!((225..245).contains(&rested(Some(true))), "{}", rested(Some(true)));
        assert_eq!((rested(None), rested(Some(false))), (0, 0));
    }

    /// Frames of 60 a second behind a calm start, each with what `change` says of it: what each of them does.
    fn played(frames: u64, change: impl Fn(u64) -> Change) -> Vec<Chosen> {
        let mut state = State { beat: Beat::new(0), trails: Trails::new(), pace: FogPace::new(), kept: false };
        (1..=150 + frames)
            .map(|n| {
                let now = n * 16_667;
                state.beat.frame(now, false);
                state.chooses(now, true, n.checked_sub(151).map_or(Change::Nothing, &change), true, false).1
            })
            .skip(150)
            .collect()
    }

    #[test]
    fn while_it_would_trail_every_frame_is_the_titles_and_none_is_put_aside() {
        // A car passes for 20 frames.
        let all = played(60, |n| if (10..30).contains(&n) { Change::Lamp } else { Change::Nothing });
        assert!(all[..10].contains(&Chosen::Rests));
        assert!(all[10..30].iter().all(|chosen| *chosen == Chosen::Runs), "{all:?}");
        // The first behind it is put aside though what was put aside before the car is still there, and only then one rests.
        assert_eq!(all[30], Chosen::Keeps, "{all:?}");
        let rests = all[30..].iter().position(|chosen| *chosen == Chosen::Rests).unwrap();
        assert!((1..4).contains(&rests), "{all:?}");
        assert!(all[30..].iter().filter(|chosen| **chosen == Chosen::Rests).count() >= 12);
    }

    #[test]
    fn nothing_rests_on_a_fog_older_than_the_last_one_that_was_made() {
        // A lamp that comes and goes in every third frame.
        let all = played(300, |n| if n % 3 == 0 { Change::Lamp } else { Change::Nothing });
        assert!(all.windows(2).all(|two| two[1] != Chosen::Rests || two[0] != Chosen::Runs), "{all:?}");
    }

    #[test]
    fn another_weather_is_followed_by_two_seconds_in_every_frame() {
        let all = played(200, |n| if n == 20 { Change::Whole } else { Change::Nothing });
        assert!(all[20..138].iter().all(|chosen| *chosen == Chosen::Runs) && all[145..].contains(&Chosen::Rests), "{all:?}");
    }

    #[test]
    fn the_line_says_why_it_would_have_trailed_only_where_it_would() {
        assert_eq!(trails_said([0; WHYS], 0), "");
        assert_eq!(trails_said([0; WHYS], 2), "; another light or weather in 2");
        let said = trails_said([1, 2, 3], 0);
        assert!(said.contains("in 1 for a lamp that came or went") && said.contains("in 2 for one that moved") && said.contains("in 3 because the view"), "{said}");
    }

    #[test]
    fn a_frame_is_put_aside_before_the_first_that_rests() {
        let mut beat = Beat::new(0);
        let mut last = Chosen::Runs;
        let mut rested = 0;
        for n in 1..600u64 {
            let now = n * 16_667;
            beat.frame(now, false);
            let ready = last != Chosen::Runs;
            let next = chosen(beat.choose(now, true, Change::Nothing, !ready), false);
            assert!(next != Chosen::Rests || last != Chosen::Runs, "{n}");
            rested += u32::from(next == Chosen::Rests);
            last = next;
        }
        assert!((225..245).contains(&rested), "{rested}");
    }

    #[test]
    fn rayless_rests_even_when_the_title_still_reports_rays_on() {
        // Without ray tracing in our renderer the title's own `RAYS` query still returns true; `frame_rays` must yield `Some(false)` anyway.
        assert_eq!(frame_rays(false, false, || true), Some(false));
        assert_eq!(frame_rays(false, true, || true), Some(true));
        assert_eq!(frame_rays(false, true, || false), Some(false));
        assert_eq!(frame_rays(true, true, || unreachable!("not asked on a cut")), None);
        assert_eq!(frame_rays(true, false, || unreachable!("not asked on a cut")), None);

        // Whole run at 75 fps without rays (title still says rays=true), only `FOG_REST_RAYLESS` installed.
        let mut state = State { beat: Beat::placed(0, beats::HALF_US), trails: Trails::new(), pace: FogPace::new(), kept: false };
        let (mut before, mut rested, mut held) = (None, 0u64, 0u64);
        for n in 1..=600u64 {
            let now = n * 13_333;
            let rays = frame_rays(false, false, || true);
            let t = told(rays, before, false, Some(true));
            before = rays;
            state.beat.frame(now, t.anew);
            let (step, _) = state.chooses(now, t.works, Change::Nothing, true, false);
            rested += u64::from(step == Step::Rests);
            held += u64::from(step == Step::Held);
        }
        assert!((240..=290).contains(&rested) && held == 0, "whole run: rested={rested}, held={held}");

        // `PC_PARTS` turns of 60 frames without rays (title still says rays=true): ON turns rest, OFF turns record `HeldWhy::Part` (never `OtherMode`).
        let mut state = State { beat: Beat::placed(0, beats::HALF_US), trails: Trails::new(), pace: FogPace::new(), kept: false };
        let (mut before, mut on_rested, mut off_part, mut other_mode) = (None, 0u64, 0u64, 0u64);
        for n in 1..=720u64 {
            let now = n * 13_333;
            let turn_on = (n / 60) % 2 == 0;
            let rays = frame_rays(false, false, || true);
            let t = told(rays, before, false, Some(turn_on));
            before = rays;
            state.beat.frame(now, t.anew);
            let (step, _) = state.chooses(now, t.works, Change::Nothing, true, false);
            if n > 180 {
                if turn_on {
                    on_rested += u64::from(step == Step::Rests);
                }
                if step == Step::Held {
                    match held_why(rays, false, true, t.works, false) {
                        HeldWhy::Part => off_part += 1,
                        HeldWhy::OtherMode => other_mode += 1,
                        HeldWhy::Cutscene => {}
                    }
                }
            }
        }
        assert!(on_rested >= 110 && off_part >= 200 && other_mode == 0, "turns: on_rested={on_rested}, off_part={off_part}, other_mode={other_mode}");

        // With only `FOG_REST` installed in a rayless run (title still says rays=true), nothing rests.
        let mut state = State { beat: Beat::placed(0, beats::HALF_US), trails: Trails::new(), pace: FogPace::new(), kept: false };
        let (mut before, mut rested) = (None, 0u64);
        for n in 1..=600u64 {
            let now = n * 13_333;
            let rays = frame_rays(false, false, || true);
            let t = told(rays, before, true, None);
            before = rays;
            state.beat.frame(now, t.anew);
            let (step, _) = state.chooses(now, t.works, Change::Nothing, true, false);
            rested += u64::from(step == Step::Rests);
        }
        assert_eq!(rested, 0, "FOG_REST alone must not rest without rays");
    }

    #[test]
    fn the_line_explains_what_held_frames_and_if_resting_stopped() {
        assert_eq!(held_why(Some(false), false, true, false, false), HeldWhy::Part);
        assert_eq!(held_why(Some(true), false, true, false, false), HeldWhy::OtherMode);
        assert_eq!(held_why(Some(false), false, true, true, true), HeldWhy::Cutscene);
        assert_eq!(format_line([0; STEPS], [0; HELD_WHYS], [0; WHYS], 0, 0, true, false, [0; 4], false), None);
        let clean = format_line([120, 0, 0, 0, 180], [0; HELD_WHYS], [0; WHYS], 0, 180, true, false, [0; 4], false).unwrap();
        assert!(clean.contains("0 held off or in a cutscene") && clean.contains("carried over in 180, 180 of them without ray tracing"), "{clean}");
        let held = format_line([60, 140, 0, 2, 98], [100, 30, 10], [0; WHYS], 0, 98, true, false, [0; 4], true).unwrap();
        assert!(
            held.contains("140 held (100 by switch/turn, 30 for the other ray mode, 10 in a cutscene)")
                && held.contains("carried over in 98")
                && held.ends_with("; stopped earlier in this run"),
            "{held}"
        );
    }

    #[test]
    fn under_beats_even_the_fog_stays_apart_from_other_heavy_passes() {
        use super::super::water_rest::{PERIOD_US, Turn};
        assert_eq!(fog_place(false, false), beats::HALF_US);
        assert_eq!(fog_place(false, true), beats::HALF_US);
        assert_eq!(fog_place(true, false), 0);
        assert_eq!(fog_place(true, true), beats::TWO_THIRDS_US);

        for frame_us in [16_600u64, 13_333, 11_111, 8_333] {
            let frames = 23_000_000 / frame_us;
            // Rayless default (`probe_rest` off): fog at `0`, gather at `HALF_US`, estimate at `THIRD_US`.
            let (mut fog, mut gather, mut est) = (Beat::placed(0, fog_place(true, false)), Beat::new(beats::HALF_US), Turn { due_us: 0 });
            let (mut fog_runs, mut with_gather, mut with_est) = (0u64, 0u64, 0u64);
            for n in 1..frames {
                let now = n * frame_us;
                fog.frame(now, false);
                gather.frame(now, false);
                let f = fog.choose_in(now, true, Change::Nothing, false, true) == Step::Due;
                let g = gather.choose_in(now, true, Change::Nothing, false, true) == Step::Due;
                let e = est.runs(false, now);
                if e && est.due_us % PERIOD_US != beats::THIRD_US {
                    est.due_us = beats::next_place(now, beats::THIRD_US);
                }
                if now > 3_000_000 && f {
                    fog_runs += 1;
                    with_gather += u64::from(g);
                    with_est += u64::from(e);
                }
            }
            assert!((590..=610).contains(&fog_runs), "{frame_us}: fog_runs={fog_runs}");
            assert_eq!(with_gather, 0, "{frame_us}: fog collided with gather {with_gather}/{fog_runs}");
            if frame_us <= 11_111 {
                assert_eq!(with_est, 0, "{frame_us}: fog collided with estimate {with_est}/{fog_runs}");
            }

            // With `probe_rest` on: fog at `TWO_THIRDS_US`, caches at `0`, estimate at `THIRD_US`.
            let (mut fog, mut caches, mut est) = (Beat::placed(0, fog_place(true, true)), Beat::new(0), Turn { due_us: 0 });
            let (mut fog_runs, mut with_caches, mut with_est, mut three_way) = (0u64, 0u64, 0u64, 0u64);
            for n in 1..frames {
                let now = n * frame_us;
                fog.frame(now, false);
                caches.frame(now, false);
                let f = fog.choose_in(now, true, Change::Nothing, false, true) == Step::Due;
                let c = caches.choose_in(now, true, Change::Nothing, false, true) == Step::Due;
                let e = est.runs(false, now);
                if e && est.due_us % PERIOD_US != beats::THIRD_US {
                    est.due_us = beats::next_place(now, beats::THIRD_US);
                }
                if now > 3_000_000 && f {
                    fog_runs += 1;
                    with_caches += u64::from(c);
                    with_est += u64::from(e);
                    three_way += u64::from(c && e);
                }
            }
            assert!((590..=610).contains(&fog_runs), "{frame_us}: fog_runs={fog_runs}");
            assert_eq!(three_way, 0, "{frame_us}: 3-way collision {three_way}/{fog_runs}");
            if frame_us <= 11_111 {
                assert_eq!((with_caches, with_est), (0, 0), "{frame_us}: fog collided ({with_caches}, {with_est})/{fog_runs}");
            } else if frame_us == 13_333 {
                // Six 30 Hz runs across five 13.33 ms frames must share at least once per 2 periods (50% pigeonhole floor), never 3-way.
                assert!(with_caches + with_est <= fog_runs / 2 + 5, "75 fps: ({with_caches}, {with_est})/{fog_runs}");
            }
        }
    }

    #[test]
    fn size_or_upscaler_scale_change_triggers_anew() {
        let mut last = None;
        assert!(!size_changed(&mut last, None, 0.58));
        assert!(!size_changed(&mut last, Some((2560, 1440)), 0.58), "first seen size is not a resize");
        assert!(!size_changed(&mut last, Some((2560, 1440)), 0.58));
        assert!(size_changed(&mut last, Some((2560, 1440)), 0.50), "upscaler preset change");
        assert!(!size_changed(&mut last, Some((2560, 1440)), 0.50));
        assert!(size_changed(&mut last, Some((1920, 1080)), 0.50), "output resize");
    }

    #[test]
    fn fog_drive_pace_hysteresis_ramps_and_resets() {
        let mut pace = FogPace::new();
        let mut now = 1_000_000u64;
        let frame_us = 13_699u64; // ~73 fps

        // Standing and slow cruise stay at 0.0.
        for speed in [0.0, 5.0, 11.5] {
            for _ in 0..30 {
                let (t, engaged) = pace.step(now, speed, false, false);
                assert!(!engaged && t == 0.0);
                now += frame_us;
            }
        }
        // Accelerate to 25 m/s: engages and ramps smoothly 0 -> 1 over ~0.5 s.
        for _ in 0..50 {
            pace.step(now, 25.0, false, false);
            now += frame_us;
        }
        let (t, engaged) = pace.step(now, 25.0, false, false);
        assert!(engaged && (t - 1.0).abs() < 1e-5);
        now += frame_us;

        // Deadband (9.0 m/s) stays engaged at 1.0.
        for _ in 0..30 {
            let (t, engaged) = pace.step(now, 9.0, false, false);
            assert!(engaged && (t - 1.0).abs() < 1e-5);
            now += frame_us;
        }
        // Slow below 8 m/s: disengages immediately and ramps smoothly to 0.0.
        let (t1, eng1) = pace.step(now, 6.0, false, false);
        assert!(!eng1 && t1 < 1.0 && t1 > 0.8);
        now += frame_us;
        for _ in 0..40 {
            pace.step(now, 6.0, false, false);
            now += frame_us;
        }
        assert_eq!(pace.step(now, 6.0, false, false), (0.0, false));
        now += frame_us;

        // Crash stop (< 1.5 m/s) ramps out within 0.1 s (~8 frames at 73 fps).
        for _ in 0..50 {
            pace.step(now, 25.0, false, false);
            now += frame_us;
        }
        for _ in 0..9 {
            pace.step(now, 0.0, false, false);
            now += frame_us;
        }
        assert_eq!(pace.step(now, 0.0, false, false), (0.0, false));
        now += frame_us;

        // Cut, block (Photo Mode / cutscene / aiming), pause, and NaN reset immediately.
        for (speed, cut, blocked, pause) in [(25.0, true, false, 0u64), (25.0, false, true, 0), (25.0, false, false, PAUSE_US), (f32::NAN, false, false, 0)] {
            for _ in 0..50 {
                pace.step(now, 25.0, false, false);
                now += frame_us;
            }
            now += pause;
            assert_eq!(pace.step(now, speed, cut, blocked), (0.0, false));
            now += frame_us;
        }
    }

    #[test]
    fn fog_drive_rests_at_20hz_with_rays_on_at_speed_and_honors_turns() {
        let frame_us = 13_699u64; // ~73 fps
        // Driving at 25 m/s with rays ON: 20 Hz (`50 ms` period) rests ~70 % of frames after the 2 s calm window.
        let run_at = |speed_t: f32| {
            let mut state = State { beat: Beat::placed(0, beats::HALF_US), trails: Trails::new(), pace: FogPace::new(), kept: false };
            let period_us = super::super::motion_rest::fog_period_us(speed_t);
            let (mut before, mut rested, mut runs) = (None, 0u64, 0u64);
            for n in 1..=600u64 {
                let now = n * frame_us;
                let rays = frame_rays(false, true, || true);
                let t = told(rays, before, true, None);
                before = rays;
                state.beat.set_place(fog_place_in(false, true, period_us));
                state.beat.frame(now, t.anew);
                let (step, _) = state.chooses_with(now, t.works, Change::Nothing, true, true, period_us);
                if n > 180 {
                    rested += u64::from(step == Step::Rests);
                    runs += u64::from(step != Step::Rests);
                }
            }
            (rested, runs)
        };
        let (stand_rest, stand_run) = run_at(0.0);
        let (drive_rest, drive_run) = run_at(1.0);
        assert!(stand_rest > 220 && stand_rest < 270, "30 Hz standing: {stand_rest}/{stand_run}");
        assert!(drive_rest > stand_rest + 40 && drive_rest < 330, "20 Hz driving: {drive_rest}/{drive_run}");

        // Live `PC_PARTS` 60-frame turns with `FOG_DRIVE` alone (`FOG_REST` off): ON turns rest and OFF turns record `HeldWhy::Part` with no calm reset.
        let mut state = State { beat: Beat::placed(0, beats::HALF_US), trails: Trails::new(), pace: FogPace::new(), kept: false };
        let (mut before, mut on_rested, mut off_part, mut other_mode) = (None, 0u64, 0u64, 0u64);
        let period_us = super::super::motion_rest::fog_period_us(1.0);
        for n in 1..=720u64 {
            let now = n * frame_us;
            let turn_on = (n / 60) % 2 == 0;
            let rays = frame_rays(false, true, || true);
            let t = told(rays, before, turn_on, None);
            before = rays;
            state.beat.set_place(fog_place_in(false, true, period_us));
            state.beat.frame(now, t.anew);
            let (step, _) = state.chooses_with(now, t.works, Change::Nothing, true, true, period_us);
            if n > 180 {
                if turn_on {
                    on_rested += u64::from(step == Step::Rests);
                }
                if step == Step::Held {
                    match held_why(rays, true, false, t.works, false) {
                        HeldWhy::Part => off_part += 1,
                        HeldWhy::OtherMode => other_mode += 1,
                        HeldWhy::Cutscene => {}
                    }
                }
            }
        }
        assert!(on_rested >= 160 && off_part >= 200 && other_mode == 0, "turns: on_rested={on_rested}, off_part={off_part}, other_mode={other_mode}");
    }

    #[test]
    fn fog_drive_line_reports_at_speed_telemetry_only_when_in_place() {
        let without = format_line([90, 0, 0, 0, 210], [0; HELD_WHYS], [0; WHYS], 0, 0, false, false, [200, 150, 180, 2530], false).unwrap();
        assert!(!without.contains("fog_drive:"), "{without}");
        let with = format_line([90, 0, 0, 0, 210], [0; HELD_WHYS], [0; WHYS], 0, 0, false, true, [200, 150, 180, 2530], false).unwrap();
        assert!(
            with.contains("fog_drive: at speed in 200 frames (150 carried over, 180 day-skipped, peak 25.3 m/s; XIAOHU_NATIVE_PC_FOG_DRIVE)"),
            "{with}"
        );
    }
}