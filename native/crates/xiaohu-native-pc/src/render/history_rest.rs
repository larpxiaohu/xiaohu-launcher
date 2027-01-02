//! The engine's own smoothing over time goes without its search for what was hidden a frame ago, where DLSS or FSR makes the picture
//! (`XIAOHU_NATIVE_PC_HISTORY_REST=1`; on by itself on RTX via `SAVINGS`, with rays and without).
//!
//! With an upscaler the engine leaves out its own smoothing of the picture, but it goes on making a smoothed picture of half the drawn width and height
//! (`CS_SceneColorTemporalResolveDualOutputDOFAware`): that is what the haze spreads light from and what things out of focus are blurred from. For that alone two
//! programs run over every drawn point: [`DEPTHS`] moves this frame's depth to where it was, [`MASK`] compares it with the last frame's and says how much of
//! each point was hidden then (0: nothing). In 131 whole frames that were written down (streets by day and night, rooms, a tunnel, a boat; with rays, without, with
//! Ray Reconstruction) nobody else read what they write.
//!
//! Here neither runs, and the mask says nought everywhere: nothing was hidden. Where nothing moves it says that anyway. Else the smoothing keeps more of the frame
//! before at the edges of what moves (0.95 and not a quarter), but still holds it within what the points around have now, as it does with every point. So at
//! the most the blur behind something that moves is a few frames late there. On startup and after any camera cut, teleport, FOV jump, pause or frame gap, full
//! disocclusion runs for [`WAKE_FRAMES`] frames so old history behind a jump is flushed cleanly.
//!
//! The nought is written in every rested frame by hardware `ClearUnorderedAccessViewFloat` (`Recorder::was_hidden_nowhere`, `estimate.rs`, falling back to
//! `Part::Nothing` only if the slot has no plain-heap copy): so it holds for a texture made anew or aliased, and compiles zero PSOs when rays are on.
use std::sync::{Mutex, PoisonError};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};

use super::upscaler;
use crate::engine::parts::HISTORY_REST;

/// `CS_ReconstructSurfaces`.
const DEPTHS: u64 = 0x11bb_ed94_ee7a_3243;
/// `CS_Disocclusion`.
const MASK: u64 = 0x488b_12f5_81b3_7bfc;
/// Where [`MASK`] has the picture it writes its answer to (the other it writes, 6, is for itself in the next frame), and that one's format: a byte a point.
pub(super) const ANSWER: (u8, u32) = (1, 7);
pub(super) const ANSWERS_FORMAT: u32 = 61;

/// Frame gap treated as a pause or load (microseconds).
const PAUSE_US: u64 = 100_000;
/// Camera jump thresholds per frame: teleport (>10 m), cut (>12 deg), FOV snap (>2 deg).
const TELEPORT_M2: f32 = 100.0;
const CUT_COS: f32 = 0.9781476;
const FOV_JUMP_DEG: f32 = 2.0;
/// Consecutive frames that run full disocclusion on startup and after any cut, teleport, pause or frame gap.
const WAKE_FRAMES: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Depths,
    Mask,
}

#[derive(Clone, Copy, Debug)]
struct Camera {
    back: [f32; 3],
    place: [f32; 3],
    fov: f32,
}

fn jumped(was: Camera, is: Camera) -> bool {
    let dx = is.place[0] - was.place[0];
    let dy = is.place[1] - was.place[1];
    let dz = is.place[2] - was.place[2];
    if !dx.is_finite() || !dy.is_finite() || !dz.is_finite() || dx * dx + dy * dy + dz * dz > TELEPORT_M2 {
        return true;
    }
    if !(is.fov - was.fov).is_finite() || (is.fov - was.fov).abs() > FOV_JUMP_DEG {
        return true;
    }
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    // (The title's own vector is one long only nearly.)
    let cos = dot(was.back, is.back) / (dot(was.back, was.back) * dot(is.back, is.back)).sqrt();
    !cos.is_finite() || cos < CUT_COS
}

/// Per-frame latch and cut/pause wake guard so [`Step::Depths`] and [`Step::Mask`] always agree within a frame.
struct Guard {
    frame: Option<u64>,
    rests: bool,
    wake_left: u32,
    last_us: Option<u64>,
    last_camera: Option<Camera>,
}

impl Guard {
    const fn new() -> Guard {
        Guard { frame: None, rests: false, wake_left: WAKE_FRAMES, last_us: None, last_camera: None }
    }

    /// Returns `(may_rest, newly_woken)` latched once per `frame`.
    fn may_rest(&mut self, frame: u64, now_us: u64, camera: Option<Camera>, allowed: bool) -> (bool, bool) {
        if let Some(cur) = self.frame {
            if frame == cur {
                return (self.rests, false);
            }
            if frame < cur {
                return (false, false);
            }
        }
        let gap_frames = self.frame.is_some_and(|last| frame > last + 1);
        let paused = self.last_us.replace(now_us).is_some_and(|last| now_us.saturating_sub(last) >= PAUSE_US);
        let cut = match (self.last_camera, camera) {
            (Some(was), Some(is)) => jumped(was, is),
            _ => false,
        };
        if camera.is_some() {
            self.last_camera = camera;
        }
        self.frame = Some(frame);
        // (Without a camera to tell a cut by nothing rests.)
        if !allowed || camera.is_none() {
            self.wake_left = WAKE_FRAMES;
            self.rests = false;
            return (false, false);
        }
        if gap_frames || paused || cut {
            self.wake_left = WAKE_FRAMES;
        }
        if self.wake_left > 0 {
            self.wake_left -= 1;
            self.rests = false;
            (false, true)
        } else {
            self.rests = true;
            (true, false)
        }
    }
}

static GUARD: Mutex<Guard> = Mutex::new(Guard::new());

/// Masks that were nought since the last line, those woken for startup/cuts/pauses, and those whose picture was not found (the engine's program ran).
static NOUGHT: AtomicU64 = AtomicU64::new(0);
static WOKEN: AtomicU64 = AtomicU64::new(0);
static MISSED: AtomicU64 = AtomicU64::new(0);
/// Once a mask picture is missed, stop skipping `CS_ReconstructSurfaces` so `CS_Disocclusion` never runs on empty depths.
static FAILED: AtomicBool = AtomicBool::new(false);

/// Which of the two a program of compute is.
#[inline]
pub(super) fn of(hash: u64) -> Option<Step> {
    match hash {
        DEPTHS => Some(Step::Depths),
        MASK => Some(Step::Mask),
        _ => None,
    }
}

/// Whether the mask texture was ever missed in this run (disables skipping `CS_ReconstructSurfaces` for all callers).
#[inline]
pub(super) fn failed() -> bool {
    FAILED.load(Acquire)
}

/// Whether the current upscaler and cutscene state allow resting the DoF/haze disocclusion passes.
#[inline]
pub(super) fn may_rest_without_own_upscaler() -> bool {
    !upscaler::will_be_own() && !crate::script_watch::cutscene_plays()
}

/// Whether they rest in `frame`. Latched once per frame so `CS_ReconstructSurfaces` and `CS_Disocclusion` never split within a frame,
/// and wakes for [`WAKE_FRAMES`] frames on startup and after any camera cut, teleport, FOV jump, pause or frame gap.
pub(super) fn rests_in(frame: u64) -> bool {
    if FAILED.load(Acquire) || !HISTORY_REST.is_asked_for() {
        return false;
    }
    let allowed = chosen(
        || HISTORY_REST.on(),
        upscaler::will_be_own,
        crate::script_watch::cutscene_plays,
        crate::engine::effects::focus_is_off,
        crate::engine::is_aiming,
        crate::engine::is_looked_at_closely,
    );
    let now_us = crate::engine::beats::now_us();
    let camera = crate::engine::camera_place::stance_now().map(|(back, place, fov)| Camera { back, place, fov });
    let (rests, woken) = GUARD.lock().unwrap_or_else(PoisonError::into_inner).may_rest(frame, now_us, camera, allowed);
    if woken {
        WOKEN.fetch_add(1, Relaxed);
    }
    rests
}

/// `own`: the engine makes the picture itself, and its smoothing of the whole picture may want the mask. When depth of field is enabled, during cutscenes,
/// while aiming, or in close views / Photo Mode, keep the real disocclusion search.
fn chosen(
    wanted: impl FnOnce() -> bool,
    own: impl FnOnce() -> bool,
    cutscene: impl FnOnce() -> bool,
    focus_off: impl FnOnce() -> bool,
    aiming: impl FnOnce() -> bool,
    close: impl FnOnce() -> bool,
) -> bool {
    wanted() && !own() && !cutscene() && focus_off() && !aiming() && !close()
}

/// The mask's picture was there to be made nought, or not.
pub(super) fn counts(there: bool) {
    if !there {
        FAILED.store(true, Release);
    }
    let of = if there { &NOUGHT } else { &MISSED };
    of.fetch_add(1, Relaxed);
}

/// For the log: since the last time.
pub(super) fn line() -> Option<String> {
    said(NOUGHT.swap(0, Relaxed), MISSED.swap(0, Relaxed), WOKEN.swap(0, Relaxed))
}

fn said(nought: u64, missed: u64, woken: u64) -> Option<String> {
    (nought + missed + woken > 0).then(|| {
        format!(
            "the engine's smoothing for haze and blur: {nought} frames without the search for what was hidden before, {woken} woken (start, cut or pause), {missed} in which its picture was not found (XIAOHU_NATIVE_PC_HISTORY_REST=0: always with it)"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_75: u64 = 13_333;
    const STILL: Camera = Camera { back: [0.0, 0.0, 1.0], place: [10.0, 20.0, 2.0], fov: 60.0 };

    #[test]
    fn only_the_two_programs_are_meant() {
        assert_eq!(of(0x11bb_ed94_ee7a_3243), Some(Step::Depths));
        assert_eq!(of(0x488b_12f5_81b3_7bfc), Some(Step::Mask));
        // The smoothing itself, the enlarged depth, and a program nobody knows.
        for other in [0xc89f_7bd3_8af4_f529, 0x53bf_43a0_abcc_da0e, 0] {
            assert_eq!(of(other), None, "{other:x}");
        }
    }

    #[test]
    fn they_rest_only_where_another_makes_the_picture_and_no_film_or_close_view_plays() {
        assert!(chosen(|| true, || false, || false, || true, || false, || false));
        assert!(!chosen(|| true, || true, || false, || true, || false, || false), "the engine's own upscaler");
        assert!(!chosen(|| true, || false, || true, || true, || false, || false), "a cutscene");
        assert!(!chosen(|| true, || false, || false, || false, || false, || false), "depth of field enabled");
        assert!(!chosen(|| true, || false, || false, || true, || true, || false), "aiming");
        assert!(!chosen(|| true, || false, || false, || true, || false, || true), "close view / scope / photo mode");
        assert!(!chosen(
            || false,
            || unreachable!("off costs no more than the question"),
            || unreachable!(),
            || unreachable!(),
            || unreachable!(),
            || unreachable!(),
        ));
    }

    #[test]
    fn guard_wakes_on_startup_cuts_teleports_pauses_and_latches_per_frame() {
        let mut g = Guard::new();
        let mut now = 1_000_000u64;
        // First WAKE_FRAMES frames run full disocclusion; second call in same frame is latched and never double-counts woken.
        assert_eq!(g.may_rest(1, now, Some(STILL), true), (false, true));
        assert_eq!(g.may_rest(1, now, Some(STILL), true), (false, false));
        now += FRAME_75;
        assert_eq!(g.may_rest(2, now, Some(STILL), true), (false, true));
        // Steady and 25 m/s driving (0.33 m/frame) rest every frame; per-frame latch ignores mid-frame flip.
        now += FRAME_75;
        let driving = Camera { place: [10.33, 20.0, 2.0], ..STILL };
        assert_eq!(g.may_rest(3, now, Some(driving), true), (true, false));
        assert_eq!(g.may_rest(3, now, Some(driving), false), (true, false), "latched for the frame");
        // Teleport (>10 m) wakes for WAKE_FRAMES frames, then rests again.
        now += FRAME_75;
        let far = Camera { place: [30.0, 20.0, 2.0], ..driving };
        assert_eq!(g.may_rest(4, now, Some(far), true), (false, true));
        now += FRAME_75;
        assert_eq!(g.may_rest(5, now, Some(far), true), (false, true));
        now += FRAME_75;
        assert_eq!(g.may_rest(6, now, Some(far), true), (true, false));
        // Camera cut (>12 deg) wakes for WAKE_FRAMES frames.
        now += FRAME_75;
        let rad = 20.0f32.to_radians();
        let cut = Camera { back: [rad.sin(), 0.0, rad.cos()], ..far };
        assert_eq!(g.may_rest(7, now, Some(cut), true), (false, true));
        now += FRAME_75;
        assert_eq!(g.may_rest(8, now, Some(cut), true), (false, true));
        now += FRAME_75;
        assert_eq!(g.may_rest(9, now, Some(cut), true), (true, false));
        // Pause (>=100 ms) wakes for WAKE_FRAMES frames.
        now += PAUSE_US;
        assert_eq!(g.may_rest(10, now, Some(cut), true), (false, true));
        now += FRAME_75;
        assert_eq!(g.may_rest(11, now, Some(cut), true), (false, true));
        now += FRAME_75;
        assert_eq!(g.may_rest(12, now, Some(cut), true), (true, false));
        // Disallowed (cutscene / close view) stops resting and re-arms WAKE_FRAMES on return.
        now += FRAME_75;
        assert_eq!(g.may_rest(13, now, Some(cut), false), (false, false));
        now += FRAME_75;
        assert_eq!(g.may_rest(14, now, Some(cut), true), (false, true));
        now += FRAME_75;
        assert_eq!(g.may_rest(15, now, Some(cut), true), (false, true));
        now += FRAME_75;
        assert_eq!(g.may_rest(16, now, Some(cut), true), (true, false));
    }

    #[test]
    fn the_line_comes_only_if_there_is_something_to_say() {
        assert_eq!(said(0, 0, 0), None);
        let s = said(300, 0, 2).unwrap();
        assert!(s.contains("300 frames without") && s.contains("2 woken"), "{s}");
        assert!(said(0, 2, 0).unwrap().contains("2 in which its picture was not found"));
    }
}
