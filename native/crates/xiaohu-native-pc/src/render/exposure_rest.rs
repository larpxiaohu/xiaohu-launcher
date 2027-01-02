//! Auto-exposure metering and local-exposure bilateral grid rest in two of every four frames (`XIAOHU_NATIVE_PC_EXPOSURE_REST=1`; off by default).
//!
//! In phase 15 (`scene, post effects`) — plus the albedo-free luminance downsample just ahead of it — the engine runs eleven passes to measure scene
//! luminance, build the exposure histogram and bake auto-grade inputs (`tex402`, `tex405`, `tex407`, buffer `0x15e99ff70`), followed later in the same phase
//! by six passes that build and blur the 64x64-pixel local-exposure bilateral grid (`tex443`, `tex444`). All five persistent texture outputs and the
//! histogram summary buffer live in non-aliased persistent memory; `PS_Composite` indexes `tex443` using the `(log_min, log_max)` bounds written to `tex402`.
//!
//! Resting both sub-graphs on the exact same frames keeps `tex402` and `tex443` mutually consistent while leaving bloom (`CS_BloomDownsampleKarisWithOpticalMask`
//! and all subsequent bloom mips), temporal exposure smoothing (`PS_CalculateExposure`), tone mapping and interface running at full frame rate every frame.
//!
//! **Cadence (2-on / 2-off).** Every run window lasts at least [`RUN_STREAK`] consecutive frames so any two-slot ping-pong target (`tex407`/`tex546`) refreshes
//! both sides before a rest, and every rest window lasts at most [`REST_STREAK`] consecutive frames (50 % of steady frames rested; at 75 fps, max age 26 ms).
//!
//! **When not.** Nothing rests while held off, during cutscenes or close-looks, when `DISCARDS` is on, under ~40 fps, during fast camera pans (>4 deg/frame),
//! for [`CALM_US`] behind a cut, teleport, FOV snap, clock jump, lightning, room change, pause or target change, before [`SAME_FOR`] consecutive steady frames,
//! or if any persistent target is aliased or written externally (`Tex::times_written`). The engine's barriers stay intact so readers wait as ever.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use super::engine::Pipe;
use super::plan::Plan;
use super::recorder::Recorder;
use super::textures::Tex;
use crate::engine::beats;
use crate::engine::parts::{DISCARDS, EXPOSURE_REST};

/// Phase 15 (`scene, post effects`).
const PHASE: u32 = 15;

// Graphics pixel shaders (unique hashes in `program-names.txt`).
/// `PS_AlbedoFreeLuminanceSourceDownsample` (runs in the list just before phase 15, writes scratch `tex300`).
const ALBEDO_FREE_LUMA: u64 = 0x6800_ca45_31a4_15e8;
/// `PS_LuminanceSourceDownsample` (writes scratch `tex391`).
const LUMA_SOURCE: u64 = 0xf51f_7e1b_e64e_6e9e;
/// `PS_LuminanceSourceDownsampleMRT` (writes scratch `tex392`, `tex394`).
const LUMA_SOURCE_MRT: u64 = 0x914a_3a6c_07cf_c8e3;
/// `PS_ComputeBilateralGridBaseLogLuminance` (writes persistent `tex444`).
const BILATERAL_BASE: u64 = 0x0880_13d3_dd53_cab2;
/// `PS_GaussianSeparableHorizontal` (writes bilateral scratch `tex445`; guarded by learned scratch target ID).
const GAUSS_H: u64 = 0xa5a7_9f92_5460_d149;
/// `PS_GaussianSeparableVertical` (writes persistent `tex444`; guarded by learned `BaseLuma` target ID).
const GAUSS_V: u64 = 0xb084_b0f9_4910_ed53;

// Compute shaders (all variants from `program-names.txt`).
/// `CS_BloomDownsampleKarisWithOpticalMask`: ALWAYS runs; teaches us `tex390` and marks the boundary before bloom mips.
const OPTICAL_MASK: u64 = 0x84ca_b312_955c_0693;
/// `CS_BloomDownsampleKaris`: rested ONLY before `OPTICAL_MASK` in the same frame AND when writing `optical_mask_target`.
const KARIS_DOWNSAMPLE: u64 = 0x93cb_d0fb_e56c_13e3;
/// `CS_1813527e` (exposure min/max/range reduction; 1x1x1 pass writes persistent `tex402`).
const REDUCE_RANGE: [u64; 5] = [
    0x5e43_6c09_d90e_d218,
    0x4e18_7898_d259_3340,
    0xfc37_7576_bf88_0c30,
    0x9229_8455_bb30_ed0e,
    0xd63e_5ba9_8c00_e16c,
];
/// `CS_67751aee` (clears exposure histogram scratch buffers).
const CLEAR_HIST: u64 = 0xd511_f57a_b09c_0a90;
/// `CS_208f4a8f` (builds exposure histogram buffers).
const BUILD_HIST: [u64; 2] = [0x214c_ae4f_6e1e_f745, 0xbf7d_40e7_0aec_fd3f];
/// `CS_b3fd0161` (solves histogram into persistent `tex405` and summary buffer `0x15e99ff70`).
const SOLVE_EXPOSURE: [u64; 2] = [0xe622_b718_b6d9_b057, 0x647d_1f74_5d5a_8a3a];
/// `CS_76a3ce48` (auto-grade reduction; 1x1x1 pass writes persistent `tex407`, or its ping-pong partner `tex546`).
const AUTO_GRADE: [u64; 2] = [0x23d5_07cb_b6a2_2e86, 0xb009_5eb5_0222_e808];
/// `CS_ComputeLuminanceBilateralGrid` (writes persistent 3D grid `tex443`).
const BILATERAL_GRID: u64 = 0xfd46_5200_3220_8bed;

/// Consecutive steady frames required before the first rest (and after any change).
const SAME_FOR: u32 = 16;
/// Minimum consecutive run frames before resting (2 guarantees both sides of any 2-slot ping-pong refresh).
const RUN_STREAK: u32 = 2;
/// Maximum consecutive rested frames (2-on / 2-off = 50 % rested).
const REST_STREAK: u32 = 2;
/// Calm window behind a cut, teleport, FOV snap, jump, pause or target change (microseconds).
const CALM_US: u64 = 1_500_000;
/// Frame gap treated as a pause or load (microseconds).
const PAUSE_US: u64 = 100_000;
/// Frame time above which nothing rests (~39.2 fps, microseconds).
const SLOW_US: u64 = 25_500;
/// Camera movement thresholds per frame: teleport (>4 m), cut (>12 deg), fast pan (>4 deg), FOV snap (>2 deg).
const TELEPORT_M2: f32 = 16.0;
const CUT_COS: f32 = 0.9781476;
const PAN_COS: f32 = 0.99756405;
const FOV_JUMP_DEG: f32 = 2.0;

/// Persistent output textures that must stay non-aliased and unwritten by anyone else across rested frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Range = 0,
    TargetLuma = 1,
    Grade = 2,
    Grid = 3,
    BaseLuma = 4,
}
const SLOTS: usize = 5;
const REQUIRED_MASK: u8 = (1 << SLOTS) - 1;

/// Why a frame ran or rested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    Due = 0,
    Held = 1,
    Calm = 2,
    Pan = 3,
    Slow = 4,
    Soon = 5,
    Rests = 6,
}
const WHYS: usize = Why::Rests as usize + 1;

/// Camera snapshot for cut/teleport/pan detection even when `probe_rest` is not installed.
#[derive(Clone, Copy, Debug)]
struct Camera {
    back: [f32; 3],
    place: [f32; 3],
    fov: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Calm,
    Pan,
    Cut,
}

fn motion(was: Camera, is: Camera) -> Motion {
    let dx = is.place[0] - was.place[0];
    let dy = is.place[1] - was.place[1];
    let dz = is.place[2] - was.place[2];
    if dx * dx + dy * dy + dz * dz > TELEPORT_M2 || (is.fov - was.fov).abs() > FOV_JUMP_DEG {
        return Motion::Cut;
    }
    let dot = was.back[0] * is.back[0] + was.back[1] * is.back[1] + was.back[2] * is.back[2];
    if !dot.is_finite() || dot < CUT_COS {
        Motion::Cut
    } else if dot < PAN_COS {
        Motion::Pan
    } else {
        Motion::Calm
    }
}

/// Pure cadence and guard state machine (tested without D3D12 resources).
struct Pace {
    frame: Option<u64>,
    why: Why,
    seen_mask: u8,
    same: u32,
    run_streak: u32,
    rest_streak: u32,
    last_us: Option<u64>,
    calm_until_us: u64,
    last_camera: Option<Camera>,
    optical_mask_frame: Option<u64>,
    optical_mask_target: Option<u32>,
    luma_target: Option<(u32, u64, u32)>,
    base_luma_frame: Option<u64>,
    bilateral_scratch: Option<u32>,
}

impl Pace {
    const fn new() -> Pace {
        Pace {
            frame: None,
            why: Why::Soon,
            seen_mask: 0,
            same: 0,
            run_streak: 0,
            rest_streak: 0,
            last_us: None,
            calm_until_us: 0,
            last_camera: None,
            optical_mask_frame: None,
            optical_mask_target: None,
            luma_target: None,
            base_luma_frame: None,
            bilateral_scratch: None,
        }
    }

    fn clear_targets(&mut self, now_us: u64) {
        self.same = 0;
        self.rest_streak = 0;
        self.optical_mask_target = None;
        self.luma_target = None;
        self.bilateral_scratch = None;
        self.calm_until_us = self.calm_until_us.max(now_us.saturating_add(CALM_US));
    }

    /// Settles whether `frame` rests or runs on the first sub-graph pass of that frame.
    fn begins(
        &mut self,
        frame: u64,
        now_us: u64,
        jumped_us: u64,
        camera: Option<Camera>,
        held: bool,
        targets_intact: bool,
    ) -> Why {
        if let Some(cur) = self.frame {
            if frame == cur {
                return self.why;
            }
            if frame < cur {
                return Why::Soon;
            }
        }
        let consecutive = self.frame.is_some_and(|last| frame == last + 1);
        let prev_complete = consecutive
            && self.seen_mask == REQUIRED_MASK
            && self.optical_mask_target.is_some()
            && self.bilateral_scratch.is_some()
            && targets_intact;
        let took_us = self.last_us.replace(now_us).map(|last| now_us.saturating_sub(last));
        let paused = took_us.is_some_and(|t| t >= PAUSE_US);
        let slow = took_us.is_some_and(|t| t > SLOW_US);
        let cam_motion = match (self.last_camera, camera) {
            (Some(was), Some(is)) => motion(was, is),
            _ => Motion::Calm,
        };
        if camera.is_some() {
            self.last_camera = camera;
        }
        self.frame = Some(frame);
        self.seen_mask = 0;

        if !prev_complete {
            self.same = 0;
        } else {
            self.same = self.same.saturating_add(1);
        }
        if !targets_intact || paused || cam_motion == Motion::Cut {
            self.calm_until_us = self.calm_until_us.max(now_us.saturating_add(CALM_US));
        }
        if jumped_us != 0 {
            self.calm_until_us = self.calm_until_us.max(jumped_us.saturating_add(CALM_US));
        }

        let turn_to_rest =
            (self.rest_streak > 0 && self.rest_streak < REST_STREAK) || (self.rest_streak == 0 && self.run_streak >= RUN_STREAK);
        self.why = if held {
            Why::Held
        } else if now_us < self.calm_until_us {
            Why::Calm
        } else if cam_motion == Motion::Pan {
            Why::Pan
        } else if slow {
            Why::Slow
        } else if self.same < SAME_FOR {
            Why::Soon
        } else if turn_to_rest {
            Why::Rests
        } else {
            Why::Due
        };

        if self.why == Why::Rests {
            self.rest_streak = self.rest_streak.saturating_add(1);
            self.run_streak = 0;
        } else {
            self.rest_streak = 0;
            self.run_streak = self.run_streak.saturating_add(1);
        }
        self.why
    }

    fn note_optical_mask(&mut self, frame: u64, target_id: Option<u32>, now_us: u64) {
        self.optical_mask_frame = Some(frame);
        if let Some(id) = target_id {
            if self.optical_mask_target.is_some_and(|had| had != id) {
                self.clear_targets(now_us);
            }
            self.optical_mask_target = Some(id);
        }
    }

    fn is_exposure_karis(&self, frame: u64, target_id: Option<u32>) -> bool {
        self.optical_mask_frame.is_some_and(|f| f + 1 == frame) && target_id.is_some() && target_id == self.optical_mask_target
    }

    fn note_luma_target(&mut self, key: (u32, u64, u32), now_us: u64) -> bool {
        if self.luma_target.is_some_and(|had| had != key) {
            self.clear_targets(now_us);
            self.luma_target = Some(key);
            return false;
        }
        self.luma_target = Some(key);
        true
    }

    fn wake_changed(&mut self, now_us: u64) {
        self.why = Why::Calm;
        self.clear_targets(now_us);
        self.run_streak = self.run_streak.max(1);
    }

    /// Wakes on the next frame without flipping `self.why` mid-frame once upstream passes have already been skipped.
    fn wake_next(&mut self, now_us: u64) {
        self.clear_targets(now_us);
        self.run_streak = self.run_streak.max(1);
    }
}

/// One live tracked texture inside a [`LiveSlot`].
struct TrackedTex {
    id: u32,
    tex: Weak<Tex>,
    saved_writes: u32,
}

/// Tracks up to two persistent textures per slot (handles 2-way ping-pong such as `tex407`/`tex546`).
struct LiveSlot {
    entries: [Option<TrackedTex>; 2],
}

impl LiveSlot {
    const fn empty() -> LiveSlot {
        LiveSlot { entries: [None, None] }
    }

    fn clear(&mut self) {
        self.entries = [None, None];
    }

    fn contains(&self, id: u32) -> bool {
        self.entries.iter().flatten().any(|e| e.id == id)
    }

    fn is_empty(&self) -> bool {
        self.entries.iter().all(Option::is_none)
    }

    /// Checks that every recorded texture is still alive, non-aliased, and has not been written since our last pass.
    fn intact(&self) -> bool {
        if self.is_empty() {
            return false;
        }
        self.entries.iter().flatten().all(|e| {
            e.tex
                .upgrade()
                .is_some_and(|t| t.id == e.id && t.alias_slot.is_none() && t.times_written() == e.saved_writes)
        })
    }

    /// Records a write (or barrier on a rested pass) to `tex`. Returns `false` if aliased, external write occurred, or an unexpected 3rd ID appeared.
    fn note(&mut self, tex: &Arc<Tex>, allow_two: bool) -> bool {
        if tex.alias_slot.is_some() {
            self.clear();
            return false;
        }
        let writes = tex.times_written();
        if let Some(e) = self.entries.iter_mut().flatten().find(|e| e.id == tex.id) {
            let ok = writes.wrapping_sub(e.saved_writes) <= 1;
            e.tex = Arc::downgrade(tex);
            e.saved_writes = writes;
            return ok;
        }
        let limit = if allow_two { 2 } else { 1 };
        for slot in &mut self.entries[..limit] {
            if slot.is_none() {
                *slot = Some(TrackedTex { id: tex.id, tex: Arc::downgrade(tex), saved_writes: writes });
                return true;
            }
        }
        // Unexpected new texture ID (e.g. resize or recreation): reset and force re-warmup.
        self.clear();
        self.entries[0] = Some(TrackedTex { id: tex.id, tex: Arc::downgrade(tex), saved_writes: writes });
        false
    }
}

struct State {
    pace: Pace,
    slots: [LiveSlot; SLOTS],
}

impl State {
    const fn new() -> State {
        State { pace: Pace::new(), slots: [const { LiveSlot::empty() }; SLOTS] }
    }

    fn all_intact(&self) -> bool {
        self.slots.iter().all(LiveSlot::intact)
    }

    fn clear_slots(&mut self) {
        self.slots.iter_mut().for_each(LiveSlot::clear);
    }

    fn decide(&mut self, frame: u64, now_us: u64) -> Why {
        if self.pace.frame == Some(frame) {
            return self.pace.why;
        }
        let held = !EXPOSURE_REST.on()
            || !WATCHING.load(Acquire)
            || DISCARDS.on()
            || crate::script_watch::cutscene_plays()
            || crate::engine::is_looked_at_closely()
            || crate::engine::is_aiming_or_raining();
        let jumped_us = JUMPED.load(Acquire);
        let camera = crate::engine::camera_place::stance_now().map(|(back, place, fov)| Camera { back, place, fov });
        let intact = self.all_intact();
        let why = self.pace.begins(frame, now_us, jumped_us, camera, held, intact);
        if !intact {
            // Keep existing slot entries if we are simply warming up; clear only if a previously tracked slot broke.
            if self.slots.iter().any(|s| !s.is_empty() && !s.intact()) {
                self.clear_slots();
                self.pace.clear_targets(now_us);
            }
        }
        FRAMES[why as usize].fetch_add(1, Relaxed);
        why
    }

    fn note_slot(&mut self, slot: Slot, tex: &Arc<Tex>, now_us: u64) -> bool {
        self.pace.seen_mask |= 1 << (slot as u8);
        let allow_two = slot == Slot::Grade;
        if self.slots[slot as usize].note(tex, allow_two) {
            true
        } else if self.pace.why == Why::Rests {
            self.pace.wake_next(now_us);
            false
        } else {
            self.pace.wake_changed(now_us);
            false
        }
    }
}

static STATE: Mutex<State> = Mutex::new(State::new());
/// Set by `engine/probe_rest.rs` once jump notifications (`CUT`, `TIME_JUMPS`, room, lightning, clock) are installed.
static WATCHING: AtomicBool = AtomicBool::new(false);
/// Last timestamp (beats microseconds) when `probe_rest` reported a cut, clock jump, lightning or room change; 0 = never.
static JUMPED: AtomicU64 = AtomicU64::new(0);
/// Per-frame reasons since the last log line.
static FRAMES: [AtomicU64; WHYS] = [const { AtomicU64::new(0) }; WHYS];
/// Total draw/dispatch calls rested since the last log line.
static SKIPPED_CALLS: AtomicU64 = AtomicU64::new(0);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether exposure and bilateral passes are watched: also while held off in `PC_PARTS` turns so warmup is kept.
/// True only once `probe_rest::install` hooked jump notifications (`WATCHING`), avoiding `Part::on()` on every draw/dispatch when off.
#[inline]
pub(crate) fn watches() -> bool {
    WATCHING.load(Acquire)
}

/// Marks jump notifications as installed so `exposure_rest` is allowed to rest.
pub(crate) fn watching() {
    let _ = EXPOSURE_REST.is_asked_for();
    WATCHING.store(true, Release);
}

/// Called once a frame from `engine/probe_rest.rs` when installed: cut, clock jump, lightning, or room change.
pub(crate) fn told(now_us: u64, jumped: bool) {
    if jumped && watches() {
        JUMPED.store(now_us.max(1), Release);
    }
}

impl Recorder {
    /// Returns the single UAV texture bound to a compute dispatch, or `None` if zero or multiple UAV textures are bound.
    ///
    /// # Safety
    /// As [`Recorder::picture_said`], behind barriers and with arguments bound.
    unsafe fn single_uav_tex(&mut self, pipe: Pipe, plan: &Plan) -> Option<Arc<Tex>> {
        let mut found: Option<Arc<Tex>> = None;
        for (_, v) in plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views) {
            // SAFETY: the caller's.
            let Some(tex) = (unsafe { self.picture_said(pipe, (v.slot, v.entry)) }) else { continue };
            if found.as_ref().is_some_and(|had| had.id != tex.id) {
                return None;
            }
            found = Some(tex);
        }
        found
    }

    /// Whether the current graphics draw belongs to the rested exposure/bilateral chain and should be skipped.
    /// Called behind `tracker.emit_said(&list)` so barriers and `Tex::times_written` remain consistent.
    pub(super) fn exposure_draw_rests(&self) -> bool {
        let Some(pixel) = self.hashes()[2] else { return false };
        let phase = crate::engine::order::phase();
        let in_post = phase == Some(PHASE);
        let is_ours = pixel == ALBEDO_FREE_LUMA
            || (in_post && matches!(pixel, LUMA_SOURCE | LUMA_SOURCE_MRT | BILATERAL_BASE | GAUSS_H | GAUSS_V));
        if !is_ours {
            return false;
        }
        let frame = self.shared().space.frames();
        let now_us = beats::now_us();
        let mut guard = state();
        match pixel {
            ALBEDO_FREE_LUMA => {
                if let Some(tex) = self.bound_colour() {
                    guard.pace.note_luma_target((tex.id, tex.title.width, tex.title.height), now_us);
                } else {
                    guard.pace.clear_targets(now_us);
                }
                let rests = guard.decide(frame, now_us) == Why::Rests;
                if rests {
                    SKIPPED_CALLS.fetch_add(1, Relaxed);
                }
                rests
            }
            LUMA_SOURCE | LUMA_SOURCE_MRT => {
                let rests = guard.decide(frame, now_us) == Why::Rests;
                if rests {
                    SKIPPED_CALLS.fetch_add(1, Relaxed);
                }
                rests
            }
            BILATERAL_BASE => {
                let why = guard.decide(frame, now_us);
                guard.pace.base_luma_frame = Some(frame);
                let rests = why == Why::Rests;
                let Some(tex) = self.bound_colour() else {
                    if rests {
                        guard.pace.wake_next(now_us);
                    } else {
                        guard.pace.wake_changed(now_us);
                    }
                    return rests;
                };
                if !guard.note_slot(Slot::BaseLuma, &tex, now_us) && !rests {
                    return false;
                }
                if rests {
                    SKIPPED_CALLS.fetch_add(1, Relaxed);
                }
                rests
            }
            GAUSS_H => {
                let Some(tex) = self.bound_colour() else { return false };
                if guard.pace.bilateral_scratch.is_none()
                    && guard.pace.base_luma_frame == Some(frame)
                    && !guard.slots[Slot::BaseLuma as usize].contains(tex.id)
                {
                    guard.pace.bilateral_scratch = Some(tex.id);
                }
                if guard.pace.bilateral_scratch != Some(tex.id) {
                    return false;
                }
                let rests = guard.decide(frame, now_us) == Why::Rests;
                if rests {
                    SKIPPED_CALLS.fetch_add(1, Relaxed);
                }
                rests
            }
            GAUSS_V => {
                let Some(tex) = self.bound_colour() else { return false };
                if !guard.slots[Slot::BaseLuma as usize].contains(tex.id) {
                    return false;
                }
                let why = guard.decide(frame, now_us);
                let rests = why == Why::Rests;
                if !guard.note_slot(Slot::BaseLuma, &tex, now_us) && !rests {
                    return false;
                }
                if rests {
                    SKIPPED_CALLS.fetch_add(1, Relaxed);
                }
                rests
            }
            _ => false,
        }
    }

    /// Whether the current compute dispatch belongs to the rested exposure/bilateral chain and should be skipped.
    ///
    /// # Safety
    /// As [`Recorder::picture_said`], for a direct compute dispatch behind `tracker.emit_said(&list)`.
    pub(super) unsafe fn exposure_compute_rests(&mut self, pipe: Pipe, plan: &Plan, groups: [u32; 3]) -> bool {
        if crate::engine::order::phase() != Some(PHASE) {
            return false;
        }
        let Some(cs) = self.hashes()[0] else { return false };
        let frame = self.shared().space.frames();
        let now_us = beats::now_us();

        if cs == OPTICAL_MASK {
            // SAFETY: the caller's.
            let target_id = unsafe { self.single_uav_tex(pipe, plan) }.map(|t| t.id);
            state().pace.note_optical_mask(frame, target_id, now_us);
            return false;
        }

        if cs == KARIS_DOWNSAMPLE {
            // SAFETY: the caller's.
            let target_id = unsafe { self.single_uav_tex(pipe, plan) }.map(|t| t.id);
            let mut guard = state();
            if !guard.pace.is_exposure_karis(frame, target_id) {
                return false;
            }
            let rests = guard.decide(frame, now_us) == Why::Rests;
            if rests {
                SKIPPED_CALLS.fetch_add(1, Relaxed);
            }
            return rests;
        }

        let slot = if REDUCE_RANGE.contains(&cs) {
            (groups == [1, 1, 1]).then_some(Slot::Range)
        } else if cs == CLEAR_HIST || BUILD_HIST.contains(&cs) {
            None
        } else if SOLVE_EXPOSURE.contains(&cs) {
            Some(Slot::TargetLuma)
        } else if AUTO_GRADE.contains(&cs) {
            (groups == [1, 1, 1]).then_some(Slot::Grade)
        } else if cs == BILATERAL_GRID {
            Some(Slot::Grid)
        } else {
            return false;
        };

        let uav_tex = if slot.is_some() {
            // SAFETY: the caller's.
            unsafe { self.single_uav_tex(pipe, plan) }
        } else {
            None
        };

        let mut guard = state();
        let why = guard.decide(frame, now_us);
        let rests = why == Why::Rests;
        if let Some(slot) = slot {
            let Some(tex) = uav_tex else {
                if rests {
                    guard.pace.wake_next(now_us);
                } else {
                    guard.pace.wake_changed(now_us);
                }
                return rests;
            };
            if !guard.note_slot(slot, &tex, now_us) && !rests {
                return false;
            }
        }
        if rests {
            SKIPPED_CALLS.fetch_add(1, Relaxed);
        }
        rests
    }
}

/// For the periodic log report: how many frames rested since the last line, and why the rest ran.
pub(super) fn line() -> Option<String> {
    let counts = std::array::from_fn(|i| FRAMES[i].swap(0, Relaxed));
    let skipped = SKIPPED_CALLS.swap(0, Relaxed);
    said(counts, skipped)
}

fn said(counts: [u64; WHYS], skipped: u64) -> Option<String> {
    let [due, held, calm, pan, slow, soon, rests] = counts;
    let total = due + held + calm + pan + slow + soon + rests;
    (total > 0).then(|| {
        format!(
            "the exposure and local contrast: rested in {rests} of {total} frames ({skipped} passes left out; {due} at their turn, {calm} behind a cut or \
             change, {pan} while turning fast, {slow} slow, {soon} warming up, {held} held off) (XIAOHU_NATIVE_PC_EXPOSURE_REST=0: always every frame)"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_75: u64 = 13_333;
    const STILL: Camera = Camera { back: [0.0, 0.0, 1.0], place: [10.0, 20.0, 2.0], fov: 60.0 };

    fn step(pace: &mut Pace, frame: u64, now_us: u64, jumped_us: u64, cam: Option<Camera>, held: bool, intact: bool) -> Why {
        let why = pace.begins(frame, now_us, jumped_us, cam, held, intact);
        pace.seen_mask = REQUIRED_MASK;
        pace.note_optical_mask(frame, Some(390), now_us);
        pace.bilateral_scratch = Some(445);
        why
    }

    fn warmed() -> (Pace, u64, u64) {
        let mut p = Pace::new();
        let (mut frame, mut now) = (1u64, 5_000_000u64);
        // SAME_FOR frames (`same` = 0..SAME_FOR-1) complete warmup; the next frame is eligible to rest.
        for _ in 0..SAME_FOR {
            let why = step(&mut p, frame, now, 0, Some(STILL), false, true);
            assert_ne!(why, Why::Rests, "must not rest during warmup at frame {frame}");
            frame += 1;
            now += FRAME_75;
        }
        (p, frame, now)
    }

    #[test]
    fn two_on_two_off_steady_cadence() {
        let (mut p, mut frame, mut now) = warmed();
        let mut got = Vec::new();
        for _ in 0..8 {
            got.push(step(&mut p, frame, now, 0, Some(STILL), false, true));
            frame += 1;
            now += FRAME_75;
        }
        assert_eq!(got, [Why::Rests, Why::Rests, Why::Due, Why::Due, Why::Rests, Why::Rests, Why::Due, Why::Due]);
    }

    #[test]
    fn karis_guard_never_matches_bloom_mips_after_optical_mask() {
        let (mut p, frame, now) = warmed();
        // Before WithOpticalMask on `frame`, writing tex390: exposure downsample -> matches.
        assert!(p.is_exposure_karis(frame, Some(390)));
        // Wrong target even before WithOpticalMask -> never matches.
        assert!(!p.is_exposure_karis(frame, Some(411)));
        // WithOpticalMask runs on `frame`.
        p.note_optical_mask(frame, Some(390), now);
        // After WithOpticalMask on `frame`, even writing tex390 or tex411 -> never matches.
        assert!(!p.is_exposure_karis(frame, Some(390)));
        assert!(!p.is_exposure_karis(frame, Some(411)));
        // On next frame, before WithOpticalMask runs again -> matches tex390 again.
        assert!(p.is_exposure_karis(frame + 1, Some(390)));
    }

    #[test]
    fn cut_jump_and_teleport_open_calm_window() {
        let (mut p, mut frame, mut now) = warmed();
        assert_eq!(step(&mut p, frame, now, 0, Some(STILL), false, true), Why::Rests);
        frame += 1;
        now += FRAME_75;
        // Teleport 10 metres in one frame -> Calm for CALM_US.
        let far = Camera { place: [20.0, 20.0, 2.0], ..STILL };
        assert_eq!(step(&mut p, frame, now, 0, Some(far), false, true), Why::Calm);
        frame += 1;
        now += FRAME_75;
        assert_eq!(step(&mut p, frame, now, 0, Some(far), false, true), Why::Calm);
        // Jump notification from probe_rest also holds Calm.
        let (mut p2, f2, n2) = warmed();
        assert_eq!(step(&mut p2, f2, n2, n2, Some(STILL), false, true), Why::Calm);
    }

    #[test]
    fn fast_pan_wakes_without_full_calm_penalty_and_runs_pair_before_rest() {
        let (mut p, mut frame, mut now) = warmed();
        // Enter rest window first (resets run_streak to 0).
        assert_eq!(step(&mut p, frame, now, 0, Some(STILL), false, true), Why::Rests);
        frame += 1;
        now += FRAME_75;
        // Rotate 6 degrees (> 4 deg pan, < 12 deg cut): wakes immediately.
        let rad = 6.0f32.to_radians();
        let turned = Camera { back: [rad.sin(), 0.0, rad.cos()], ..STILL };
        assert_eq!(step(&mut p, frame, now, 0, Some(turned), false, true), Why::Pan);
        // Next frame still -> must complete the 2-frame run streak (Due) before resting again.
        frame += 1;
        now += FRAME_75;
        assert_eq!(step(&mut p, frame, now, 0, Some(turned), false, true), Why::Due);
        frame += 1;
        now += FRAME_75;
        assert_eq!(step(&mut p, frame, now, 0, Some(turned), false, true), Why::Rests);
    }

    #[test]
    fn slow_frame_held_off_and_broken_target_never_rest() {
        let (mut p, frame, now) = warmed();
        assert_eq!(step(&mut p, frame, now + 30_000, 0, Some(STILL), false, true), Why::Slow);
        let (mut p2, f2, n2) = warmed();
        assert_eq!(step(&mut p2, f2, n2, 0, Some(STILL), true, true), Why::Held);
        let (mut p3, f3, n3) = warmed();
        assert_eq!(step(&mut p3, f3, n3, 0, Some(STILL), false, false), Why::Calm);
    }

    #[test]
    fn log_line_reports_rests_and_skipped_passes() {
        assert_eq!(said([0; WHYS], 0), None);
        let line = said([375, 0, 2, 1, 0, 16, 375], 6375).unwrap();
        assert!(line.contains("rested in 375 of 769 frames (6375 passes left out"));
        assert!(line.contains("XIAOHU_NATIVE_PC_EXPOSURE_REST=0"));
    }
}
