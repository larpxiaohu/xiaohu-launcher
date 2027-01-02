//! Coarser light caches (rayless and ray-traced) and rayless probes, volumetric fog and sky prepass only while moving fast (`XIAOHU_NATIVE_PC_MOTION_REST=1`; off by default).
//!
//! Reads the shared smoothed camera speed from V04's speed measure (`crate::render::samplers::camera_speed_mps()`), which
//! already subtracts third-person orbit motion (`SPEED_ORBIT_ARM`), resets on cuts/pauses/teleports, and clears to `0.0` in
//! Photo Mode, cutscenes, aiming and narrow rifle scopes (`<= 35 deg`).
//!
//! Above `ENGAGE_MPS` (12 m/s, ~43 km/h) this engages with hysteresis (off below `DISENGAGE_MPS`, 8 m/s, ~29 km/h) and ramps a
//! soft factor `t` in `0.0..=1.0` over `RAMP_IN_S` / `RAMP_OUT_S` so nothing pops on entry or exit:
//! - Light caches (`probe_rest`, both rayless and with ray tracing on while `probe_rest` paces): smoothly steps from 30 Hz (~1/2 of
//!   frames) to 20 Hz (~1/3 of frames) and enables `REST_BY_ROOMS` doorway-slide tolerance so shop fronts no longer trigger 2 s full-rate
//!   stretches. While ray tracing is off alone:
//! - Probe gathering (`gather_rest`): smoothly widens edge rule and steps 30 Hz -> 15 Hz (diffuse GI is still written every frame by
//!   `render/estimate.rs`, so only blurred rough specular probes rest).
//! - Volumetric fog (`fog_rest` / `fog_trails`): smoothly widens `(CLOSE, SHIFT)` from `(5 m, 0.015)` to `(20 m, 0.035)` and steps
//!   30 Hz -> 20 Hz (~1/3 of frames), while keeping moving-headlight (`one_moves`), new-lamp, weather, lightning and cut guards intact.
//! - Sky prepass (`sky_rest`): smoothly widens steady-pass rest from 2 of 3 frames to 5 of 6 frames (leaving `NEVER` passes untouched).
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, PoisonError};

use super::fog_trails::{CLOSE as FOG_CLOSE, SHIFT as FOG_SHIFT};
use super::gather_rest::{Rule, STRICT};
use super::parts::{MOTION_REST, STILL_REST};
use super::probe_rest::PAUSE_US;
use super::sky_rest::MOST as SKY_MOST;
use super::water_rest::PERIOD_US;

/// Camera speed thresholds (m/s): engage above 12 m/s (~43 km/h), disengage below 8 m/s (~29 km/h).
const ENGAGE_MPS: f32 = 12.0;
const DISENGAGE_MPS: f32 = 8.0;
/// Soft ramp durations (seconds) into and out of fast motion, and a faster ramp-out when a crash stops the car at once.
const RAMP_IN_S: f32 = 0.50;
const RAMP_OUT_S: f32 = 0.35;
const CRASH_STOP_MPS: f32 = 1.5;
const CRASH_RAMP_OUT_S: f32 = 0.10;

/// Full-speed rayless targets at `t = 1.0`.
/// Light caches & fog: 50 ms (20 Hz -> 1/3 of frames at 60 fps, ~28 % at 71 fps).
pub(super) const FAST_PERIOD_US: u64 = 50_000;
/// Standing-still rays-ON light-cache cadence (`STILL_REST`): 66.7 ms (15 Hz -> ~22 % of frames at 68 fps; wakes at once on any lamp/room/camera move).
pub(super) const STILL_CACHE_PERIOD_US: u64 = 2 * PERIOD_US;
/// Stillness gate for [`STILL_REST`]: must stay within these per-frame bounds for `STILL_HOLD_US` before engaging; any larger move wakes at once.
const STILL_HOLD_US: u64 = 500_000;
const STILL_MOVE_M2: f64 = 0.015 * 0.015;
const STILL_TURN_COS: f64 = 0.999_996_573_249_755_6; // cos(0.15 deg)
const STILL_FOV_DEG: f32 = 0.05;
const FAST_CACHE_PERIOD_US: u64 = 50_000;
const FAST_FOG_PERIOD_US: u64 = 50_000;
/// Probe gathering (rough specular only; diffuse GI is overwritten every frame): 66.7 ms (15 Hz, matching `PROBES_SLOW`).
const FAST_GATHER_PERIOD_US: u64 = 2 * PERIOD_US;
const FAST_GATHER_UNSEEN: f32 = 0.035;
const FAST_GATHER_TOGETHER_MIN: f32 = 0.015;
const FAST_GATHER_TOGETHER: f32 = 0.035;
const FAST_GATHER_NEAR: f32 = 15.0;
/// Volumetric fog view-shift window at full speed (`CLOSE = 20 m`, `SHIFT = 0.035`).
const FAST_FOG_CLOSE: f32 = 20.0;
const FAST_FOG_SHIFT: f32 = 0.035;
/// Sky prepass steady passes: up to 5 consecutive rested frames (runs 1 of 6 frames, ~12 Hz at 71 fps).
const FAST_SKY_MOST: u32 = 5;

#[derive(Clone, Copy, Debug)]
struct Snapshot {
    factor: f32,
    speed: f32,
    engaged: bool,
    blocked: bool,
}

struct Tracker {
    last_us: Option<u64>,
    engaged: bool,
    factor: f32,
}

impl Tracker {
    const fn new() -> Tracker {
        Tracker { last_us: None, engaged: false, factor: 0.0 }
    }

    fn reset(&mut self) {
        self.engaged = false;
        self.factor = 0.0;
    }

    fn step(&mut self, now_us: u64, speed_mps: f32, cut: bool, blocked: bool) -> Snapshot {
        let prev_us = self.last_us.replace(now_us);
        if blocked || cut || !speed_mps.is_finite() {
            self.reset();
            return Snapshot { factor: 0.0, speed: 0.0, engaged: false, blocked };
        }
        let Some(before_us) = prev_us else {
            self.reset();
            return Snapshot { factor: 0.0, speed: speed_mps.max(0.0), engaged: false, blocked: false };
        };
        let dt_us = now_us.saturating_sub(before_us);
        if dt_us == 0 || dt_us >= PAUSE_US {
            self.reset();
            return Snapshot { factor: 0.0, speed: 0.0, engaged: false, blocked: false };
        }
        let dt_s = dt_us as f32 * 1e-6;
        let speed = speed_mps.max(0.0);
        if self.engaged {
            if speed <= DISENGAGE_MPS {
                self.engaged = false;
            }
        } else if speed >= ENGAGE_MPS {
            self.engaged = true;
        }
        self.factor = if self.engaged {
            (self.factor + dt_s / RAMP_IN_S).min(1.0)
        } else {
            let ramp_out = if speed < CRASH_STOP_MPS { CRASH_RAMP_OUT_S } else { RAMP_OUT_S };
            (self.factor - dt_s / ramp_out).max(0.0)
        };
        Snapshot { factor: self.factor, speed, engaged: self.engaged, blocked: false }
    }
}

type Stance = ([f32; 3], [f32; 3], f32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StillSnap {
    active: bool,
    moved: bool,
    blocked: bool,
}

/// Tracks continuous camera stillness for [`STILL_REST`]: engages after [`STILL_HOLD_US`] and resets immediately on any move, turn, zoom, cut, pause or block.
struct StillTracker {
    last_us: Option<u64>,
    last_stance: Option<Stance>,
    still_us: u64,
    active: bool,
}

fn stance_still((b0, p0, f0): Stance, (b1, p1, f1): Stance) -> bool {
    let dx = f64::from(p1[0]) - f64::from(p0[0]);
    let dy = f64::from(p1[1]) - f64::from(p0[1]);
    let dz = f64::from(p1[2]) - f64::from(p0[2]);
    let dist_sq = dx * dx + dy * dy + dz * dz;
    let dfov = (f1 - f0).abs();
    if !dist_sq.is_finite() || !dfov.is_finite() || dist_sq > STILL_MOVE_M2 || dfov > STILL_FOV_DEG {
        return false;
    }
    let dot = f64::from(b0[0]) * f64::from(b1[0]) + f64::from(b0[1]) * f64::from(b1[1]) + f64::from(b0[2]) * f64::from(b1[2]);
    let l0 = f64::from(b0[0]) * f64::from(b0[0]) + f64::from(b0[1]) * f64::from(b0[1]) + f64::from(b0[2]) * f64::from(b0[2]);
    let l1 = f64::from(b1[0]) * f64::from(b1[0]) + f64::from(b1[1]) * f64::from(b1[1]) + f64::from(b1[2]) * f64::from(b1[2]);
    dot.is_finite() && l0.is_finite() && l1.is_finite() && l0 > 1e-8 && l1 > 1e-8 && dot > 0.0 && dot * dot >= STILL_TURN_COS * STILL_TURN_COS * l0 * l1
}

impl StillTracker {
    const fn new() -> StillTracker {
        StillTracker { last_us: None, last_stance: None, still_us: 0, active: false }
    }

    fn reset(&mut self) {
        self.still_us = 0;
        self.active = false;
    }

    fn step(&mut self, now_us: u64, stance: Option<Stance>, cut: bool, blocked: bool) -> StillSnap {
        let prev_us = self.last_us.replace(now_us);
        let prev_stance = std::mem::replace(&mut self.last_stance, stance);
        if blocked || cut {
            self.reset();
            return StillSnap { active: false, moved: false, blocked };
        }
        let (Some(before_us), Some(before), Some(now)) = (prev_us, prev_stance, stance) else {
            self.reset();
            return StillSnap { active: false, moved: true, blocked: false };
        };
        let dt_us = now_us.saturating_sub(before_us);
        if dt_us == 0 || dt_us >= PAUSE_US || !stance_still(before, now) {
            self.reset();
            return StillSnap { active: false, moved: true, blocked: false };
        }
        self.still_us = self.still_us.saturating_add(dt_us);
        self.active = self.still_us >= STILL_HOLD_US;
        StillSnap { active: self.active, moved: false, blocked: false }
    }
}

static STILL_TRACKER: Mutex<StillTracker> = Mutex::new(StillTracker::new());
static STILL_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Periodic log counters for [`STILL_REST`]: `[total, active, moved, blocked]`.
static STILL_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

static TRACKER: Mutex<Tracker> = Mutex::new(Tracker::new());
/// Published lock-free ramp factor (`f32::to_bits()`, `0.0..=1.0`).
static FACTOR: AtomicU32 = AtomicU32::new(0);
/// Periodic log counters: `[total, engaged, ramping, blocked, peak_cm_s]`.
static STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Engaged frames since the last line while ray tracing is on.
static RAYS_ENGAGED: AtomicU64 = AtomicU64::new(0);

/// Marks `MOTION_REST` in place once `probe_rest` has hooked `UPDATE`.
pub(super) fn installed() {
    MOTION_REST.is_there("light caches (1/3 of frames + REST_BY_ROOMS, with rays on too) and rayless probe gathering, volumetric fog and sky prepass soften above 12 m/s and restore below 8 m/s");
}

/// Marks `STILL_REST` in place once `probe_rest` has hooked `UPDATE`.
pub(super) fn installed_still() {
    STILL_REST.is_there("with ray tracing on and the camera standing still, light caches rest to 15 Hz (+ REST_BY_ROOMS), diffuse gathering and fog to 20 Hz, and sky prepass to 5 of 6 frames; wakes at once on movement");
}

/// Whether speed-adaptive resting is blocked in this frame. With ray tracing on, only the light caches pace at speed (`probe_rest`),
/// so `motion_rest` stands down whenever `probe_rest` is not pacing (`!caches_pace`).
fn is_blocked(works: bool, rays: bool, caches_pace: bool, cutscene: bool, close: bool, aiming: bool) -> bool {
    !works || (rays && !caches_pace) || cutscene || close || aiming
}

/// Called once per frame on the update thread from `probe_rest::update` / `tell_sky`.
pub(super) fn update(now_us: u64, cut: bool) {
    let motion_in = MOTION_REST.is_in_place();
    let still_in = STILL_REST.is_in_place();
    if !motion_in && !still_in {
        return;
    }
    let rays = crate::render::finds_with_rays();
    let cutscene = crate::script_watch::cutscene_plays();
    let close = super::is_looked_at_closely();
    let aiming = super::is_aiming();
    if motion_in {
        let blocked = is_blocked(MOTION_REST.works(), rays, super::probe_rest::paces(), cutscene, close, aiming);
        let speed = crate::render::samplers::camera_speed_mps();
        let snap = TRACKER.lock().unwrap_or_else(PoisonError::into_inner).step(now_us, speed, cut, blocked);
        FACTOR.store(snap.factor.to_bits(), Release);
        STATS[0].fetch_add(1, Relaxed);
        if snap.engaged {
            STATS[1].fetch_add(1, Relaxed);
            if rays {
                RAYS_ENGAGED.fetch_add(1, Relaxed);
            }
        } else if snap.factor > 0.0 {
            STATS[2].fetch_add(1, Relaxed);
        }
        if snap.blocked {
            STATS[3].fetch_add(1, Relaxed);
        }
        STATS[4].fetch_max((snap.speed * 100.0) as u64, Relaxed);
    }
    if still_in {
        let blocked = !STILL_REST.works() || !rays || cutscene || close || aiming;
        let stance = super::camera_place::stance_now();
        let snap = STILL_TRACKER.lock().unwrap_or_else(PoisonError::into_inner).step(now_us, stance, cut, blocked);
        STILL_ACTIVE.store(snap.active, Release);
        STILL_STATS[0].fetch_add(1, Relaxed);
        STILL_STATS[1].fetch_add(u64::from(snap.active), Relaxed);
        STILL_STATS[2].fetch_add(u64::from(snap.moved), Relaxed);
        STILL_STATS[3].fetch_add(u64::from(snap.blocked), Relaxed);
    }
}

/// Current soft speed factor in `0.0..=1.0` (`0.0` while standing, slow, turning on the spot, guarded, ray-traced or off).
#[inline]
pub(super) fn factor() -> f32 {
    f32::from_bits(FACTOR.load(Acquire))
}

/// Whether [`STILL_REST`] is currently engaged (camera standing still with ray tracing on).
#[inline]
pub(super) fn still_active() -> bool {
    STILL_ACTIVE.load(Acquire)
}

/// Whether `probe_rest::Light` should tolerate outdoor `INDOORS` doorway slides while moving fast or standing still (`REST_BY_ROOMS` behavior).
#[inline]
pub(super) fn rooms_tolerant() -> bool {
    factor() > 0.0 || still_active()
}

/// Smoothly interpolates rayless light-cache period from 30 Hz (`PERIOD_US`, ~1/2 of frames) at `t = 0` to 20 Hz (`50 ms`, ~1/3 of frames) at `t = 1`.
pub(super) fn cache_period_us(t: f32) -> u64 {
    let t = t.clamp(0.0, 1.0);
    PERIOD_US + (((FAST_CACHE_PERIOD_US - PERIOD_US) as f32) * t).round() as u64
}

/// Smoothly interpolates rayless probe gathering period from 30 Hz (`PERIOD_US`) at `t = 0` to 15 Hz (`2 * PERIOD_US`) at `t = 1`.
pub(super) fn gather_pace_us(t: f32) -> u64 {
    let t = t.clamp(0.0, 1.0);
    PERIOD_US + (((FAST_GATHER_PERIOD_US - PERIOD_US) as f32) * t).round() as u64
}

/// Smoothly widens rayless probe gathering edge rule from `STRICT` at `t = 0` to `SLOW`-like tolerance at `t = 1`.
pub(super) fn gather_rule(t: f32) -> Rule {
    let t = t.clamp(0.0, 1.0);
    let unseen = STRICT.unseen + (FAST_GATHER_UNSEEN - STRICT.unseen) * t;
    let settles = ((1.0 - t) * 4.0).round() as u32;
    let together = FAST_GATHER_TOGETHER_MIN + (FAST_GATHER_TOGETHER - FAST_GATHER_TOGETHER_MIN) * t;
    let mut rule = Rule::new(unseen, settles, f32::INFINITY, together);
    rule.near = STRICT.near + (FAST_GATHER_NEAR - STRICT.near) * t;
    rule
}

/// Smoothly interpolates rayless volumetric fog period from 30 Hz (`PERIOD_US`) at `t = 0` to 20 Hz (`50 ms`, ~1/3 of frames) at `t = 1`.
pub(super) fn fog_period_us(t: f32) -> u64 {
    let t = t.clamp(0.0, 1.0);
    PERIOD_US + (((FAST_FOG_PERIOD_US - PERIOD_US) as f32) * t).round() as u64
}

/// Smoothly widens volumetric fog `(close_m, shift_limit)` from `(5.0, 0.015)` at `t = 0` to `(20.0, 0.035)` at `t = 1`.
pub(super) fn fog_limits(t: f32) -> (f32, f32) {
    let t = t.clamp(0.0, 1.0);
    (FOG_CLOSE + (FAST_FOG_CLOSE - FOG_CLOSE) * t, FOG_SHIFT + (FAST_FOG_SHIFT - FOG_SHIFT) * t)
}

/// Smoothly widens sky prepass max consecutive rested frames from `MOST` (2 -> 1 of 3) at `t = 0` to `FAST_SKY_MOST` (5 -> 1 of 6) at `t = 1`.
pub(super) fn sky_most(t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    SKY_MOST + (((FAST_SKY_MOST - SKY_MOST) as f32) * t).round() as u32
}

/// Periodic log summary for `render/hooks.rs::others_lines`.
pub(crate) fn line() -> Option<String> {
    if !MOTION_REST.is_in_place() {
        return None;
    }
    said_with_rays(STATS.each_ref().map(|n| n.swap(0, Relaxed)), RAYS_ENGAGED.swap(0, Relaxed))
}

/// Periodic log summary for [`STILL_REST`] in `render/hooks.rs::others_lines`.
pub(crate) fn still_line() -> Option<String> {
    if !STILL_REST.is_in_place() {
        return None;
    }
    said_still(STILL_STATS.each_ref().map(|n| n.swap(0, Relaxed)))
}

fn said_still([total, active, moved, blocked]: [u64; 4]) -> Option<String> {
    (total > 0).then(|| {
        format!(
            "standing still with rays: active in {active} of {total} frames (moved in {moved}, held or guarded in {blocked}; XIAOHU_NATIVE_PC_STILL_REST)"
        )
    })
}

#[cfg(test)]
fn said(stats: [u64; 5]) -> Option<String> {
    said_with_rays(stats, 0)
}

fn said_with_rays([total, engaged, ramping, blocked, peak_cm_s]: [u64; 5], engaged_rays: u64) -> Option<String> {
    (total > 0).then(|| {
        let with_rays = if engaged_rays > 0 { format!("{engaged_rays} with rays, ") } else { String::new() };
        format!(
            "at speed: engaged in {engaged} of {total} frames ({with_rays}ramping out in {ramping}, held or guarded in {blocked}, peak {:.1} m/s; XIAOHU_NATIVE_PC_MOTION_REST)",
            peak_cm_s as f64 / 100.0
        )
    })
}

#[cfg(test)]
mod tests {
    use super::super::gather_rest::looking;
    use super::*;

    const FRAME_US: u64 = 14_085; // ~71 fps

    #[test]
    fn hysteresis_engages_above_12_holds_at_9_and_softly_ramps_out_below_8() {
        let mut t = Tracker::new();
        let mut now = 1_000_000u64;
        let dt = FRAME_US as f32 * 1e-6;

        // Standing and slow cruise (0..11 m/s) never engage.
        for speed in [0.0, 5.0, 10.5] {
            for _ in 0..40 {
                let s = t.step(now, speed, false, false);
                assert!(!s.engaged && s.factor == 0.0);
                now += FRAME_US;
            }
        }

        // Accelerate to 25 m/s: engages and ramps smoothly 0 -> 1 over ~0.5 s without jumping.
        let mut prev_f = 0.0f32;
        for _ in 0..60 {
            let s = t.step(now, 25.0, false, false);
            assert!(s.factor >= prev_f - 1e-6 && s.factor - prev_f <= dt / RAMP_IN_S + 1e-4);
            prev_f = s.factor;
            now += FRAME_US;
        }
        assert!(t.engaged && (t.factor - 1.0).abs() < 1e-5);

        // Decelerate into the deadband (9.0 m/s): stays engaged.
        for _ in 0..60 {
            let s = t.step(now, 9.0, false, false);
            assert!(s.engaged && (s.factor - 1.0).abs() < 1e-5);
            now += FRAME_US;
        }

        // Drop below 8 m/s (6.0 m/s): disengages and ramps smoothly 1 -> 0 over ~0.35 s.
        let mut prev_f = 1.0f32;
        let mut saw_mid = false;
        for _ in 0..60 {
            let s = t.step(now, 6.0, false, false);
            assert!(s.factor <= prev_f + 1e-6 && prev_f - s.factor <= dt / RAMP_OUT_S + 1e-4);
            if !s.engaged && s.factor > 0.1 && s.factor < 0.9 {
                saw_mid = true;
            }
            prev_f = s.factor;
            now += FRAME_US;
        }
        assert!(!t.engaged && t.factor == 0.0 && saw_mid);
    }

    #[test]
    fn cuts_pauses_and_guards_reset_immediately() {
        let mut t = Tracker::new();
        let mut now = 1_000_000u64;
        let engage = |t: &mut Tracker, now: &mut u64| {
            for _ in 0..50 {
                t.step(*now, 25.0, false, false);
                *now += FRAME_US;
            }
            assert!(t.engaged && t.factor > 0.99);
        };
        // Photo Mode / cutscene / aiming / rays on / part held off.
        engage(&mut t, &mut now);
        let s = t.step(now, 25.0, false, true);
        assert!(!s.engaged && s.factor == 0.0 && s.blocked);
        now += FRAME_US;

        // Cut flag.
        engage(&mut t, &mut now);
        let s = t.step(now, 25.0, true, false);
        assert!(!s.engaged && s.factor == 0.0);
        now += FRAME_US;

        // Pause (>= PAUSE_US).
        engage(&mut t, &mut now);
        now += PAUSE_US;
        let s = t.step(now, 25.0, false, false);
        assert!(!s.engaged && s.factor == 0.0);
        now += FRAME_US;

        // Non-finite speed.
        engage(&mut t, &mut now);
        let s = t.step(now, f32::NAN, false, false);
        assert!(!s.engaged && s.factor == 0.0);
    }

    #[test]
    fn periods_rules_fog_and_sky_interpolate_cleanly_and_cover_25_mps() {
        assert_eq!((cache_period_us(0.0), cache_period_us(1.0)), (PERIOD_US, FAST_CACHE_PERIOD_US));
        assert_eq!((gather_pace_us(0.0), gather_pace_us(1.0)), (PERIOD_US, FAST_GATHER_PERIOD_US));
        assert_eq!((fog_period_us(0.0), fog_period_us(1.0)), (PERIOD_US, FAST_FOG_PERIOD_US));
        assert_eq!((fog_limits(0.0), fog_limits(1.0)), ((FOG_CLOSE, FOG_SHIFT), (FAST_FOG_CLOSE, FAST_FOG_SHIFT)));
        assert_eq!((sky_most(0.0), sky_most(1.0)), (SKY_MOST, FAST_SKY_MOST));
        let (gr0, gr1) = (gather_rule(0.0), gather_rule(1.0));
        assert_eq!((gr0.unseen, gr1.unseen, gr1.settles, gr1.together), (STRICT.unseen, FAST_GATHER_UNSEEN, 0, FAST_GATHER_TOGETHER));
        assert_eq!((gr0.near, gr1.near), (STRICT.near, FAST_GATHER_NEAR));

        // Straight 25 m/s at 71 fps across two rested frames stays well inside fast fog limits, while a sharp 150 deg/s turn still wakes fog.
        let (close, shift) = fog_limits(1.0);
        let e0 = looking(0.0, [0.0, 0.0, 1.6]);
        let e2 = looking(0.0, [25.0 * 2.0 / 71.0, 0.0, 1.6]);
        let straight = e2.unseen_by(&e0, close).max(e0.unseen_by(&e2, close));
        assert!(straight < shift, "straight 2-frame shift {straight} >= {shift}");
        let sharp = looking(150.0 / 71.0, [25.0 / 71.0, 0.0, 1.6]);
        let turn = sharp.unseen_by(&e0, 5000.0).max(e0.unseen_by(&sharp, 5000.0));
        assert!(turn > shift, "sharp 150 deg/s turn {turn} <= {shift}");
    }

    #[test]
    fn crash_stop_ramps_out_promptly() {
        let mut t = Tracker::new();
        let mut now = 1_000_000u64;
        for _ in 0..50 {
            t.step(now, 25.0, false, false);
            now += FRAME_US;
        }
        assert!(t.engaged && t.factor > 0.99);
        for _ in 0..9 {
            t.step(now, 0.0, false, false);
            now += FRAME_US;
        }
        assert!(!t.engaged && t.factor == 0.0, "factor {}", t.factor);
    }

    #[test]
    fn still_tracker_engages_after_half_second_and_wakes_immediately() {
        let mut t = StillTracker::new();
        let mut now = 1_000_000u64;
        let base: Stance = ([0.0, 1.0, 0.0], [10.0, 20.0, 2.0], 60.0);
        // First 35 frames (~0.49 s) warm up without engaging; frame 36+ (>= 0.50 s) engages.
        let mut engaged_at = None;
        for i in 0..45 {
            let s = t.step(now, Some(base), false, false);
            if s.active && engaged_at.is_none() {
                engaged_at = Some(i);
            }
            now += FRAME_US;
        }
        assert!(engaged_at.is_some_and(|i| (35..=38).contains(&i)), "engaged_at={engaged_at:?}");
        // Tiny camera motion (> 1.5 cm), turn (> 0.15 deg), zoom (> 0.05 deg), cut, pause or block wakes immediately.
        let moved: Stance = ([0.0, 1.0, 0.0], [10.03, 20.0, 2.0], 60.0);
        let s = t.step(now, Some(moved), false, false);
        assert!(!s.active && s.moved);
        now += FRAME_US;
        for _ in 0..40 {
            t.step(now, Some(moved), false, false);
            now += FRAME_US;
        }
        assert!(t.active);
        let rad = 0.25f32.to_radians();
        let turned: Stance = ([rad.sin(), rad.cos(), 0.0], [10.03, 20.0, 2.0], 60.0);
        assert!(!t.step(now, Some(turned), false, false).active);
        now += FRAME_US;
        for _ in 0..40 {
            t.step(now, Some(turned), false, false);
            now += FRAME_US;
        }
        assert!(t.active);
        assert!(!t.step(now, Some(turned), false, true).active);
        assert_eq!(said_still([0; 4]), None);
        let line = said_still([300, 240, 40, 20]).unwrap();
        assert!(line.contains("active in 240 of 300 frames") && line.contains("XIAOHU_NATIVE_PC_STILL_REST"), "{line}");
    }

    #[test]
    fn log_line_reports_only_when_frames_were_seen() {
        assert_eq!(said([0; 5]), None);
        let line = said([600, 420, 30, 15, 2530]).unwrap();
        assert!(line.contains("engaged in 420 of 600 frames") && line.contains("peak 25.3 m/s"), "{line}");
    }

    #[test]
    fn rays_on_runs_only_when_light_caches_pace_and_reports_in_log() {
        assert!(!is_blocked(true, true, true, false, false, false));
        assert!(is_blocked(true, true, false, false, false, false));
        assert!(!is_blocked(true, false, false, false, false, false));
        assert!(is_blocked(false, true, true, false, false, false));
        assert!(is_blocked(true, true, true, true, false, false));
        assert!(is_blocked(true, true, true, false, true, false));
        assert!(is_blocked(true, true, true, false, false, true));

        let line = said_with_rays([300, 280, 10, 0, 1780], 280).unwrap();
        assert!(line.contains("engaged in 280 of 300 frames (280 with rays, ramping out in 10"), "{line}");
        assert!(line.contains("peak 17.8 m/s"), "{line}");
        let rayless = said_with_rays([300, 280, 10, 0, 1780], 0).unwrap();
        assert!(!rayless.contains("with rays"), "{rayless}");
    }
}
