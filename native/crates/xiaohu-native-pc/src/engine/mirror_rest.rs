//! The rays of the reflections on solid things rest in the frames between the console's (`XIAOHU_NATIVE_PC_MIRROR_REST=1`; off until it is measured and
//! looked at).
//!
//! In a frame that rests, only one corner of the picture is put on the list of what mirrors, so everything the title does with that list (rays, their
//! sorting, what they hit, the smoothing) has next to nothing to do; and in the place of the mixing with the frames before, a program of ours shows what the last
//! frame mirrored, where it is now (`render/mirror_rest.rs`). Water and glass have lists of their own and are left alone.
//!
//! When nothing rests is what [`super::gather_rest`] says, for the same reasons: a view that turns, cuts, cutscenes, slow frames, Ray Reconstruction; it
//! keeps the strict turn rule ([`super::gather_rest::STRICT`]) and does not take `XIAOHU_NATIVE_PC_REST_DRIVE`. At a walk (`XIAOHU_NATIVE_PC_REST_WALK=1`, off by
//! itself, and seen) it takes that part's rule for reflections ([`super::gather_rest::walk`]).
//! The title's count of these frames is kept in the same way.
//!
//! **Without ray tracing** (`XIAOHU_NATIVE_PC_MIRROR_REST_RAYLESS=1` beside the switch above, the part `mirror_rest_rayless`; off by itself, a trial): the
//! title runs these passes there as well, for what the screen shows, and they rest by the same rules.
//!
//! The places in the engine and the way are taken over from another project (`native/NOTICE.md`).
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};

use xiaohu_native_game::hooks::Function;

use super::beats::{self, Three};
use super::gather_rest::{self, Rule, STRICT, State};
use super::motion_rest::FAST_PERIOD_US;
use super::parts::{MIRROR_DRY_AT_SPEED, MIRROR_REST, MIRROR_REST_RAYLESS, MIRROR_TURN, MIRROR_WIDE, REFLECT_SKY, SKY_LIGHT, SKY_WITH_REST};
use super::probe_rest::{PAUSE_US, STEPS, Step, Title, leads};
use super::water_rest::PERIOD_US;
use crate::render::mirror_rest as passes;

/// `mirrors()`: what a frame's reflections go by (push rsi; push rbx; sub rsp, 28h), called once a frame right behind the gathering's.
const MIRRORS: Function = Function { rva: 0x22_AEE0, entry: &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28], rip_relative: &[] };
/// The frames before are not to be used; and how far they are trusted (1: wholly).
const REFUSED: usize = 0x6B4_E038;
const TRUSTED: usize = 0x876_E200;
/// The count, 6 bits of it or 16; the function adds one. And how far off a frame at rest is.
const COUNT: usize = 0x876_E1A0;
const APART: u32 = 32;

/// mov r8d, 0FFFFh; mov edx, 3Fh.
const CODE: (usize, &[u8]) = (0x22_AF8A, &[0x41, 0xB8, 0xFF, 0xFF, 0, 0, 0xBA, 0x3F, 0, 0, 0]);
const NAMED_AT: [(usize, usize, usize); 5] =
    [(MIRRORS.rva, 0x22_99F1, 0), (REFUSED, 0x22_AF04, 1), (COUNT, 0x22_AF86, 0), (COUNT, 0x22_AFAC, 0), (TRUSTED, 0x22_B007, 0)];

/// Reflections keep the strict turn rule (see [`gather_rest::STRICT`]), but for the walk's where that part works.
const RULE: Rule = STRICT;
/// With [`MIRROR_TURN`] (`XIAOHU_NATIVE_PC_MIRROR_TURN=1`, rays ON alone):
/// * Standing and walking (`speed < 6 m/s`): keeps `near = 5 m` so close walls, windows and parked cars never smear, caps cumulative border
///   disocclusion across rested frames at `1.0 %` (~17 px at 1704w, ~25.6 px at native 2560w — strictly inside the 32 px 5-ring fill of
///   `71883e40620a567a.rested.compute.hlsl`), catches sudden flicks via `uneven = 0.005`, and settles in 4 frames instead of 16.
const TURN_BASE: Rule = Rule { unseen: 0.008, settles: 4, uneven: 0.005, together: 0.010, near: 5.0 };
/// * Driving (`speed >= 6 m/s`): matches `gather_drive`'s `15 m` near plane so chase-cam kerb/bumper parallax does not lock out resting
///   (`MIRROR_DRIVE_RAYS`'s `12 m` + `0.8 %` rested 0/300 in 15 of 26 city driving windows), caps cumulative border disocclusion at `1.4 %`
///   (~23.9 px at 1704w, ~26.9 px at 1920w — leaving an 8+ px margin inside the 32 px 5-ring fill), and settles in 3 frames behind sharp turns.
const TURN_DRIVE_RAYS: Rule = Rule { unseen: 0.014, settles: 3, uneven: f32::INFINITY, together: 0.014, near: 15.0 };
/// Drawn pixels reached by the 6-ring wave32 rested shader (`71883e40620a567a.rested.wide.compute.hlsl`: 64 px, one to spare).
const WIDE_FILLS: f32 = 63.0;
/// With [`MIRROR_WIDE`] (`XIAOHU_NATIVE_PC_MIRROR_WIDE=1`, rays ON alone, 64 px 6-ring fill):
/// * Standing and walking (`speed < 6 m/s`): keeps `near = 5 m` and flick guard (`uneven = 0.006`), caps cumulative border strip at `1.4 %`
///   (`~35.8 px` at native 2560w — well inside the 64 px 6-ring fill).
const WIDE_BASE: Rule = Rule { unseen: 0.012, settles: 4, uneven: 0.006, together: 0.014, near: 5.0 };
/// * Driving (`speed >= 6 m/s`): `near = 15 m` and `1.9 %` cumulative border strip (`~48.6 px` at native 2560w — 15+ px margin inside 64 px),
///   unlocking 45 fps city driving windows that 32 px (`1.21 %` at 2560w) locked out while sharp turns still trace every frame.
const WIDE_DRIVE_RAYS: Rule = Rule { unseen: 0.019, settles: 3, uneven: f32::INFINITY, together: 0.019, near: 15.0 };

/// Frames since the last line that rested by the walk's rule alone.
static WIDER: AtomicU64 = AtomicU64::new(0);
/// (Opposite the gathering's turns, at the light caches' place `0`, so that not all of it falls into the same frames as the gathering's.)
static STATE: Mutex<State> = Mutex::new(State::new(0));
static BODY: AtomicUsize = AtomicUsize::new(0);
static PLACED: OnceLock<Title> = OnceLock::new();
/// Frames since the last line, by [`Step`].
static FRAMES: [AtomicU64; STEPS] = [const { AtomicU64::new(0) }; STEPS];
/// And those in which the title does not trust the frame before, and those in which nothing of ours could show it again ([`passes::ready`]).
static WHY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Set by [`super::probe_rest`] when the camera crosses an indoor/outdoor threshold (`Moved::Crossed`) or changes building/room (`Moved::Elsewhere`).
static ROOM_CROSSED: AtomicBool = AtomicBool::new(false);
/// Driving-rule telemetry since the last log line: `[frames_on, frames_driving, rested_driving, room_wakes, speed_sum_cmps, speed_max_cmps]`.
static DRIVE_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Ray-traced turn-rule telemetry since the last log line: `[frames_asked, frames_on, rested_on, driving_on, rested_driving, room_wakes]`.
static TURN_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Wide 6-ring wave32 telemetry since the last log line: `[frames_asked, frames_ready, frames_on, rested_on, driving_on, rested_driving, room_wakes]`.
static WIDE_COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// Speed thresholds (m/s) and soft ramp times (s) for [`MIRROR_DRY_AT_SPEED`].
const DRY_ENGAGE_MPS: f32 = 12.0;
const DRY_DISENGAGE_MPS: f32 = 8.0;
const DRY_RAMP_IN_S: f32 = 0.50;
const DRY_RAMP_OUT_S: f32 = 0.35;
const DRY_CRASH_MPS: f32 = 1.5;
const DRY_CRASH_OUT_S: f32 = 0.10;

/// Soft speed ramp for stretching dry-road opaque reflections from 30 Hz (`PERIOD_US`) to 20 Hz (`FAST_PERIOD_US`) above 12 m/s.
struct DryPace {
    last_us: Option<u64>,
    engaged: bool,
    factor: f32,
}

impl DryPace {
    const fn new() -> DryPace {
        DryPace { last_us: None, engaged: false, factor: 0.0 }
    }

    fn reset(&mut self) {
        self.engaged = false;
        self.factor = 0.0;
    }

    fn step(&mut self, now_us: u64, speed_mps: f32, blocked: bool) -> (f32, bool) {
        let prev_us = self.last_us.replace(now_us);
        if blocked || !speed_mps.is_finite() {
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
            if speed <= DRY_DISENGAGE_MPS {
                self.engaged = false;
            }
        } else if speed >= DRY_ENGAGE_MPS {
            self.engaged = true;
        }
        self.factor = if self.engaged {
            (self.factor + dt_s / DRY_RAMP_IN_S).min(1.0)
        } else {
            let out_s = if speed < DRY_CRASH_MPS { DRY_CRASH_OUT_S } else { DRY_RAMP_OUT_S };
            (self.factor - dt_s / out_s).max(0.0)
        };
        (self.factor, self.engaged)
    }

    fn period_us(factor: f32) -> u64 {
        let t = factor.clamp(0.0, 1.0);
        PERIOD_US + (((FAST_PERIOD_US - PERIOD_US) as f32) * t).round() as u64
    }
}

static DRY_PACE: Mutex<DryPace> = Mutex::new(DryPace::new());
/// Dry-road speed reflection telemetry since the last log line: `[frames_on, frames_active, rested_active, wet_held, room_wakes, peak_cm_s]`.
static DRY_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Notes a genuine room or indoor/outdoor crossing so [`super::parts::MIRROR_DRIVE`] wakes for one traced frame.
pub(super) fn crossed_room() {
    ROOM_CROSSED.store(true, Relaxed);
}

/// Selects the base (standing/walking) and driving rules when [`MIRROR_TURN`] is active with ray tracing on.
fn turn_rules(rays: bool, mirror_turn: bool, walk: Option<Rule>, drive: Option<Rule>) -> (Rule, Option<Rule>) {
    if rays && mirror_turn {
        (walk.unwrap_or(TURN_BASE), Some(TURN_DRIVE_RAYS))
    } else {
        (walk.unwrap_or(RULE), drive)
    }
}

/// Selects base and driving rules when [`MIRROR_WIDE`] is active with rays and its 6-ring shader is compiled; otherwise falls back to [`turn_rules`].
fn wide_rules(rays: bool, mirror_wide: bool, mirror_turn: bool, walk: Option<Rule>, drive: Option<Rule>) -> (Rule, Option<Rule>) {
    if rays && mirror_wide {
        (walk.unwrap_or(WIDE_BASE), Some(WIDE_DRIVE_RAYS))
    } else {
        turn_rules(rays, mirror_turn, walk, drive)
    }
}

unsafe extern "system" fn mirrors() {
    if let Some(&title) = PLACED.get() {
        // SAFETY: we stand in for a function of the update's, on its thread; its own data.
        let (step, even, keep, use_wide) = unsafe {
            let (refused, ready) = (title.read::<u8>(REFUSED) != 0 || title.read::<f32>(TRUSTED) < 1.0, passes::ready());
            WHY[0].fetch_add(refused.into(), Relaxed);
            WHY[1].fetch_add((!ready).into(), Relaxed);
            let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
            // (Held off in its turn: see the same of the light around.)
            let sky = REFLECT_SKY.is_in_place() || SKY_LIGHT.is_in_place();
            let sky_rest_asked = sky && SKY_WITH_REST.is_asked_for();
            let works = MIRROR_REST.works() && MIRROR_REST_RAYLESS.works() && (!sky_rest_asked || SKY_WITH_REST.works());
            // (With `SKY_WITH_REST`, `sky_meter` keeps the last traced frame's reading instead of sampling the one-corner rested picture, and `SKY_LIGHT` alone never runs `sky_meter`.)
            let rayless = gather_rest::may_rest_without_rays_with(MIRROR_REST_RAYLESS.is_asked_for(), sky, sky_rest_asked);
            let rays = crate::render::finds_with_rays();
            let mirror_turn = rays && MIRROR_TURN.on();
            let turn_asked = rays && MIRROR_TURN.is_in_place();
            let wide_ready = passes::wide_ready();
            let mirror_wide = rays && MIRROR_WIDE.on() && wide_ready;
            let wide_asked = rays && MIRROR_WIDE.is_in_place();
            let base_drive = gather_rest::mirror_drive_rule(rayless, rays);
            let (rule, drive) = wide_rules(rays, mirror_wide, mirror_turn, gather_rest::walk(true), base_drive);
            let (rule, drive) = if !rays {
                (rule, drive)
            } else if mirror_wide {
                (gather_rest::within_fill_px(rule, WIDE_FILLS), drive.map(|r| gather_rest::within_fill_px(r, WIDE_FILLS)))
            } else {
                (gather_rest::within_fill(rule), drive.map(gather_rest::within_fill))
            };
            let crossed = ROOM_CROSSED.swap(false, Relaxed);
            let now_us = beats::now_us();
            let even = beats::even();
            let (dry_factor, dry_engaged, dry_wet, dry_asked, dry_speed) = if MIRROR_DRY_AT_SPEED.is_asked_for() {
                let wet = super::rain::is_raining(title.0);
                let blocked = !MIRROR_DRY_AT_SPEED.on()
                    || refused
                    || !ready
                    || wet
                    || crate::script_watch::cutscene_plays()
                    || super::is_looked_at_closely()
                    || super::is_aiming();
                let speed = crate::render::samplers::camera_speed_mps();
                let (factor, engaged) = DRY_PACE.lock().unwrap_or_else(PoisonError::into_inner).step(now_us, speed, blocked);
                (factor, engaged, wet, true, speed)
            } else {
                (0.0, false, false, false, 0.0)
            };
            let period_us = DryPace::period_us(dry_factor);
            let eff_drive = drive.or_else(|| {
                (dry_factor > 0.0).then_some(if rayless && !rays {
                    gather_rest::MIRROR_DRIVE_RAYLESS
                } else {
                    gather_rest::MIRROR_DRIVE_RAYS
                })
            });
            state.set_period_us(period_us);
            state.set_place(if even { 2 * period_us / 3 } else { 0 });
            state.set_even(even);
            state.set_defer_stage(beats::Stage::Mirrors);
            state.stands_at(beats::place_for(Three::Mirrors, works && (rays || rayless) && !passes::blocked_by_mode()));
            state.drive_with(eff_drive);
            let woke = crossed && (eff_drive.is_some() || mirror_turn || mirror_wide);
            if crossed {
                state.wake_for_room(now_us);
            }
            let step = state.frame(title, works, refused || !ready, (COUNT, APART), rule, [rayless, beats::common()]);
            if sky_rest_asked && SKY_WITH_REST.works() {
                gather_rest::note_sky_mirror_rest(step == Step::Rests);
            }
            beats::note_due(beats::Stage::Mirrors, step);
            beats::note_slow_rest(Three::Mirrors, step == Step::Rests);
            WIDER.fetch_add(state.rested_wider().into(), Relaxed);
            if base_drive.is_some() {
                DRIVE_COUNTS[0].fetch_add(1, Relaxed);
                if state.is_driving() {
                    let cmps = (state.speed_mps() * 100.0) as u64;
                    DRIVE_COUNTS[1].fetch_add(1, Relaxed);
                    DRIVE_COUNTS[2].fetch_add(u64::from(step == Step::Rests), Relaxed);
                    DRIVE_COUNTS[4].fetch_add(cmps, Relaxed);
                    DRIVE_COUNTS[5].fetch_max(cmps, Relaxed);
                }
                if woke {
                    DRIVE_COUNTS[3].fetch_add(1, Relaxed);
                }
            }
            if turn_asked {
                TURN_COUNTS[0].fetch_add(1, Relaxed);
                if mirror_turn {
                    TURN_COUNTS[1].fetch_add(1, Relaxed);
                    TURN_COUNTS[2].fetch_add(u64::from(step == Step::Rests), Relaxed);
                    if state.is_driving() {
                        TURN_COUNTS[3].fetch_add(1, Relaxed);
                        TURN_COUNTS[4].fetch_add(u64::from(step == Step::Rests), Relaxed);
                    }
                    if woke {
                        TURN_COUNTS[5].fetch_add(1, Relaxed);
                    }
                }
            }
            if wide_asked {
                WIDE_COUNTS[0].fetch_add(1, Relaxed);
                if wide_ready {
                    WIDE_COUNTS[1].fetch_add(1, Relaxed);
                }
                if mirror_wide {
                    WIDE_COUNTS[2].fetch_add(1, Relaxed);
                    WIDE_COUNTS[3].fetch_add(u64::from(step == Step::Rests), Relaxed);
                    if state.is_driving() {
                        WIDE_COUNTS[4].fetch_add(1, Relaxed);
                        WIDE_COUNTS[5].fetch_add(u64::from(step == Step::Rests), Relaxed);
                    }
                    if woke {
                        WIDE_COUNTS[6].fetch_add(1, Relaxed);
                    }
                }
            }
            if dry_asked {
                DRY_COUNTS[0].fetch_add(1, Relaxed);
                if dry_wet {
                    DRY_COUNTS[3].fetch_add(1, Relaxed);
                }
                if dry_engaged || dry_factor > 0.0 {
                    let cmps = (dry_speed.max(0.0) * 100.0) as u64;
                    DRY_COUNTS[1].fetch_add(1, Relaxed);
                    DRY_COUNTS[2].fetch_add(u64::from(step == Step::Rests), Relaxed);
                    DRY_COUNTS[5].fetch_max(cmps, Relaxed);
                }
                if woke && dry_factor > 0.0 {
                    DRY_COUNTS[4].fetch_add(1, Relaxed);
                }
            }
            // (Skip copying hit distances aside while the view-turn settling window guarantees the next two frames cannot rest.)
            (step, even, state.settles_in() < 3, mirror_wide)
        };
        passes::use_wide(use_wide);
        passes::frame(step == Step::Rests);
        passes::keep(keep);
        if even {
            beats::chose_mirror(step);
        }
        FRAMES[step as usize].fetch_add(1, Relaxed);
    }
    // SAFETY: what the detour left of the function this stands in for, which has no arguments.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn()>(BODY.load(Acquire))() };
}

/// For the log: in how many frames since the last time the reflections were traced, and why.
pub(crate) fn line() -> Option<String> {
    let [due, held, calm, turned, rests] = [0, 1, 2, 3, 4].map(|n: usize| FRAMES[n].swap(0, Relaxed));
    let ran = due + held + calm + turned;
    let [untrusted, unready] = WHY.each_ref().map(|n| n.swap(0, Relaxed));
    (PLACED.get().is_some() && ran + rests > 0).then(|| {
        format!(
            "the reflections: traced in {ran} of {} frames ({due} at their turn, {calm} in a slow frame, within two seconds of a load or a cut, or where they \
             cannot rest, {turned} while the view turned, {held} held off or in a cutscene), and shown again in {rests}; the title did not trust the frame before in \
             {untrusted}, and nothing was there to show it with in {unready}; {} rested by a wider rule alone",
            ran + rests,
            WIDER.swap(0, Relaxed)
        )
    })
}

/// For the log: how often [`super::parts::MIRROR_DRIVE`] was active at driving speed and rested.
pub(crate) fn drive_line() -> Option<String> {
    let [on, driving, rested, wakes, sum_cmps, max_cmps] = DRIVE_COUNTS.each_ref().map(|n| n.swap(0, Relaxed));
    gather_rest::format_drive_line("mirror_drive", on, driving, rested, wakes, sum_cmps, max_cmps)
}

/// For the log: how often [`super::parts::MIRROR_TURN`] widened ray-traced reflection rests within the 32-pixel fill window.
pub(crate) fn turn_line() -> Option<String> {
    let [asked, on, rested, driving, rested_driving, wakes] = TURN_COUNTS.each_ref().map(|n| n.swap(0, Relaxed));
    format_turn_line(asked, on, rested, driving, rested_driving, wakes)
}

fn format_turn_line(asked: u64, on: u64, rested: u64, driving: u64, rested_driving: u64, wakes: u64) -> Option<String> {
    (asked > 0).then(|| {
        format!(
            "mirror_turn: active in {on} of {asked} frames with rays (rested in {rested}; driving {rested_driving} of {driving}, room wakes {wakes}; XIAOHU_NATIVE_PC_MIRROR_TURN=0: not)"
        )
    })
}

/// For the log: how often [`super::parts::MIRROR_WIDE`] used the 6-ring wave32 rested shader and widened high-resolution rest limits.
pub(crate) fn wide_line() -> Option<String> {
    let [asked, ready, on, rested, driving, rested_driving, wakes] = WIDE_COUNTS.each_ref().map(|n| n.swap(0, Relaxed));
    format_wide_line(asked, ready, on, rested, driving, rested_driving, wakes)
}

fn format_wide_line(asked: u64, ready: u64, on: u64, rested: u64, driving: u64, rested_driving: u64, wakes: u64) -> Option<String> {
    (asked > 0).then(|| {
        format!(
            "mirror_wide: active in {on} of {asked} frames with rays (wide shader ready in {ready}, rested in {rested}; driving {rested_driving} of {driving}, room wakes {wakes}; XIAOHU_NATIVE_PC_MIRROR_WIDE=0: not)"
        )
    })
}

/// For the log: how often [`super::parts::MIRROR_DRY_AT_SPEED`] softened dry-road reflections toward 20 Hz.
pub(crate) fn dry_speed_line() -> Option<String> {
    let [on, active, rested, wet, wakes, peak_cm_s] = DRY_COUNTS.each_ref().map(|n| n.swap(0, Relaxed));
    (on > 0).then(|| {
        format!(
            "dry reflections at speed: {active}/{on} frames >12 m/s dry, {rested} rested toward 20 Hz (peak {:.1} m/s, {wet} held for rain, {wakes} room wakes; XIAOHU_NATIVE_PC_MIRROR_DRY_AT_SPEED=0: not)",
            peak_cm_s as f32 / 100.0
        )
    })
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if !MIRROR_REST.wanted() {
        if MIRROR_DRY_AT_SPEED.wanted() {
            MIRROR_DRY_AT_SPEED.is_not("requires XIAOHU_NATIVE_PC_MIRROR_REST=1");
        }
        if MIRROR_TURN.wanted() {
            MIRROR_TURN.is_not("requires XIAOHU_NATIVE_PC_MIRROR_REST=1");
        }
        if MIRROR_WIDE.wanted() {
            MIRROR_WIDE.is_not("requires XIAOHU_NATIVE_PC_MIRROR_REST=1");
        }
        return;
    }
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    let other = gather_rest::shared_code().into_iter().chain([CODE]).find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes);
    if let Some((rva, _)) = other {
        return MIRROR_REST.is_not(&format!("+{rva:#x} is not the code expected"));
    }
    let other = gather_rest::shared_names().into_iter().chain(NAMED_AT).find(|&(place, at, after)| leads(at, code(at, 4).try_into().unwrap_or_default(), after) != place);
    if let Some((place, at, _)) = other {
        return MIRROR_REST.is_not(&format!("the code at +{at:#x} does not name +{place:#x}"));
    }
    // SAFETY: by contract; the bytes are compared, and neither function has arguments.
    match unsafe { super::before(base, &MIRRORS, mirrors as *const () as usize, &BODY, "the reflections") } {
        Ok(()) => {
            passes::asks();
            let _ = PLACED.set(Title(base));
            MIRROR_REST.is_there("the rays of the reflections on solid things are traced 30 times a second, not in every frame, while the view does not turn");
            if MIRROR_WIDE.wanted() {
                MIRROR_WIDE.is_there("opaque reflections use the 6-ring wave32 rested shader (64 px fill) and wider high-res edge limits");
            }
        }
        Err(e) => MIRROR_REST.is_not(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_at_rest_has_a_number_the_title_can_hold_and_no_traced_one_near() {
        // (Its step is one more, in 6 bits or in 16.)
        assert!(APART < 0x40 && APART >= 0x40 / 2);
        // The first piece compared lies behind what our jump takes.
        assert!(NAMED_AT.iter().all(|&(_, at, _)| !(MIRRORS.rva..MIRRORS.rva + MIRRORS.entry.len()).contains(&at)));
    }

    #[test]
    fn reflections_keep_the_strict_turn_rule_and_at_a_walk_a_tighter_one_than_the_light() {
        assert_eq!(RULE, gather_rest::STRICT);
        let (light, mirrors) = (gather_rest::walk_rule(None, false), gather_rest::walk_rule(None, true));
        assert!(mirrors != RULE && mirrors != light);
        assert!(gather_rest::MIRROR_DRIVE_RAYS != RULE && gather_rest::MIRROR_DRIVE_RAYLESS != gather_rest::MIRROR_DRIVE_RAYS);
    }

    #[test]
    fn dry_reflections_ramp_softly_between_twelve_and_eight_and_reset_on_rain() {
        let mut p = DryPace::new();
        let mut now = 1_000_000u64;
        assert_eq!((DryPace::period_us(0.0), DryPace::period_us(1.0)), (PERIOD_US, FAST_PERIOD_US));
        assert_eq!(p.step(now, 0.0, false), (0.0, false));
        now += 13_333;
        assert_eq!(p.step(now, 11.5, false), (0.0, false), "below 12 m/s stays at 30 Hz");
        now += 13_333;
        let (t1, eng1) = p.step(now, 15.0, false);
        assert!(eng1 && t1 > 0.0 && t1 < 0.1, "soft ramp-in, no single-frame jump");
        for _ in 0..45 {
            now += 13_333;
            p.step(now, 25.0, false);
        }
        assert!((p.factor - 1.0).abs() < 1e-4 && DryPace::period_us(p.factor) == FAST_PERIOD_US);
        // Hysteresis keeps engagement at 9 m/s, disengages below 8 m/s softly.
        now += 13_333;
        assert!(p.step(now, 9.0, false).1);
        now += 13_333;
        let (t2, eng2) = p.step(now, 7.5, false);
        assert!(!eng2 && t2 > 0.9 && t2 < 1.0);
        // Rain or guard resets immediately to 30 Hz.
        now += 13_333;
        assert_eq!(p.step(now, 25.0, true), (0.0, false));
        assert_eq!(DryPace::period_us(p.factor), PERIOD_US);
    }

    #[test]
    fn mirror_turn_stays_within_the_32_pixel_fill_standing_walking_and_driving() {
        // Off or without rays leaves existing rules untouched; on with rays selects TURN_BASE and TURN_DRIVE_RAYS while preserving explicit walk.
        let walk = gather_rest::walk_rule(None, true);
        assert_eq!(turn_rules(true, false, None, Some(gather_rest::MIRROR_DRIVE_RAYS)), (RULE, Some(gather_rest::MIRROR_DRIVE_RAYS)));
        assert_eq!(turn_rules(false, true, None, Some(gather_rest::MIRROR_DRIVE_RAYLESS)), (RULE, Some(gather_rest::MIRROR_DRIVE_RAYLESS)));
        assert_eq!(turn_rules(true, true, None, Some(gather_rest::MIRROR_DRIVE_RAYS)), (TURN_BASE, Some(TURN_DRIVE_RAYS)));
        assert_eq!(turn_rules(true, true, Some(walk), None), (walk, Some(TURN_DRIVE_RAYS)));

        // Cumulative border strips stay strictly inside the 32-pixel 5-ring search of 71883e40620a567a.rested.compute.hlsl.
        assert!(TURN_BASE.together * 1704.0 < 18.0 && TURN_BASE.together * 2560.0 < 32.0);
        assert!(TURN_DRIVE_RAYS.together * 1704.0 < 25.0 && TURN_DRIVE_RAYS.together * 1920.0 < 28.0);

        let edge = |now: gather_rest::Eye, before: gather_rest::Eye, near: f32| {
            now.unseen_by(&before, near).max(now.unseen_by(&before, 5000.0)).max(before.unseen_by(&now, 5000.0))
        };
        let origin = gather_rest::looking(0.0, [0.0; 3]);

        // Gentle walk pan (12 deg/s at 60 fps, 0.2 m fwd): STRICT traces, TURN_BASE rests; sudden 0.4 deg flick trips uneven; 60 deg/s traces.
        let walk_step = edge(gather_rest::looking(0.2, [0.2, 0.0, 0.0]), origin, TURN_BASE.near);
        assert!(walk_step > STRICT.unseen && walk_step <= TURN_BASE.unseen && 2.0 * walk_step <= TURN_BASE.together, "walk_step={walk_step}");
        let flick = edge(gather_rest::looking(0.4, [0.0; 3]), origin, TURN_BASE.near);
        assert!(flick <= TURN_BASE.unseen && flick > TURN_BASE.uneven, "flick={flick}");
        let fast_look = edge(gather_rest::looking(1.0, [0.0; 3]), origin, TURN_BASE.near);
        assert!(fast_look > TURN_BASE.unseen, "fast_look={fast_look}");

        // Driving lateral parallax (0.18 m/frame = ~13 m/s at 72 fps): MIRROR_DRIVE_RAYS (12 m, 0.8 %) locks out, TURN_DRIVE_RAYS (15 m, 1.4 %) rests 1-on/1-off.
        let drift = gather_rest::looking(0.0, [0.0, -0.18, 0.0]);
        let at_12m = edge(drift, origin, gather_rest::MIRROR_DRIVE_RAYS.near);
        let at_15m = edge(drift, origin, TURN_DRIVE_RAYS.near);
        assert!(at_12m > gather_rest::MIRROR_DRIVE_RAYS.unseen, "at_12m={at_12m}");
        assert!(at_15m <= TURN_DRIVE_RAYS.unseen && 2.0 * at_15m > TURN_DRIVE_RAYS.together, "at_15m={at_15m}");

        // Sharp driving bends (45 deg/s at 60 fps and 90 deg/s at 72 fps) still exceed TURN_DRIVE_RAYS.unseen and trace every frame.
        let bend_45 = edge(gather_rest::looking(0.75, [25.0 / 60.0, 0.0, 0.0]), origin, TURN_DRIVE_RAYS.near);
        let bend_90 = edge(gather_rest::looking(90.0 / 72.0, [25.0 / 72.0, 0.0, 0.0]), origin, TURN_DRIVE_RAYS.near);
        assert!(bend_45 > TURN_DRIVE_RAYS.unseen && bend_90 > TURN_DRIVE_RAYS.unseen, "bend_45={bend_45} bend_90={bend_90}");

        assert_eq!(format_turn_line(0, 0, 0, 0, 0, 0), None);
        assert_eq!(
            format_turn_line(300, 300, 150, 280, 140, 2).as_deref(),
            Some("mirror_turn: active in 300 of 300 frames with rays (rested in 150; driving 140 of 280, room wakes 2; XIAOHU_NATIVE_PC_MIRROR_TURN=0: not)")
        );
    }

    #[test]
    fn mirror_wide_unlocks_2560p_driving_within_the_64_pixel_fill_and_traces_sharp_turns() {
        let walk = gather_rest::walk_rule(None, true);
        assert_eq!(wide_rules(true, false, true, None, Some(gather_rest::MIRROR_DRIVE_RAYS)), (TURN_BASE, Some(TURN_DRIVE_RAYS)));
        assert_eq!(wide_rules(false, true, true, None, Some(gather_rest::MIRROR_DRIVE_RAYLESS)), (RULE, Some(gather_rest::MIRROR_DRIVE_RAYLESS)));
        assert_eq!(wide_rules(true, true, true, None, Some(gather_rest::MIRROR_DRIVE_RAYS)), (WIDE_BASE, Some(WIDE_DRIVE_RAYS)));
        assert_eq!(wide_rules(true, true, false, Some(walk), None), (walk, Some(WIDE_DRIVE_RAYS)));

        // Fits inside 64 px at 2560w without clamping, and clamps cleanly to 63 px at 3840w.
        assert_eq!(gather_rest::fits_px(WIDE_BASE, 2560.0, WIDE_FILLS), WIDE_BASE);
        assert_eq!(gather_rest::fits_px(WIDE_DRIVE_RAYS, 2560.0, WIDE_FILLS), WIDE_DRIVE_RAYS);
        assert!(WIDE_BASE.together * 2560.0 < 40.0 && WIDE_DRIVE_RAYS.together * 2560.0 < 50.0);
        let fit_4k = gather_rest::fits_px(WIDE_DRIVE_RAYS, 3840.0, WIDE_FILLS);
        assert!(fit_4k.together * 3840.0 <= 64.0 && fit_4k.unseen * 3840.0 <= 64.0);

        let edge = |now: gather_rest::Eye, before: gather_rest::Eye, near: f32| {
            now.unseen_by(&before, near).max(now.unseen_by(&before, 5000.0)).max(before.unseen_by(&now, 5000.0))
        };
        let origin = gather_rest::looking(0.0, [0.0; 3]);

        // 2560w 31-px clamp (1.21 %) locks out 0.28 m/f lateral drift and 0.75 deg/f curves at 15 m, while WIDE_DRIVE_RAYS rests.
        let clamp_31 = gather_rest::fits_px(TURN_DRIVE_RAYS, 2560.0, 31.0);
        let drift_45 = edge(gather_rest::looking(0.0, [0.0, -0.28, 0.0]), origin, WIDE_DRIVE_RAYS.near);
        let curve_45 = edge(gather_rest::looking(0.75, [0.33, 0.0, 0.0]), origin, WIDE_DRIVE_RAYS.near);
        assert!(drift_45 > clamp_31.unseen && drift_45 <= WIDE_DRIVE_RAYS.unseen, "drift_45={drift_45}");
        assert!(curve_45 > clamp_31.unseen && curve_45 <= WIDE_DRIVE_RAYS.unseen, "curve_45={curve_45}");

        // Sharp turns (1.25 deg/f and 1.50 deg/f) still exceed WIDE_DRIVE_RAYS.unseen and trace every frame.
        let sharp_75 = edge(gather_rest::looking(1.25, [25.0 / 60.0, 0.0, 0.0]), origin, WIDE_DRIVE_RAYS.near);
        let sharp_90 = edge(gather_rest::looking(1.50, [25.0 / 60.0, 0.0, 0.0]), origin, WIDE_DRIVE_RAYS.near);
        assert!(sharp_75 > WIDE_DRIVE_RAYS.unseen && sharp_90 > WIDE_DRIVE_RAYS.unseen, "sharp_75={sharp_75} sharp_90={sharp_90}");

        // Standing/walking gentle pan rests, flick trips uneven, fast look traces.
        let walk_pan = edge(gather_rest::looking(0.55, [0.1, 0.0, 0.0]), origin, WIDE_BASE.near);
        let flick = edge(gather_rest::looking(0.50, [0.0; 3]), origin, WIDE_BASE.near);
        let fast = edge(gather_rest::looking(1.00, [0.0; 3]), origin, WIDE_BASE.near);
        assert!(walk_pan > TURN_BASE.unseen && walk_pan <= WIDE_BASE.unseen, "walk_pan={walk_pan}");
        assert!(flick <= WIDE_BASE.unseen && flick > WIDE_BASE.uneven, "flick={flick}");
        assert!(fast > WIDE_BASE.unseen, "fast={fast}");

        assert_eq!(format_wide_line(0, 0, 0, 0, 0, 0, 0), None);
        assert_eq!(
            format_wide_line(300, 300, 300, 148, 280, 140, 2).as_deref(),
            Some("mirror_wide: active in 300 of 300 frames with rays (wide shader ready in 300, rested in 148; driving 140 of 280, room wakes 2; XIAOHU_NATIVE_PC_MIRROR_WIDE=0: not)")
        );
    }
}