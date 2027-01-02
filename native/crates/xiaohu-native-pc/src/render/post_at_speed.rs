//! Softly-ramped post-effects resting above driving speed (`XIAOHU_NATIVE_PC_POST_AT_SPEED=1`, off by default; `engine::parts::POST_AT_SPEED`).
//!
//! Uses V04's shared camera-speed estimate (`render/samplers.rs::camera_speed_mps()`), engaging above 12 m/s (~43 km/h) and disengaging below
//! 8 m/s (~29 km/h) with a soft ramp (`0.50 s` in, `0.35 s` out, `0.10 s` on crash-stop below 1.5 m/s) so nothing jumps in one frame.
//! Standing, walking, orbiting on the spot, Photo Mode (`PHOTO_PARTS`), cutscenes, aiming, narrow scopes, cuts, pauses, and slow frames
//! (`< ~39.2 fps`) keep every pass at 100 % full rate.
//!
//! While moving fast in phase 15 (`scene, post effects`), three verified low-visibility post sub-chains soften without creating any new GPU
//! pipeline mid-play:
//! 1. **Bloom compute chain** (`CS_BloomDownsampleKarisWithOpticalMask` and downstream phase-15 `bloom` mips): smoothly stretches refresh period
//!    from 60 Hz (`16.7 ms`) to 20 Hz (`50 ms`, ~1 of 3 frames at 60–75 fps), only after 2 warm full runs verify every written UAV texture is
//!    non-aliased (`alias_slot.is_none()`) and `!DISCARDS.on()`. Leaves pre-optical-mask exposure downsamples untouched.
//! 2. **Radar backdrop Gaussian pyramid** (`PS_PassthroughCopy` + 5 down + 5 up `PS_GaussianPyramidAnalysis`/`Synthesis`): rests on the same
//!    softly-ramped 20 Hz cadence when `render/backdrop.rs` confirms the radar is alone in its corner and the target is non-aliased; on run
//!    frames at speed, applies `backdrop::near` radar-corner scissoring (bit-identical under the radar).
//! 3. **DoF/haze disocclusion search** (`CS_ReconstructSurfaces` + `CS_Disocclusion`, cleared to 0 via existing `estimate.rs` `Part::Nothing`):
//!    engages once the ramp reaches `0.5` (~0.25 s above 12 m/s) under DLSS/FSR when DoF/haze disocclusion behind fast cars is unseen; pre-warms
//!    `estimate.rs::Passes` on the first `CS_Disocclusion` dispatch while slow/loading so zero PSOs are built mid-drive.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{AcqRel, Relaxed}};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::backdrop::{self, Step as BackdropStep};
use super::engine::Pipe;
use super::history_rest;
use super::plan::Plan;
use super::records::Says;
use super::recorder::Recorder;
use super::samplers;
use crate::engine::beats;
use crate::engine::parts::{DISCARDS, POST_AT_SPEED};

/// Phase 15 (`scene, post effects`).
const PHASE: u32 = 15;
/// `CS_BloomDownsampleKarisWithOpticalMask`: first pass of the bloom mip chain (runs after exposure's own Karis downsample).
const OPTICAL_MASK: u64 = 0x84ca_b312_955c_0693;

/// Shared driving-speed hysteresis (m/s): engage above 12 m/s, disengage below 8 m/s.
const ENGAGE_MPS: f32 = 12.0;
const DISENGAGE_MPS: f32 = 8.0;
/// Soft ramp durations (seconds) into and out of fast motion, plus rapid recovery on crash-stop.
const RAMP_IN_S: f32 = 0.50;
const RAMP_OUT_S: f32 = 0.35;
const CRASH_STOP_MPS: f32 = 1.5;
const CRASH_RAMP_OUT_S: f32 = 0.10;
/// Ramp threshold at which the DoF/haze disocclusion skip engages (~0.25 s into cruising above 12 m/s).
const HISTORY_THRESHOLD: f32 = 0.5;

/// Refresh period targets (microseconds): 60 Hz at `t = 0` smoothly stretched to 20 Hz (`50 ms`) at `t = 1`.
const BASE_PERIOD_US: u64 = 16_667;
const FAST_PERIOD_US: u64 = 50_000;
/// Maximum consecutive rested frames before forcing a full refresh.
const MAX_REST_STREAK: u32 = 2;
/// Minimum clean full-rate run frames required before resting bloom (populates 2-slot ping-pong targets).
const WARM_RUNS: u32 = 2;
/// Frame gap treated as a pause or load (microseconds).
const PAUSE_US: u64 = 100_000;
/// Frame time above which resting holds off (~39.2 fps, microseconds).
const SLOW_US: u64 = 25_500;
/// Post-pause/cut calm window (microseconds).
const CALM_US: u64 = 1_500_000;
/// A frame arriving slightly early still counts as due.
const SOON_US: u64 = 1_500;

/// Per-frame latched decision shared by all post sub-chains in a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Decision {
    frame: u64,
    factor: f32,
    engaged: bool,
    rest_post: bool,
    rest_history: bool,
}

/// Pure speed-ramp and cadence state machine (unit-tested without D3D12).
struct Pace {
    last_frame: Option<u64>,
    last_us: Option<u64>,
    calm_until_us: u64,
    engaged: bool,
    factor: f32,
    last_run_us: u64,
    rest_streak: u32,
    decision: Option<Decision>,
    // Bloom chain tracking within the current frame and across warm-up.
    bloom_mask_frame: Option<u64>,
    bloom_warm: u32,
    bloom_aliased: bool,
    // Radar backdrop chain tracking when `Step::Copies` was rested in this frame.
    backdrop_rest_frame: Option<u64>,
    backdrop_picture: Option<u32>,
}

impl Pace {
    const fn new() -> Pace {
        Pace {
            last_frame: None,
            last_us: None,
            calm_until_us: 0,
            engaged: false,
            factor: 0.0,
            last_run_us: 0,
            rest_streak: 0,
            decision: None,
            bloom_mask_frame: None,
            bloom_warm: 0,
            bloom_aliased: false,
            backdrop_rest_frame: None,
            backdrop_picture: None,
        }
    }

    fn reset_ramp(&mut self) {
        self.engaged = false;
        self.factor = 0.0;
        self.rest_streak = 0;
    }

    /// Smoothly interpolates the target refresh period from `16.7 ms` (60 Hz) at `t = 0` to `50 ms` (20 Hz) at `t = 1`.
    fn period_us(factor: f32) -> u64 {
        let t = factor.clamp(0.0, 1.0);
        BASE_PERIOD_US + (((FAST_PERIOD_US - BASE_PERIOD_US) as f32) * t).round() as u64
    }

    /// Latches the per-frame decision once per `frame`.
    fn decide(&mut self, frame: u64, now_us: u64, speed_mps: f32, blocked: bool, history_ok: bool) -> Decision {
        if let Some(d) = self.decision {
            if frame == d.frame {
                return d;
            }
            if frame < d.frame {
                return Decision { frame, factor: 0.0, engaged: false, rest_post: false, rest_history: false };
            }
        }
        let prev_us = self.last_us.replace(now_us);
        let dt_us = prev_us.map_or(0, |last| now_us.saturating_sub(last));
        let paused = prev_us.is_none() || dt_us == 0 || dt_us >= PAUSE_US;
        let slow = dt_us > SLOW_US;

        if paused {
            self.calm_until_us = self.calm_until_us.max(now_us.saturating_add(CALM_US));
            self.bloom_warm = 0;
        }
        if blocked || paused || !speed_mps.is_finite() {
            self.reset_ramp();
            self.last_run_us = now_us;
            let d = Decision { frame, factor: 0.0, engaged: false, rest_post: false, rest_history: false };
            self.last_frame = Some(frame);
            self.decision = Some(d);
            return d;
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

        let calm = now_us < self.calm_until_us;
        let period = Self::period_us(self.factor);
        let rest_post = !calm
            && !slow
            && self.factor > 0.0
            && self.rest_streak < MAX_REST_STREAK
            && now_us.saturating_add(SOON_US) < self.last_run_us.saturating_add(period);
        if rest_post {
            self.rest_streak = self.rest_streak.saturating_add(1);
        } else {
            self.rest_streak = 0;
            self.last_run_us = now_us;
        }
        let rest_history = !calm && !slow && history_ok && self.factor >= HISTORY_THRESHOLD;

        let d = Decision { frame, factor: self.factor, engaged: self.engaged, rest_post, rest_history };
        self.last_frame = Some(frame);
        self.decision = Some(d);
        d
    }

    fn bloom_can_rest(&self) -> bool {
        !self.bloom_aliased && self.bloom_warm >= WARM_RUNS
    }

    fn note_bloom_run(&mut self, frame: u64, is_optical_mask: bool, all_non_aliased: bool) {
        if !all_non_aliased {
            self.bloom_aliased = true;
            self.bloom_warm = 0;
            return;
        }
        if is_optical_mask && !self.bloom_aliased {
            self.bloom_mask_frame = Some(frame);
            self.bloom_warm = self.bloom_warm.saturating_add(1);
        }
    }
}

static PACE: Mutex<Pace> = Mutex::new(Pace::new());
/// Published lock-free ramp factor (`f32::to_bits()`) for cheap scissor checks in `fixed_state`.
static FACTOR_BITS: AtomicU32 = AtomicU32::new(0);
/// One-time pre-warm flag for `estimate.rs::Passes` on the first `CS_Disocclusion` dispatch so zero PSOs are made mid-drive.
static HISTORY_WARMED: AtomicBool = AtomicBool::new(false);
/// Periodic log counters since the last line: `[frames, engaged, rested_frames, bloom_skipped, backdrop_skipped, history_skipped, peak_cm_s]`.
static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
static BLOOM_ALIASED_FLAG: AtomicBool = AtomicBool::new(false);

fn pace() -> MutexGuard<'static, Pace> {
    PACE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `post_at_speed` is asked for in this run (including while held off during `XIAOHU_NATIVE_PC_PARTS` turns so warm-up stays live).
#[inline]
pub(super) fn watches() -> bool {
    POST_AT_SPEED.is_asked_for()
}

/// Whether `estimate.rs::Passes` (containing `Part::Nothing`) should be pre-warmed once on the first `CS_Disocclusion` dispatch before driving.
#[inline]
pub(super) fn needs_history_warm() -> bool {
    watches() && !HISTORY_WARMED.swap(true, AcqRel)
}

/// Whether non-rested frames at speed should also scissor the radar backdrop blur to the radar corner (bit-identical under the radar).
#[inline]
pub(super) fn scissors_backdrop() -> bool {
    POST_AT_SPEED.on() && f32::from_bits(FACTOR_BITS.load(Relaxed)) > 0.0
}

fn decide_frame(frame: u64) -> Decision {
    let now_us = beats::now_us();
    let speed = samplers::camera_speed_mps();
    let blocked = !POST_AT_SPEED.on()
        || DISCARDS.on()
        || crate::script_watch::cutscene_plays()
        || crate::engine::is_looked_at_closely()
        || crate::engine::is_aiming();
    let history_ok = !history_rest::failed() && history_rest::may_rest_without_own_upscaler();
    let mut guard = pace();
    let is_new = guard.last_frame != Some(frame);
    let d = guard.decide(frame, now_us, speed, blocked, history_ok);
    drop(guard);
    if is_new {
        FACTOR_BITS.store(d.factor.to_bits(), Relaxed);
        STATS[0].fetch_add(1, Relaxed);
        if d.engaged {
            STATS[1].fetch_add(1, Relaxed);
        }
        if d.rest_post {
            STATS[2].fetch_add(1, Relaxed);
        }
        if speed.is_finite() && speed > 0.0 {
            STATS[6].fetch_max((speed * 100.0) as u64, Relaxed);
        }
    }
    d
}

/// Whether the DoF/haze disocclusion passes (`CS_ReconstructSurfaces` + `CS_Disocclusion`) rest at speed in `frame`.
#[inline]
pub(super) fn rests_history(frame: u64) -> bool {
    if !watches() {
        return false;
    }
    decide_frame(frame).rest_history
}

/// Records one `CS_Disocclusion` mask skipped by `post_at_speed` (when `HISTORY_REST` itself is off).
#[inline]
pub(super) fn counted_history() {
    STATS[5].fetch_add(1, Relaxed);
}

impl Recorder {
    /// Checks whether all UAV textures bound to a bloom compute dispatch are present and non-aliased.
    ///
    /// # Safety
    /// Behind `arguments` and barriers in `Recorder::dispatch`.
    unsafe fn bloom_uavs_non_aliased(&mut self, pipe: Pipe, plan: &Plan) -> bool {
        let mut found = 0u32;
        for (_, v) in plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views) {
            // SAFETY: caller's contract.
            let Some(tex) = (unsafe { self.picture_said(pipe, (v.slot, v.entry)) }) else { continue };
            if tex.alias_slot.is_some() {
                return false;
            }
            found += 1;
        }
        for &(slot, entry) in &plan.slot_entries {
            // SAFETY: caller's contract.
            let is_uav = matches!(unsafe { self.says(pipe, slot, entry) }, Some(Says::Unordered { .. } | Says::Placed { unordered: true, .. }));
            if !is_uav {
                continue;
            }
            // SAFETY: caller's contract.
            let Some(tex) = (unsafe { self.picture_said(pipe, (slot, entry)) }) else { continue };
            if tex.alias_slot.is_some() {
                return false;
            }
            found += 1;
        }
        found > 0
    }

    /// Whether a phase-15 bloom compute dispatch rests at speed.
    /// Leaves pre-optical-mask `CS_BloomDownsampleKaris` (used by exposure metering) untouched.
    ///
    /// # Safety
    /// Behind `arguments` and `tracker.emit_said(&list)` in `Recorder::dispatch`.
    pub(super) unsafe fn post_at_speed_compute_rests(&mut self, pipe: Pipe, plan: &Plan, title: &str) -> bool {
        if crate::engine::order::phase() != Some(PHASE) {
            return false;
        }
        let Some(cs) = self.hashes()[0] else { return false };
        let is_optical_mask = cs == OPTICAL_MASK;
        if !is_optical_mask && super::purpose::compute_pass(title, Some(PHASE)) != "bloom" {
            return false;
        }
        let frame = self.shared().space.frames();
        let d = decide_frame(frame);
        // SAFETY: caller's contract.
        let non_aliased = unsafe { self.bloom_uavs_non_aliased(pipe, plan) };
        let mut guard = pace();
        if !is_optical_mask && guard.bloom_mask_frame != Some(frame) {
            // Pre-optical-mask Karis downsample belongs to exposure metering, never rested here.
            return false;
        }
        if !non_aliased {
            guard.note_bloom_run(frame, is_optical_mask, false);
            BLOOM_ALIASED_FLAG.store(true, Relaxed);
            return false;
        }
        if d.rest_post && guard.bloom_can_rest() {
            if is_optical_mask {
                guard.bloom_mask_frame = Some(frame);
            }
            STATS[3].fetch_add(1, Relaxed);
            return true;
        }
        guard.note_bloom_run(frame, is_optical_mask, true);
        false
    }

    /// Whether a phase-15 radar-backdrop blur draw (`PS_PassthroughCopy`, `PS_GaussianPyramidAnalysis`, `PS_GaussianPyramidSynthesis`) rests at speed.
    /// Only skips when `render/backdrop.rs` confirms the radar is alone in its corner and the target is non-aliased; menu blurs stay untouched.
    pub(super) fn post_at_speed_draw_rests(&self) -> bool {
        if crate::engine::order::phase() != Some(PHASE) {
            return false;
        }
        let Some(step) = self.hashes()[2].and_then(backdrop::step_of) else { return false };
        let Some(t) = self.bound_colour() else { return false };
        if t.alias_slot.is_some() || DISCARDS.on() {
            return false;
        }
        let frame = self.shared().space.frames();
        let d = decide_frame(frame);
        let size = [t.title.width as u32, t.title.height];
        let radar_copy = step == BackdropStep::Copies && d.rest_post && backdrop::is_radar_only_copy(t.id, size, frame);
        let mut guard = pace();
        match step {
            BackdropStep::Copies => {
                guard.backdrop_rest_frame = None;
                guard.backdrop_picture = None;
                if radar_copy {
                    guard.backdrop_rest_frame = Some(frame);
                    guard.backdrop_picture = Some(t.id);
                    STATS[4].fetch_add(1, Relaxed);
                    true
                } else {
                    false
                }
            }
            BackdropStep::Down | BackdropStep::Up => {
                if guard.backdrop_rest_frame != Some(frame) {
                    return false;
                }
                if step == BackdropStep::Up && guard.backdrop_picture == Some(t.id) {
                    guard.backdrop_rest_frame = None;
                    guard.backdrop_picture = None;
                }
                STATS[4].fetch_add(1, Relaxed);
                true
            }
        }
    }
}

/// For the periodic log (`render/hooks.rs::others_lines`).
pub(super) fn line() -> Option<String> {
    if !POST_AT_SPEED.is_in_place() {
        return None;
    }
    let [frames, engaged, rested, bloom, backdrop, history, peak_cm_s] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    said(
        [frames, engaged, rested, bloom, backdrop, history, peak_cm_s],
        POST_AT_SPEED.on(),
        f32::from_bits(FACTOR_BITS.load(Relaxed)),
        BLOOM_ALIASED_FLAG.load(Relaxed),
    )
}

fn said([frames, engaged, rested, bloom, backdrop, history, peak_cm_s]: [u64; 7], on: bool, factor: f32, aliased: bool) -> Option<String> {
    (frames > 0).then(|| {
        let state = if !on { "held off" } else if factor > 0.0 { "active" } else { "idle" };
        let alias_note = if aliased { "; bloom guard: aliased target seen, bloom kept full-rate" } else { "" };
        format!(
            "post effects at speed: {state} (factor {factor:.2}, peak {:.1} m/s); {engaged}/{frames} frames >12 m/s, {rested} rested \
             ({bloom} bloom dispatches, {backdrop} radar-backdrop draws, {history} disocclusion frames left out{alias_note}; XIAOHU_NATIVE_PC_POST_AT_SPEED=0: not)",
            peak_cm_s as f32 / 100.0
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_75_US: u64 = 13_333;

    fn warm_bloom(pace: &mut Pace) {
        pace.note_bloom_run(1, true, true);
        pace.note_bloom_run(2, true, true);
        assert!(pace.bloom_can_rest());
    }

    #[test]
    fn hysteresis_engages_above_12_and_disengages_below_8_softly() {
        let mut p = Pace::new();
        let mut now = 5_000_000u64;
        let mut frame = 1u64;
        // First frame arms calm window; advance past CALM_US while standing.
        p.decide(frame, now, 0.0, false, true);
        for _ in 0..130 {
            frame += 1;
            now += FRAME_75_US;
            let d = p.decide(frame, now, 11.5, false, true);
            assert!(!d.engaged && d.factor == 0.0 && !d.rest_post && !d.rest_history, "11.5 m/s stays idle");
        }
        // Cross 12 m/s: ramps smoothly over 0.50 s, never jumps to 1.0 in one frame.
        frame += 1;
        now += FRAME_75_US;
        let first = p.decide(frame, now, 15.0, false, true);
        assert!(first.engaged && first.factor > 0.0 && first.factor < 0.1 && !first.rest_history);
        for _ in 0..45 {
            frame += 1;
            now += FRAME_75_US;
            p.decide(frame, now, 25.0, false, true);
        }
        let full = p.decide(frame, now, 25.0, false, true);
        assert!(full.engaged && (full.factor - 1.0).abs() < 1e-4 && full.rest_history);
        // Slow to 9 m/s: stays engaged inside [8, 12] hysteresis band.
        frame += 1;
        now += FRAME_75_US;
        assert!(p.decide(frame, now, 9.0, false, true).engaged);
        // Drop to 7.5 m/s: disengages and ramps out smoothly over ~0.35 s.
        frame += 1;
        now += FRAME_75_US;
        let leaving = p.decide(frame, now, 7.5, false, true);
        assert!(!leaving.engaged && leaving.factor > 0.9 && leaving.factor < 1.0);
        for _ in 0..30 {
            frame += 1;
            now += FRAME_75_US;
            p.decide(frame, now, 7.5, false, true);
        }
        let slow = p.decide(frame, now, 7.5, false, true);
        assert!(!slow.engaged && slow.factor == 0.0 && !slow.rest_post && !slow.rest_history);
    }

    #[test]
    fn crash_stop_and_guards_clear_rests_promptly() {
        let mut p = Pace::new();
        let mut now = 5_000_000u64;
        let mut frame = 1u64;
        p.decide(frame, now, 0.0, false, true);
        for _ in 0..170 {
            frame += 1;
            now += FRAME_75_US;
            p.decide(frame, now, 25.0, false, true);
        }
        assert!(p.factor > 0.99);
        // Crash stop (< 1.5 m/s) ramps out in <= 0.10 s (8 frames at 75 fps).
        for _ in 0..9 {
            frame += 1;
            now += FRAME_75_US;
            p.decide(frame, now, 0.0, false, true);
        }
        assert_eq!(p.factor, 0.0);
        // Re-engage, then verify blocked (Photo Mode / cutscene / aiming / held) resets immediately.
        for _ in 0..50 {
            frame += 1;
            now += FRAME_75_US;
            p.decide(frame, now, 25.0, false, true);
        }
        assert!(p.factor > 0.99);
        frame += 1;
        now += FRAME_75_US;
        let guarded = p.decide(frame, now, 25.0, true, true);
        assert_eq!((guarded.factor, guarded.engaged, guarded.rest_post, guarded.rest_history), (0.0, false, false, false));
    }

    #[test]
    fn cadence_stretches_to_twenty_hz_and_caps_rest_streak_at_two() {
        assert_eq!((Pace::period_us(0.0), Pace::period_us(0.5), Pace::period_us(1.0)), (BASE_PERIOD_US, 33_334, FAST_PERIOD_US));
        let mut p = Pace::new();
        let mut now = 5_000_000u64;
        let mut frame = 1u64;
        p.decide(frame, now, 0.0, false, true);
        for _ in 0..170 {
            frame += 1;
            now += FRAME_75_US;
            p.decide(frame, now, 25.0, false, true);
        }
        let mut rested = 0u32;
        let mut streak = 0u32;
        let mut max_streak = 0u32;
        for _ in 0..60 {
            frame += 1;
            now += FRAME_75_US;
            let d = p.decide(frame, now, 25.0, false, true);
            if d.rest_post {
                rested += 1;
                streak += 1;
                max_streak = max_streak.max(streak);
            } else {
                streak = 0;
            }
        }
        assert!(max_streak <= MAX_REST_STREAK, "streak {max_streak}");
        // At 75 fps with 50 ms target and max streak 2, ~2 of every 3 frames rest (40/60).
        assert!((36..=42).contains(&rested), "rested {rested} of 60");
    }

    #[test]
    fn bloom_requires_warm_non_aliased_runs_and_stops_on_aliasing() {
        let mut p = Pace::new();
        assert!(!p.bloom_can_rest());
        p.note_bloom_run(1, true, true);
        assert!(!p.bloom_can_rest(), "one warm run is not enough for 2-slot ping-pong");
        p.note_bloom_run(2, true, true);
        assert!(p.bloom_can_rest());
        // Any aliased UAV latches bloom_aliased and keeps bloom full-rate.
        p.note_bloom_run(3, false, false);
        assert!(!p.bloom_can_rest());
        p.note_bloom_run(4, true, true);
        p.note_bloom_run(5, true, true);
        assert!(!p.bloom_can_rest(), "aliased latch stays sticky");
    }

    #[test]
    fn same_frame_decision_is_latched_and_log_line_formats_counts() {
        let mut p = Pace::new();
        warm_bloom(&mut p);
        let a = p.decide(10, 5_000_000, 20.0, false, true);
        let b = p.decide(10, 5_001_000, 0.0, true, false);
        assert_eq!(a, b);
        assert_eq!(said([0; 7], true, 0.0, false), None);
        let line = said([300, 240, 160, 960, 1760, 230, 2540], true, 1.0, false).unwrap();
        assert!(line.contains("active (factor 1.00, peak 25.4 m/s); 240/300 frames >12 m/s, 160 rested (960 bloom dispatches, 1760 radar-backdrop draws, 230 disocclusion frames left out;"), "{line}");
    }
}
