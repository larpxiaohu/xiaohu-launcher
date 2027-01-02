//! The rays that gather the light around rest in the frames between the console's (`XIAOHU_NATIVE_PC_GATHER_REST=1`; off until it is measured and looked at).
//!
//! With ray tracing the title lays probes over the picture, sends rays from them, filters what they bring, gathers it for every point and mixes it with the
//! frames before. In a frame that rests none of that is recorded but the last step, and that shows only what was there, where it is now
//! (`render/gather_rest.rs`). Here it is decided which frames rest, and the title's count of these frames is kept: its rays go by that count, so frames
//! that were traced are counted one after the other as on the console, and one that rests has a number far off ([`APART`]) that nobody goes on from.
//!
//! **When not.** Beside what [`super::probe_rest`] says (under 40 frames a second, after a cut, in cutscenes): while the view turns fast enough that something
//! new comes into the picture at its edge, and in the [`SETTLES`] frames behind that, for there is no earlier light to show; and with Ray Reconstruction,
//! which wants the rays of every frame. So it saves while one stands, walks or drives straight on, and next to nothing while one looks around. With
//! `XIAOHU_NATIVE_PC_REST_DRIVE=1` (off by itself) this uses [`DRIVE`] so gentle curves and slopes still rest while fast turns and fast sideways slides keep
//! tracing every frame; [`super::mirror_rest`] keeps [`STRICT`] then, for reflections show edge error far more clearly.
//!
//! **Under 40 frames a second** it rests in every second frame with `XIAOHU_NATIVE_PC_REST_SLOW=1`, or in fewer with `.._SLOW_LESS=1` ([`super::beats`];
//! both off by themselves).
//!
//! **At a walk** (`XIAOHU_NATIVE_PC_REST_WALK=1`, the part `rest_walk`; off by itself, and it is seen): both go on resting while the camera moves slowly and
//! evenly ([`walk`]): up to 0.8 % of the picture new at an edge in a frame for the light around, 0.5 % for the reflections, and no more than half of that
//! more than in the frame before. A frame that brings more, or comes with a jolt, is traced at once, and those behind it; a cut, a jump of the clock and
//! history the title throws away stop every rest for two seconds as before. In play the strict rule never rests (a drive on foot: 300 of 300 frames traced).
//!
//! **While the view turns a little** (`XIAOHU_NATIVE_PC_REST_TURN=1`, the part `rest_turn`; off by itself until a run and a film have shown it): this alone, not the
//! reflections, rests by [`TURN`]: what the frames at rest bring new at an edge together stays within what our program looks around for, and the next
//! traced frame begins anew there, for a point without an earlier light keeps none of what it was lent.
//!
//! **Without ray tracing** (`XIAOHU_NATIVE_PC_GATHER_REST_RAYLESS=1` beside the switch above, the part `gather_rest_rayless`; off by itself, a trial). The
//! title runs these passes there as well: of those that rest, the gather and the filter alone take 1.2 ms of an RTX 4070's 22 with 2560x1440 drawn (run
//! `opus-hitsrest-gpu`, 1 Jan 2027). Their rays find nothing, and `raise` of ours writes over the light in every frame, also in one that
//! rests (`render/estimate.rs` follows the last step, which runs). What a rest leaves a frame old is what rough things reflect of the probes' light. Not
//! beside what tells the sky by the engine's own light (`XIAOHU_NATIVE_REFLECT_SKY`, `XIAOHU_NATIVE_SKY_LIGHT`): in a frame at rest that would be ours.
//!
//! **Slower still without ray tracing** (`XIAOHU_NATIVE_PC_PROBES_SLOW=1` beside those two, the part `probes_slow`; off by itself until a film was looked
//! at). There the light itself is ours in every frame, and of what these passes leave only three things are seen: what rough things and coats reflect of the
//! probes' light, and the light on hair and a few others that read the probes themselves. All of it is the sky's, or a lamp's on the screen, and blurred. So
//! they run 15 times a second ([`A_SECOND`]) and go on resting while the view turns and under 40 frames a second. Two things have them run at once: as
//! much new at the picture's edge since the last time as [`SLOW`] says, for there a rest shows the shine of what lay beside it, and a cut, as ever.
//!
//! The places in the engine and the way are taken over from another project (`native/NOTICE.md`).
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};

use xiaohu_native_game::hooks::Function;

use super::beats::{self, Place, Three, Who};
use super::motion_rest::FAST_PERIOD_US;
use super::parts::{ESTIMATE_REST, GATHER_1440_REST, GATHER_DRIVE, GATHER_PACE, GATHER_REST, GATHER_REST_DEAD, GATHER_REST_RAYLESS, GATHER_REST_RR, GATHER_WIDE_REST, MIRROR_DRIVE, PROBES_SLOW, REFLECT_SKY, REST_SLOW_EVEN, REST_TURN, REST_WALK, SKY_LIGHT, SKY_WITH_REST};
use super::probe_rest::{Beat, CALM_US, CAMERA, CAMERA_IN_USE, CAMERAS, CUT, Change, PAUSE_US, RAYS, STEPS, Step, TIME_JUMPS, Title, leads, within};
use super::water_rest::{PERIOD_US, Turn};
use crate::render::gather_rest as passes;

/// `gathers()`: what a frame's gathering goes by (push rbx; sub rsp, 20h), called once a frame right behind the light caches' update.
const GATHERS: Function = Function { rva: 0x22_A3B0, entry: &[0x53, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] };
/// The frames before are not to be used; and for how many frames more.
const REFUSED: usize = 0x6B4_DD00;
const REFUSED_FOR: usize = 0x876_A1A8;
/// The count, 5 bits of it or 16; the function adds one.
const COUNT: usize = 0x876_A124;
/// So far from the last whole frame's number is that of one at rest.
const APART: u32 = 16;

const CODE: [(usize, &[u8]); 4] = [
    (RAYS, &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x17, 0xC7, 0xD1, 0x04]),
    (CUT, &[0x80, 0x3D, 0x61, 0xBA, 0x73, 0x06, 0, 0x0F, 0x84, 0x03, 0xE7, 0xD7, 0x02, 0xB0, 0x01, 0xC3]),
    (TIME_JUMPS, &[0x8B, 0x05, 0x6A, 0x4B, 0x81, 0x05, 0x89, 0xC1, 0xF7, 0xD9, 0x0F, 0x48, 0xC8]),
    // mov r8d, 0FFFFh; mov edx, 1Fh; inc ecx.
    (0x22_A49A, &[0x41, 0xB8, 0xFF, 0xFF, 0, 0, 0xBA, 0x1F, 0, 0, 0, 0xFF, 0xC1]),
];
/// As [`super::probe_rest`]'s: the place, where the displacement stands that leads there, what the instruction has behind it.
const NAMED_AT: [(usize, usize, usize); 7] = [
    (GATHERS.rva, 0x22_99EC, 0),
    (REFUSED, 0x22_A3CF, 0),
    (REFUSED_FOR, 0x22_A3F9, 0),
    (COUNT, 0x22_A496, 0),
    (COUNT, 0x22_A4B1, 0),
    (CAMERAS, 0x22_CFFC, 0),
    (CAMERA_IN_USE, 0x22_CFF5, 0),
];

/// Of both, what the reflections lean on too: the three questions, and the camera's place.
pub(super) fn shared_code() -> [(usize, &'static [u8]); 3] {
    [CODE[0], CODE[1], CODE[2]]
}

pub(super) fn shared_names() -> [(usize, usize, usize); 2] {
    [NAMED_AT[5], NAMED_AT[6]]
}

// ---------------------------------------------------------------------------
// The title's count.
// ---------------------------------------------------------------------------

/// The number of the last frame that was traced, while frames rest.
struct Counted {
    whole: Option<u32>,
}

impl Counted {
    /// Before the title counts a frame: what its count has to be, so that a traced frame follows the last traced one.
    fn before(&mut self, count: u32, rests: bool, apart: u32) -> u32 {
        let whole = self.whole.unwrap_or(count);
        self.whole = rests.then_some(whole);
        whole.wrapping_add(if rests { apart - 1 } else { 0 })
    }
}

// ---------------------------------------------------------------------------
// The view.
// ---------------------------------------------------------------------------

/// Of a camera: its three axes and its place (right, up, back, place), and near, far, the angle in degrees and the aspect.
const STANCE: usize = 0xC0;
const LENS: usize = 0x6D0;

/// So much of the picture's half width may be new at an edge without a frame being traced for it.
const UNSEEN: f32 = 0.0025;
/// So many frames behind one with more than that are traced too: the title's mean over the frames before has come together again.
const SETTLES: u32 = 16;
/// Looked at for something near and something far (metres).
const NEAR: f32 = 5.0;
const FAR: f32 = 5000.0;
const BORDER: [[f32; 2]; 8] = [[-1.0, 0.0], [1.0, 0.0], [0.0, -1.0], [0.0, 1.0], [-1.0, -1.0], [-1.0, 1.0], [1.0, -1.0], [1.0, 1.0]];

/// When a view counts as turning, and for how many frames behind it nothing rests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rule {
    /// So much of the picture may be new at an edge without a frame being traced for it.
    pub(super) unseen: f32,
    /// So many frames behind one with more than `unseen` are traced too.
    pub(super) settles: u32,
    /// So much more may be new than in the frame before: more is a jolt, and counts as a turn.
    pub(super) uneven: f32,
    /// So much may be new since the last traced frame, all frames at rest behind it taken together: with more this one is traced, and nothing settles.
    pub(super) together: f32,
    /// Near-plane distance (metres) used for the edge-motion test (`NEAR` by default; raised while driving).
    pub(super) near: f32,
}

impl Rule {
    pub(super) const fn new(unseen: f32, settles: u32, uneven: f32, together: f32) -> Rule {
        Rule { unseen, settles, uneven, together, near: NEAR }
    }
}

/// The usual rule: what the title's 16-frame mean wants when a sharp edge comes in, and what [`super::mirror_rest`] keeps by itself.
pub(super) const STRICT: Rule = Rule { unseen: UNSEEN, settles: SETTLES, uneven: f32::INFINITY, together: f32::INFINITY, near: NEAR };
/// For a drive (`XIAOHU_NATIVE_PC_REST_DRIVE=1`, off by itself; diffuse light alone): up to 0.8 % new at an edge (under half the 32-pixel search of the
/// rested shader, and still under half across two rested frames at 90 fps), keeping [`NEAR`] at 5 m so parked cars and walls at 3 to 5 m do not smear on a
/// sideways slide, and a 4-frame pause behind a fast turn.
const DRIVE: Rule = Rule { unseen: 0.008, settles: 4, uneven: f32::INFINITY, together: f32::INFINITY, near: NEAR };
/// While the view turns a little ([`REST_TURN`]; the light around alone): 1.5 % of the picture, 26 of 1704 drawn pixels, where the rested shader looks for a
/// light up to 32 pixels off. At 60 frames a second that is a turn of some 45 degrees a second ([`STRICT`]: 8, [`DRIVE`]: 25). It holds for all frames at rest
/// in a row together, so a higher frame rate does not widen the strip.
const TURN: Rule = Rule { unseen: 0.015, settles: 4, uneven: f32::INFINITY, together: 0.015, near: NEAR };
/// Shared camera speed (m/s, from `render/samplers.rs::camera_speed_mps()`) at or above which [`GATHER_DRIVE`] and [`MIRROR_DRIVE`] engage.
/// Standing (0 m/s), walking (< 6 m/s), orbiting on the spot, Photo Mode, cutscenes, aiming and narrow scopes stay below this threshold and keep [`STRICT`].
const DRIVE_SPEED_MPS: f32 = 6.0;
/// Near-plane distances (metres) for the edge-motion test while driving: skip chase-cam bumper/kerb parallax at 5 m.
const DRIVE_NEAR: f32 = 15.0;
const MIRROR_DRIVE_NEAR: f32 = 12.0;
/// Driving rule for [`GATHER_DRIVE`] (ray tracing on alone; rayless driving is handled by [`super::motion_rest`]): cumulative edge disocclusion <= 1.5 %
/// (~22–26 px < the 32 px 5-ring search of `34fb51b8.rested.compute.hlsl`) with `near = 15 m`.
const DRIVE_RAYS: Rule = Rule { unseen: 0.015, settles: 4, uneven: f32::INFINITY, together: 0.015, near: DRIVE_NEAR };
/// Driving rule for [`GATHER_PACE`] (ray tracing on alone): uses up to 31.5 of the 32-pixel 5-ring fill of `34fb51b8a0312e82.rested.compute.hlsl` at
/// 1704x960 (27.5 px at 1488x832) with `near = 15 m`.
const PACE_DRIVE_RAYS: Rule = Rule { unseen: 0.0185, settles: 4, uneven: f32::INFINITY, together: 0.0185, near: DRIVE_NEAR };
/// Speed thresholds (m/s) and soft ramp durations (s) for [`GATHER_PACE`] stretching rays-on driving gathering from 30 Hz (`PERIOD_US`) to 20 Hz (`FAST_PERIOD_US`).
const PACE_ENGAGE_MPS: f32 = 9.0;
const PACE_DISENGAGE_MPS: f32 = 6.0;
const PACE_RAMP_IN_S: f32 = 0.50;
const PACE_RAMP_OUT_S: f32 = 0.35;
const PACE_CRASH_MPS: f32 = 1.5;
const PACE_CRASH_OUT_S: f32 = 0.10;
/// Driving rule for [`MIRROR_DRIVE`] with ray tracing on: tighter than diffuse (`0.8 %`/frame, `1.2 %` cumulative, ~18–20 px < 32 px 5-ring fill of
/// `71883e40620a567a.rested.compute.hlsl`) with `near = 12 m`.
pub(super) const MIRROR_DRIVE_RAYS: Rule = Rule { unseen: 0.008, settles: 4, uneven: f32::INFINITY, together: 0.012, near: MIRROR_DRIVE_NEAR };
/// Driving rule for [`MIRROR_DRIVE`] without ray tracing: opaque reflections are SSR-only (screen borders are off-screen misses anyway) while interior
/// reflections reproject by virtual-image parallax + 32 px fill.
pub(super) const MIRROR_DRIVE_RAYLESS: Rule = Rule { unseen: 0.020, settles: 2, uneven: f32::INFINITY, together: 0.020, near: DRIVE_NEAR };
/// So many drawn pixels from the picture's edge the rested shaders find a light or a reflection to fill in with (32, and one to spare).
const FILLS: f32 = 31.0;
/// Reference drawn width (1440p DLSS Balanced) that `DRIVE_NEAR = 15 m` was calibrated against.
const BASE_WIDTH: f32 = 1704.0;
/// Drawn pixels reached by the wider rested shaders (`gather_quarter` / `mirror_wide`: 64 px, one to spare).
pub(super) const WIDE_FILLS: f32 = 63.0;
/// Minimum single-frame edge shift (`strict_unseen`) at which a smooth view turn (~27 deg/s at 75 fps) masks the 33..58 px same-surface
/// outer rings in peripheral motion; slower pans and still views stay strictly at 31 px (`FILLS`), and flicks above `rule.unseen` trace on frame 0.
const WIDE_FAST_TURN_MIN: f32 = 0.009;
/// Cumulative border-disocclusion budget when `wide_budget_active` holds (moving >=9 m/s or turning smoothly fast, with the same-surface
/// 48/64 px rested shader live): `57.9 px < 63 px` at 1704w, automatically clamped by `WIDE_FILLS / width` to `63 px` at 2560w/4K.
const WIDE_DRIVE_TOGETHER: f32 = 0.034;

/// `rule` for a picture `width` pixels wide as it is drawn (nought: not known): no more may be new at an edge than can be filled in. The rules above are shares
/// that fit 1704 pixels; drawn at 2560 (DLAA, or 4K with an upscaler) the same share is half as many pixels more.
#[cfg(test)]
fn fits(rule: Rule, width: f32) -> Rule {
    fits_px(rule, width, FILLS)
}

/// Same as `fits`, for a rested shader whose ring search reaches `fills` drawn pixels from the picture's edge.
pub(super) fn fits_px(rule: Rule, width: f32, fills: f32) -> Rule {
    if width < 1.0 {
        return rule;
    }
    let most = fills / width;
    let cut = |share: f32| if share.is_finite() { share.min(most) } else { share };
    Rule { unseen: cut(rule.unseen), together: cut(rule.together), ..rule }
}

/// Resolution-scaled driving near-plane rule for [`GATHER_1440_REST`]: scales driving `rule.near` (`> NEAR`) by
/// `(width / 1704).clamp(1, 2)` (`15 -> 22.5 m` at 2560 px) so forward driving parallax at 45 fps stays below the
/// fill limit (`fills / width`), while rotational shifts (`FAR = 5000 m`) stay strictly bounded.
fn fits_for_width_px(rule: Rule, width: f32, scale_near: bool, fills: f32) -> Rule {
    if width < 1.0 {
        return rule;
    }
    let near = if scale_near && width > BASE_WIDTH && rule.near > NEAR {
        rule.near * (width / BASE_WIDTH).clamp(1.0, 2.0)
    } else {
        rule.near
    };
    fits_px(Rule { near, ..rule }, width, fills)
}

#[cfg(test)]
fn fits_for_width(rule: Rule, width: f32, scale_near: bool) -> Rule {
    fits_for_width_px(rule, width, scale_near, FILLS)
}

fn drawn_width() -> f32 {
    static WIDTH: AtomicU32 = AtomicU32::new(0);
    static CALLS: AtomicU32 = AtomicU32::new(0);
    if CALLS.fetch_add(1, Relaxed).is_multiple_of(32) {
        let width = crate::settings::output().filter(|&(w, h)| w > 0 && h > 0).map_or(0, |(w, h)| {
            let part = crate::render::upscaler::drawn_part();
            crate::render::upscaler::size_of_part([w, h], f64::from(if part.is_finite() && part > 0.0 { part.min(1.0) } else { 1.0 }))[0]
        });
        WIDTH.store(width, Relaxed);
    }
    WIDTH.load(Relaxed) as f32
}

/// The same for the picture as it is drawn now (looked up once in so many calls: it takes the lock of the settings).
pub(super) fn within_fill(rule: Rule) -> Rule {
    within_fill_px(rule, FILLS)
}

/// Same as [`within_fill`], clamping to `fills` drawn pixels for a wider rested search (such as `MIRROR_WIDE`'s 6-ring 64 px shader).
pub(super) fn within_fill_px(rule: Rule, fills: f32) -> Rule {
    fits_px(rule, drawn_width(), fills)
}

/// Whether the current frame may widen its cumulative border budget past stock 31 px (`FILLS`): only when the same-surface 48/64 px
/// rested shader is live (`wide_shader`), not blocked (aiming, close look, cutscene, room crossing, refused/cut), AND either moving at
/// speed (`pace_active`: >=9 m/s where `gather_pace` targets 20 Hz along continuous street parallax) or in a fast smooth view turn
/// (`settled && prev_strict_unseen >= WIDE_FAST_TURN_MIN`). Standing, walking, slow driving (<9 m/s), and post-flick settling stay 31 px.
fn wide_budget_active(wide_shader: bool, blocked: bool, pace_active: bool, prev_strict_unseen: f32, settled: bool) -> bool {
    if !wide_shader || blocked {
        return false;
    }
    pace_active || (settled && prev_strict_unseen.is_finite() && prev_strict_unseen >= WIDE_FAST_TURN_MIN)
}

/// Applies `GATHER_WIDE_REST`'s 58 px same-surface headroom to the walking/standing `TURN` rule ONLY when `wide_budget` is active
/// (fast smooth turn with the same-surface outer-ring shader live); keeps stock 31 px (`FILLS`) clamping everywhere else.
fn wide_turn_rule(rule: Rule, width: f32, wide_budget: bool) -> Rule {
    if !wide_budget {
        return fits_px(rule, width, FILLS);
    }
    let raised = if rule.together.is_finite() {
        Rule { together: rule.together.max(WIDE_DRIVE_TOGETHER), ..rule }
    } else {
        rule
    };
    fits_px(raised, width, WIDE_FILLS)
}

fn within_fill_gather_turn(rule: Rule, wide_budget: bool) -> Rule {
    wide_turn_rule(rule, drawn_width(), wide_budget)
}

/// Applies resolution scaling (`GATHER_1440_REST`) and same-surface outer-ring headroom (`GATHER_WIDE_REST`) to a driving rule when
/// `wide_budget` holds, returning `(fitted_rule, hard_together)` where `hard_together` is the 63 px ceiling for 1-frame `Caches` yields.
fn wide_drive_rule(rule: Rule, width: f32, scale_near: bool, wide_budget: bool) -> (Rule, f32) {
    let fills = if wide_budget { WIDE_FILLS } else { FILLS };
    let raised = if wide_budget && rule.together.is_finite() {
        Rule { together: rule.together.max(WIDE_DRIVE_TOGETHER), ..rule }
    } else {
        rule
    };
    let fitted = fits_for_width_px(raised, width, scale_near, fills);
    let hard = if wide_budget && width >= 1.0 { (WIDE_FILLS / width).max(fitted.together) } else { fitted.together };
    (fitted, hard)
}

fn within_fill_gather_drive(rule: Rule, wide_budget: bool) -> (Rule, f32) {
    wide_drive_rule(rule, drawn_width(), GATHER_1440_REST.on(), wide_budget)
}

/// At a walk ([`REST_WALK`]): the share of the picture that may be new at an edge in a frame for the light around (as [`DRIVE`]'s, by the same reckoning:
/// 6.8 of 1704 drawn pixels a frame, under half of the rested shader's search over two frames), and what the reflections take of it: they are shown where
/// the surface went, not where what it mirrors did, so less has to do for them. `XIAOHU_NATIVE_PC_REST_WALK_EDGE=<0.0025 to 0.02>` says another share.
const WALK_EDGE: f32 = 0.008;
const WALK_EDGE_NAME: &str = "XIAOHU_NATIVE_PC_REST_WALK_EDGE";
const MIRRORS_TAKE: f32 = 0.625;

/// The rule at a walk. Never stricter than [`STRICT`] nor wider than 2 % of the picture; a frame may bring half the share more than the one before (a
/// start or a stop over two frames and more is even, a flick of the stick is not), and behind a frame that was traced for it 4 more are, 6 of the reflections.
pub(super) fn walk_rule(said: Option<f32>, mirrors: bool) -> Rule {
    let edge = said.filter(|share| share.is_finite()).unwrap_or(WALK_EDGE).clamp(UNSEEN, 0.02);
    let unseen = if mirrors { (edge * MIRRORS_TAKE).max(UNSEEN) } else { edge };
    Rule { unseen, settles: if mirrors { 6 } else { 4 }, uneven: 0.5 * unseen, together: f32::INFINITY, near: NEAR }
}

/// Whether the rests go on at a walk just now ([`REST_WALK`]), and then by which rule. Asked only where a rest is in place.
pub(super) fn walk(mirrors: bool) -> Option<Rule> {
    static SAID: OnceLock<Option<f32>> = OnceLock::new();
    REST_WALK.on().then(|| walk_rule(*SAID.get_or_init(|| std::env::var(WALK_EDGE_NAME).ok().and_then(|share| share.trim().parse().ok())), mirrors))
}

/// Whether the light around goes on resting while the view turns a little just now ([`REST_TURN`]), and then by which rule.
fn turn() -> Option<Rule> {
    REST_TURN.on().then_some(TURN)
}

/// Driving rule for screen-probe gathering while [`GATHER_DRIVE`] is on with ray tracing active (rayless driving is handled by [`super::motion_rest`]).
fn gather_drive_rule(rays: bool) -> Option<Rule> {
    (rays && GATHER_DRIVE.on()).then_some(DRIVE_RAYS)
}

/// Driving rule for [`GATHER_PACE`] with ray tracing active alone.
fn gather_pace_rule(rays: bool) -> Option<Rule> {
    (rays && GATHER_PACE.on()).then_some(PACE_DRIVE_RAYS)
}

/// Driving rule for opaque reflections while [`MIRROR_DRIVE`] is on (`rayless`: may rest without rays; `rays`: ray tracing active).
pub(super) fn mirror_drive_rule(rayless: bool, rays: bool) -> Option<Rule> {
    MIRROR_DRIVE.on().then(|| if rayless && !rays { MIRROR_DRIVE_RAYLESS } else { MIRROR_DRIVE_RAYS })
}

/// Without ray tracing, where the probes go slowly ([`PROBES_SLOW`]): no turn by itself has them run, but 6 % of the picture new since they last did. At 60
/// degrees a second and 75 frames that is every sixth frame, at 180 every second one.
const SLOW: Rule = Rule { unseen: f32::INFINITY, settles: 0, uneven: f32::INFINITY, together: 0.06, near: NEAR };
/// So often a second they run then. `XIAOHU_NATIVE_PC_PROBES_A_SECOND=<5 to 30>` says another number.
const A_SECOND: f32 = 15.0;
const A_SECOND_NAME: &str = "XIAOHU_NATIVE_PC_PROBES_A_SECOND";
/// A frame that comes so little too soon is taken for the one at its turn.
const SOON_US: u64 = 1_500;
/// How long a tunnel/room crossing or lightning flash holds driving/motion/slow rests at full rate so 16-frame temporal resolve settles cleanly (0.5 s).
const ROOM_WAKE_US: u64 = 500_000;
/// So far (metres) the camera may have gone since our own light was gathered: no farther than that light is smooth over (`light_at` in `shaders/estimate.hlsl`).
const LIGHT_GOES: f32 = 0.5;

fn slow_period_us(said: Option<f32>) -> u64 {
    (1e6 / said.filter(|n| n.is_finite()).unwrap_or(A_SECOND).clamp(5.0, 30.0)) as u64
}

/// How long the probes rest at a time, if they go slowly just now: only in a run without ray tracing in which they may rest at all (`rayless`). (`rays` is
/// what we know of it. The title does not: without rays ours only builds nothing for them to hit.)
fn slowly(rayless: bool, rays: bool) -> Option<u64> {
    static SAID: OnceLock<Option<f32>> = OnceLock::new();
    (rayless && !rays && PROBES_SLOW.on()).then(|| slow_period_us(*SAID.get_or_init(|| std::env::var(A_SECOND_NAME).ok().and_then(|n| n.trim().parse().ok()))))
}

const REST_DRIVE: &str = "XIAOHU_NATIVE_PC_REST_DRIVE";

fn rule_of(drive: bool) -> Rule {
    if drive { DRIVE } else { STRICT }
}

fn rule() -> Rule {
    static RULE: OnceLock<Rule> = OnceLock::new();
    *RULE.get_or_init(|| {
        let drive = xiaohu_native_core::switch::on(REST_DRIVE);
        if drive {
            tracing::info!("the engine: the light around keeps resting on a drive ({REST_DRIVE}=1; the reflections keep the strict rule)");
        }
        rule_of(drive)
    })
}

type Axis = [f32; 3];

fn dot(a: Axis, b: Axis) -> f32 {
    a.into_iter().zip(b).map(|(a, b)| a * b).sum()
}

#[derive(Clone, Copy)]
pub(super) struct Eye {
    axes: [Axis; 3],
    place: Axis,
    half: [f32; 2],
}

impl Eye {
    /// `None`: what stands there is no camera. (Then nothing rests.)
    ///
    /// # Safety
    /// On the thread of the title's update.
    pub(super) unsafe fn of(title: Title) -> Option<Eye> {
        // SAFETY: by contract; the camera in use of the title's two.
        let ([right, up, back, place], [_, _, degrees, aspect]) = unsafe {
            let camera = CAMERAS + (title.read::<u32>(CAMERA_IN_USE) & 1) as usize * CAMERA;
            (title.read::<[[f32; 4]; 4]>(camera + STANCE).map(|[x, y, z, _]| [x, y, z]), title.read::<[f32; 4]>(camera + LENS))
        };
        let axes = [right, up, back];
        let high = (0.5 * degrees).to_radians().tan();
        let stands = axes.into_iter().all(|axis| (0.98..1.02).contains(&dot(axis, axis))) && place.into_iter().all(f32::is_finite);
        let sees = (0.01..100.0).contains(&high) && (0.1..10.0).contains(&aspect);
        (stands && sees).then_some(Eye { axes, place, half: [high * aspect, high] })
    }

    /// How much of this eye's picture, at its edge and so far off, `other` did not see: 0, or the share of the picture (1: nothing of it was seen).
    pub(super) fn unseen_by(&self, other: &Eye, far: f32) -> f32 {
        let unseen = |[x, y]: [f32; 2]| {
            let from_it: Axis = std::array::from_fn(|n| {
                let ray = x * self.half[0] * self.axes[0][n] + y * self.half[1] * self.axes[1][n] - self.axes[2][n];
                far * ray + self.place[n] - other.place[n]
            });
            let [across, above, behind] = other.axes.map(|axis| dot(axis, from_it));
            let edge = (across.abs() / other.half[0]).max(above.abs() / other.half[1]);
            if behind < 0.0 { (0.5 * (edge / -behind - 1.0)).clamp(0.0, 1.0) } else { 1.0 }
        };
        BORDER.into_iter().map(unseen).fold(0.0, f32::max)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnKind {
    None,
    SoftCarried,
    Hard,
}

struct View {
    before: Option<Eye>,
    settles_in: u32,
    /// The same by [`STRICT`], whatever the rule is: so it is known which frames rest by a wider one alone.
    strict_in: u32,
    /// How much of the last frame's picture was new at an edge (1 where there was no camera before it), and whether there were two cameras to tell by.
    unseen: f32,
    told: bool,
    /// What the frames since the last traced one brought new, added up.
    carried: f32,
    /// Shared smoothed camera speed of the last frame (m/s), and whether a driving rule was active in it.
    speed_mps: f32,
    driving: bool,
}

impl View {
    const fn new() -> View {
        View { before: None, settles_in: 0, strict_in: 0, unseen: 0.0, told: false, carried: 0.0, speed_mps: 0.0, driving: false }
    }

    /// Classifies camera motion for this frame: `Hard` for single-frame turns/flicks/settling (always trace on frame 0), `SoftCarried` when
    /// only cumulative `carried` crossed `rule.together`, or `None` when inside bounds.
    fn turn_kind_at(&mut self, now: Option<Eye>, base: Rule, drive: Option<Rule>, speed_mps: f32) -> TurnKind {
        let before = std::mem::replace(&mut self.before, now);
        self.told = now.is_some() && before.is_some();
        let speed = if speed_mps.is_finite() { speed_mps.max(0.0) } else { 0.0 };
        self.speed_mps = speed;
        let (rule, driving) = match drive {
            Some(rule) if speed >= DRIVE_SPEED_MPS => (rule, true),
            _ => (base, false),
        };
        self.driving = driving;
        let strict_unseen = now.zip(before).map_or(1.0, |(now, before)| {
            now.unseen_by(&before, NEAR).max(now.unseen_by(&before, FAR)).max(before.unseen_by(&now, FAR))
        });
        let unseen = if (rule.near - NEAR).abs() < 1e-3 {
            strict_unseen
        } else {
            now.zip(before).map_or(1.0, |(now, before)| {
                now.unseen_by(&before, rule.near).max(now.unseen_by(&before, FAR)).max(before.unseen_by(&now, FAR))
            })
        };
        let grew = strict_unseen - std::mem::replace(&mut self.unseen, strict_unseen);
        self.strict_in = if strict_unseen > STRICT.unseen { STRICT.settles } else { self.strict_in.saturating_sub(1) };
        self.settles_in = if unseen > rule.unseen || grew > rule.uneven { rule.settles } else { self.settles_in.saturating_sub(1) };
        if self.settles_in > 0 {
            self.traced();
            return TurnKind::Hard;
        }
        self.carried += unseen;
        if self.carried > rule.together { TurnKind::SoftCarried } else { TurnKind::None }
    }

    /// A frame with this eye: whether the view turns or has turned just now, using `drive` when `speed_mps >= DRIVE_SPEED_MPS` and `base` below.
    #[cfg(test)]
    fn turns_at(&mut self, now: Option<Eye>, base: Rule, drive: Option<Rule>, speed_mps: f32) -> bool {
        self.turn_kind_at(now, base, drive, speed_mps) != TurnKind::None
    }

    /// A frame with this eye: whether the view turns or has turned just now, by `rule`.
    #[cfg(test)]
    fn turns_by(&mut self, now: Option<Eye>, rule: Rule) -> bool {
        self.turns_at(now, rule, None, 0.0)
    }

    /// The frame is traced: what is new is counted from here on.
    fn traced(&mut self) {
        self.carried = 0.0;
    }

    #[cfg(test)]
    fn turns(&mut self, now: Option<Eye>) -> bool {
        self.turns_by(now, STRICT)
    }
}

// ---------------------------------------------------------------------------
// The hook.
// ---------------------------------------------------------------------------

// Fallback 1-in-3 slow-frame resting (25.5..=35.0 ms) used when unified slow-frame resting (`REST_SLOW_EVEN`) is off.
const WIDE_SLOW_FALLBACK: bool = true;
const WIDE_SLOW_FLOOR_US: u64 = 25_500;
const WIDE_SLOW_CEIL_US: u64 = 35_000;
const WIDE_SLOW_MIN_TRACED: u8 = 2;

struct WideSlow {
    last_us: Option<u64>,
    ema_us: u64,
    traced_since: u8,
}

impl WideSlow {
    const fn new() -> WideSlow {
        WideSlow { last_us: None, ema_us: 0, traced_since: 0 }
    }

    fn step(&mut self, now_us: u64, enabled: bool, calm_or_blocked: bool, step: Step) -> (Step, bool) {
        let dt_us = self.last_us.replace(now_us).map_or(u64::MAX, |last| now_us.saturating_sub(last));
        if dt_us == 0 || dt_us >= PAUSE_US {
            (self.ema_us, self.traced_since) = (0, 0);
            return (step, false);
        }
        self.ema_us = if self.ema_us == 0 { dt_us } else { (self.ema_us * 7 + dt_us) / 8 };
        if step == Step::Rests {
            self.traced_since = 0;
            return (step, false);
        }
        let can_rest = WIDE_SLOW_FALLBACK
            && enabled
            && !calm_or_blocked
            && step == Step::Calm
            && dt_us > WIDE_SLOW_FLOOR_US
            && dt_us <= WIDE_SLOW_CEIL_US
            && self.ema_us <= WIDE_SLOW_CEIL_US
            && self.traced_since >= WIDE_SLOW_MIN_TRACED;
        if can_rest {
            self.traced_since = 0;
            return (Step::Rests, true);
        }
        self.traced_since = self.traced_since.saturating_add(1);
        (step, false)
    }
}
// End of fallback 1-in-3 slow-frame resting.

/// What the frames before leave for the next: here, and for the reflections ([`super::mirror_rest`]), which have one of their own.
pub(super) struct State {
    beat: Beat,
    view: View,
    counted: Counted,
    wide_slow: WideSlow,
    wide_slow_on: bool,
    wide_slow_rested: bool,
    /// Full 63 px border-fill ceiling (`WIDE_FILLS / width`) within which soft cumulative drift may yield 1 frame off `Caches` (`0.0`: off).
    wide_hard_together: f32,
    wide_yielded: bool,
    /// The last frame rested, and by [`STRICT`] it would have been traced for the view.
    wider: bool,
    /// When a frame was traced last, and for how long the probes rest behind one if they go slowly ([`slowly`]; none: [`Beat`] says when).
    traced_us: u64,
    slow_us: Option<u64>,
    /// Whether `slow_us` may continue resting below 40 real fps (`PROBES_SLOW`: true; `motion_rest`: false).
    slow_below_40: bool,
    /// Next aligned turn for `probes_slow` while [`beats::even`] is on, and whether that part is active in this frame.
    slow_due_us: u64,
    even: bool,
    /// Stage on the update thread queried via [`beats::busy_for`] once `self.beat.frame` has updated `took_us`, and its cached result.
    defer_stage: Option<beats::Stage>,
    defer_busy: bool,
    /// When our own light without rays was worked out last ([`State::light_rests_in`]), and its common-period turn while [`beats::even`] is on.
    light_us: u64,
    light_turn: Turn,
    /// Where the camera stood then, and whether the last frame was traced.
    light_at: Option<Axis>,
    was_traced: bool,
    /// Optional driving-speed rule and room/lightning wakeup deadline (microseconds).
    drive_rule: Option<Rule>,
    wake_until_us: u64,
    /// Target refresh period for the beat path (`PERIOD_US` by default; stretched smoothly up to `FAST_PERIOD_US` by `MIRROR_DRY_AT_SPEED`).
    period_us: u64,
}

/// (Half a period behind the light caches: at 60 frames a second the two take turns.)
static STATE: Mutex<State> = Mutex::new(State::new(16_667));
static BODY: AtomicUsize = AtomicUsize::new(0);
static PLACED: OnceLock<Title> = OnceLock::new();
/// Frames since the last line, by [`Step`].
static FRAMES: [AtomicU64; STEPS] = [const { AtomicU64::new(0) }; STEPS];
/// And those in which the title does not trust the frame before, and those in which nothing of ours could show it again ([`passes::ready`]).
static WHY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Since the last line: frames with a camera before them, what they brought new at an edge together and at the most (millionths of the picture), and frames
/// that rested by a wider rule than [`STRICT`] alone.
static EDGE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Set by [`super::probe_rest`] when the camera crosses an indoor/outdoor threshold (`Moved::Crossed`) or changes building/room (`Moved::Elsewhere`).
static ROOM_CROSSED: AtomicBool = AtomicBool::new(false);
/// Soft speed ramp stretching rays-on driving gathering from 30 Hz (`PERIOD_US`) to 20 Hz (`FAST_PERIOD_US`) above 9 m/s.
struct GatherPace {
    last_us: Option<u64>,
    engaged: bool,
    factor: f32,
}

impl GatherPace {
    const fn new() -> GatherPace {
        GatherPace { last_us: None, engaged: false, factor: 0.0 }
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
            if speed <= PACE_DISENGAGE_MPS {
                self.engaged = false;
            }
        } else if speed >= PACE_ENGAGE_MPS {
            self.engaged = true;
        }
        self.factor = if self.engaged {
            (self.factor + dt_s / PACE_RAMP_IN_S).min(1.0)
        } else {
            let out_s = if speed < PACE_CRASH_MPS { PACE_CRASH_OUT_S } else { PACE_RAMP_OUT_S };
            (self.factor - dt_s / out_s).max(0.0)
        };
        (self.factor, self.engaged)
    }

    fn period_us(factor: f32) -> u64 {
        let t = factor.clamp(0.0, 1.0);
        PERIOD_US + (((FAST_PERIOD_US - PERIOD_US) as f32) * t).round() as u64
    }
}

static GATHER_PACE_STATE: Mutex<GatherPace> = Mutex::new(GatherPace::new());
/// Driving-rule telemetry since the last log line: `[frames_on, frames_driving, rested_driving, room_wakes, speed_sum_cmps, speed_max_cmps]`.
static DRIVE_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Telemetry for [`GATHER_PACE`] since the last log line: `[frames_on, frames_fast, rested_fast, rested_slow_turn, room_wakes, peak_cm_s]`.
static PACE_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Telemetry for [`SKY_WITH_REST`] since the last log line: `[gather_on, gather_rested, mirror_on, mirror_rested, meter_kept, guard_held]`.
static SKY_REST_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Telemetry for [`GATHER_1440_REST`] since the last log line: `[frames_on, rested_driving, prefilter_skipped]`.
static GATHER_1440_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Notes one rested RT `CS_ScreenProbes_PrefilterRadianceMips` (`17e736204a05a105`) skipped by [`GATHER_1440_REST`].
pub(crate) fn note_prefilter_rested_rays() {
    GATHER_1440_COUNTS[2].fetch_add(1, Relaxed);
}

/// Telemetry for [`GATHER_WIDE_REST`] since the last log line: `[frames_on, wide_fill_frames, slow_rested, normal_rested]`.
static WIDE_REST_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Frames where soft cumulative border drift yielded 1 frame off `Caches` within the 63 px 6-ring fill.
static WIDE_YIELDED: AtomicU64 = AtomicU64::new(0);
/// Telemetry for [`GATHER_REST_RR`] since the last log line: `[frames_rr_on, rested_rr, held_raw]`.
static RR_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Notes one reflection frame where [`SKY_WITH_REST`] allowed resting beside `SKY_LIGHT` or `REFLECT_SKY`.
pub(super) fn note_sky_mirror_rest(rested: bool) {
    SKY_REST_COUNTS[2].fetch_add(1, Relaxed);
    if rested {
        SKY_REST_COUNTS[3].fetch_add(1, Relaxed);
    }
}

/// Notes one rested opaque reflection pass where `Part::SkyMeter` was skipped to keep the last traced frame's `points[SKY_SAID].x`.
pub(crate) fn note_sky_meter_kept() {
    SKY_REST_COUNTS[4].fetch_add(1, Relaxed);
}

/// Notes one rested screen-probe resolve pass where `RaiseOpen` omitted `GUARDS` so `SKY_GUARD` does not compound across rested frames.
pub(crate) fn note_sky_guard_held() {
    SKY_REST_COUNTS[5].fetch_add(1, Relaxed);
}

/// Notes a genuine room or indoor/outdoor crossing so driving, `motion_rest` or `probes_slow` rests wake for one traced frame.
pub(super) fn crossed_room() {
    ROOM_CROSSED.store(true, Relaxed);
}

unsafe extern "system" fn gathers() {
    if let Some(&title) = PLACED.get() {
        // SAFETY: we stand in for a function of the update's, on its thread.
        unsafe { frame(title) };
    }
    // SAFETY: what the detour left of the function this stands in for, which has no arguments.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn()>(BODY.load(Acquire))() };
}

/// For our own light without rays, which hears of no cut itself: when the last frame was, and until when it is not to go by the frame before (microseconds).
static LAST_US: AtomicU64 = AtomicU64::new(0);
static ANEW_UNTIL_US: AtomicU64 = AtomicU64::new(0);

/// Until when a frame at `now_us` has that begin anew, if it does: behind a cut, a jump of the clock or a pause (a load), as long as nothing rests behind one.
fn begins_our_light_anew(cut: bool, last_us: u64, now_us: u64) -> Option<u64> {
    (cut || now_us.saturating_sub(last_us) >= PAUSE_US).then_some(now_us + CALM_US)
}

/// Whether our own light around may take half of its points from the frame before (`render/estimate.rs`, `gathers_half`): not in a cutscene, whose cuts would
/// show the light of the place before, and not behind a cut. (Of a cut it is known only where this part is in place, as with the word that asks for both.)
pub(crate) fn our_light_goes_on() -> bool {
    !crate::script_watch::cutscene_plays() && beats::now_us() >= ANEW_UNTIL_US.load(Relaxed)
}

/// # Safety
/// On the thread of the title's update, before the title counts the frame.
unsafe fn frame(title: Title) {
    let now_us = beats::now_us();
    // SAFETY: by contract; questions the title asks there itself.
    let cut = unsafe { title.says(CUT) || title.says(TIME_JUMPS) };
    if let Some(until) = begins_our_light_anew(cut, LAST_US.swap(now_us, Relaxed), now_us) {
        ANEW_UNTIL_US.store(until, Relaxed);
    }
    // SAFETY: by contract; the title's own data.
    let refused = unsafe { title.read::<u8>(REFUSED) != 0 || title.read::<i32>(REFUSED_FOR) > 1 };
    let ready = passes::ready();
    WHY[0].fetch_add(refused.into(), Relaxed);
    WHY[1].fetch_add((!ready).into(), Relaxed);
    let crossed = ROOM_CROSSED.swap(false, Relaxed);
    // SAFETY: by contract.
    let (step, light, wider, unseen, even) = unsafe {
        let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
        // (Held off in its turn it does not work, but that is no cut: behind one nothing rests for two seconds, longer than a turn is.)
        let sky = REFLECT_SKY.is_in_place() || SKY_LIGHT.is_in_place();
        let sky_rest_asked = sky && SKY_WITH_REST.is_asked_for();
        let (asked, works) = (
            GATHER_REST_RAYLESS.is_asked_for(),
            GATHER_REST.works() && GATHER_REST_RAYLESS.works() && (!sky_rest_asked || SKY_WITH_REST.works()),
        );
        let rayless = may_rest_without_rays_with(asked, sky, sky_rest_asked);
        let rays = crate::render::finds_with_rays();
        let even = beats::even();
        state.stands_at(beats::place_for(Three::Gather, works && (rays || rayless) && !passes::blocked_by_rr()));
        let rr_making = passes::rr_making();
        let rr_raw = rr_making && passes::rr_raw();
        let explicit_slow = slowly(rayless, rays);
        let motion = if rayless && !rays && explicit_slow.is_none() { super::motion_rest::factor() } else { 0.0 };
        let slow_us = explicit_slow.or_else(|| (motion > 0.0).then(|| super::motion_rest::gather_pace_us(motion)));
        state.goes(slow_us);
        state.set_slow_below_40(explicit_slow.is_some());
        state.set_even(even);
        state.set_defer_stage(beats::Stage::Gather);
        // Under Ray Reconstruction, keep strict 30 Hz + STRICT edge bounds (no 20 Hz pace stretch or wide border fill).
        let drive = if rr_making { None } else { gather_drive_rule(rays) };
        let pace_asked = rays && !rr_making && GATHER_PACE.is_asked_for();
        let pace_rule = if rr_making { None } else { gather_pace_rule(rays) };
        let pace_on = pace_rule.is_some();
        let (pace_factor, pace_engaged, pace_speed) = if pace_asked {
            let blocked = !pace_on
                || refused
                || !ready
                || cut
                || crossed
                || crate::script_watch::cutscene_plays()
                || super::is_looked_at_closely()
                || super::is_aiming();
            let speed = crate::render::samplers::camera_speed_mps();
            let (factor, engaged) = GATHER_PACE_STATE.lock().unwrap_or_else(PoisonError::into_inner).step(now_us, speed, blocked);
            (factor, engaged, speed)
        } else {
            (0.0, false, 0.0)
        };
        let still_us = if rays && !rr_making && super::motion_rest::still_active() { FAST_PERIOD_US } else { PERIOD_US };
        let gather_period = GatherPace::period_us(pace_factor).max(still_us);
        state.set_period_us(gather_period);
        // With rays ON and Mirrors resting (`!rr_making`), 0 / 1/3 / 2/3 spacing keeps Gather 11.1 ms from Caches and Mirrors on the 30 Hz grid;
        // when Gather stretches toward 20 Hz (`gather_period > PERIOD_US`), `gather_period / 2` (25 ms) puts Gather maximally opposite 50 ms Caches (0 ms).
        // Under Ray Reconstruction (`rr_making`) or rayless (`ESTIMATE_REST` at 1/3), HALF_US keeps Gather opposite Caches.
        let gather_place = if !even || !rays || rr_making {
            beats::HALF_US
        } else if gather_period > PERIOD_US {
            gather_period / 2
        } else {
            gather_period / 3
        };
        state.set_place(gather_place);
        let wide_blocked = refused
            || !ready
            || cut
            || crossed
            || crate::script_watch::cutscene_plays()
            || super::is_looked_at_closely()
            || super::is_aiming();
        let wide_on = rays && !rr_making && GATHER_WIDE_REST.on();
        let wide_shader = wide_on && crate::render::gather_quarter::wide_fill_ready();
        let prev_strict_unseen = if state.view.told { state.view.unseen } else { 0.0 };
        let wide_budget = wide_budget_active(
            wide_shader,
            wide_blocked,
            pace_engaged || pace_factor > 0.0,
            prev_strict_unseen,
            state.view.settles_in == 0,
        );
        // Unified slow-frame resting (`REST_SLOW_EVEN`) owns frames from 25.5 ms on; the `WideSlow` fallback yields while it is on.
        state.set_wide_slow(wide_on && !REST_SLOW_EVEN.on());
        let mut hard_together = 0.0f32;
        let eff_drive = pace_rule.or(drive).map(|rule| {
            if rays {
                let (fitted, hard) = within_fill_gather_drive(rule, wide_budget);
                if wide_budget {
                    hard_together = hard;
                }
                fitted
            } else {
                rule
            }
        });
        state.set_wide_hard_together(hard_together);
        state.drive_with(eff_drive);
        let woke = crossed && (eff_drive.is_some() || motion > 0.0 || explicit_slow.is_some());
        if crossed {
            state.wake_for_room(now_us);
        }
        let rule = if explicit_slow.is_some() {
            SLOW
        } else if motion > 0.0 {
            super::motion_rest::gather_rule(motion)
        } else if rr_making {
            STRICT
        } else {
            walk(false).or_else(turn).or_else(|| pace_on.then(|| within_fill_gather_turn(TURN, wide_budget))).unwrap_or_else(rule)
        };
        let step = state.frame(title, works, refused || !ready, (COUNT, APART), rule, [rayless, beats::common()]);
        if rays && rr_making && GATHER_REST_RR.is_asked_for() {
            if rr_raw {
                RR_COUNTS[2].fetch_add(1, Relaxed);
            } else if GATHER_REST_RR.works() {
                RR_COUNTS[0].fetch_add(1, Relaxed);
                if step == Step::Rests {
                    RR_COUNTS[1].fetch_add(1, Relaxed);
                }
            }
        }
        if wide_on {
            WIDE_REST_COUNTS[0].fetch_add(1, Relaxed);
            WIDE_REST_COUNTS[1].fetch_add(u64::from(wide_budget), Relaxed);
            if state.wide_slow_rested {
                WIDE_REST_COUNTS[2].fetch_add(1, Relaxed);
            } else if step == Step::Rests {
                WIDE_REST_COUNTS[3].fetch_add(1, Relaxed);
            }
            if state.wide_yielded && step == Step::Rests {
                WIDE_YIELDED.fetch_add(1, Relaxed);
            }
        }
        if sky_rest_asked && SKY_WITH_REST.works() {
            SKY_REST_COUNTS[0].fetch_add(1, Relaxed);
            if step == Step::Rests {
                SKY_REST_COUNTS[1].fetch_add(1, Relaxed);
            }
        }
        if rays && GATHER_1440_REST.on() {
            GATHER_1440_COUNTS[0].fetch_add(1, Relaxed);
            if state.is_driving() && step == Step::Rests {
                GATHER_1440_COUNTS[1].fetch_add(1, Relaxed);
            }
        }
        if drive.is_some() {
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
        if pace_on {
            PACE_COUNTS[0].fetch_add(1, Relaxed);
            if pace_engaged || pace_factor > 0.0 {
                let cmps = (pace_speed.max(0.0) * 100.0) as u64;
                PACE_COUNTS[1].fetch_add(1, Relaxed);
                PACE_COUNTS[2].fetch_add(u64::from(step == Step::Rests), Relaxed);
                PACE_COUNTS[5].fetch_max(cmps, Relaxed);
            } else if !state.is_driving() && step == Step::Rests && state.rested_wider() {
                PACE_COUNTS[3].fetch_add(1, Relaxed);
            }
            if woke {
                PACE_COUNTS[4].fetch_add(1, Relaxed);
            }
        }
        (step, state.light_rests_in(now_us, step, even), state.rested_wider(), state.unseen(), even)
    };
    passes::frame(step == Step::Rests, light);
    beats::chose(Who::Gather, step);
    beats::note_due(beats::Stage::Gather, step);
    beats::note_slow_rest(Three::Gather, step == Step::Rests);
    if even && ESTIMATE_REST.is_in_place() && ESTIMATE_REST.works() {
        beats::chose_estimate(!light, step);
    }
    FRAMES[step as usize].fetch_add(1, Relaxed);
    if let Some(unseen) = unseen {
        let millionths = (unseen * 1e6) as u64;
        EDGE[0].fetch_add(1, Relaxed);
        EDGE[1].fetch_add(millionths, Relaxed);
        EDGE[2].fetch_max(millionths, Relaxed);
    }
    EDGE[3].fetch_add(wider.into(), Relaxed);
}

/// Whether the light around, or what is mirrored, may rest in a run without ray tracing: where its own part says so, and nothing of ours tells the sky by
/// the light these passes leave (in a frame at rest that is the light we wrote ourselves the frame before).
pub(super) fn may_rest_without_rays(asked: bool, sky_is_told: bool) -> bool {
    asked && !sky_is_told
}

/// Whether the light around, or what is mirrored, may rest without ray tracing when `sky_is_told` (`SKY_LIGHT` or `REFLECT_SKY`) is in place and
/// `sky_with_rest` ([`SKY_WITH_REST`]) is asked for.
pub(super) fn may_rest_without_rays_with(asked: bool, sky_is_told: bool, sky_with_rest: bool) -> bool {
    may_rest_without_rays(asked, sky_is_told && !sky_with_rest)
}

/// Whether soft cumulative border drift (`carried > rule.together` with `settles_in == 0`, no fast turn/flick/room wake) may yield 1 frame off
/// `Caches` so `Caches + Gather` never stack on one frame while the 63 px 6-ring rested shader still covers the border strip.
fn should_yield_soft_drift(kind: TurnKind, wake: bool, eligible: bool, caches_ran: bool, carried: f32, hard_together: f32) -> bool {
    !wake && kind == TurnKind::SoftCarried && eligible && caches_ran && hard_together > 0.0 && carried <= hard_together
}

/// Whether what the title keeps of the frames before counts as new: behind a cut or a jump of the clock, and without rays, unless `rayless` says that a
/// run without them may rest.
fn begins_anew(cut: bool, jumps: bool, rays: bool, rayless: bool) -> bool {
    cut || jumps || !(rays || rayless)
}

impl State {
    /// `behind_us`: see [`Beat::new`].
    pub(super) const fn new(behind_us: u64) -> State {
        State {
            beat: Beat::new(behind_us),
            view: View::new(),
            counted: Counted { whole: None },
            wide_slow: WideSlow::new(),
            wide_slow_on: false,
            wide_slow_rested: false,
            wide_hard_together: 0.0,
            wide_yielded: false,
            wider: false,
            traced_us: 0,
            slow_us: None,
            slow_below_40: true,
            slow_due_us: 0,
            even: false,
            defer_stage: None,
            defer_busy: false,
            light_us: 0,
            light_turn: Turn { due_us: 0 },
            light_at: None,
            was_traced: false,
            drive_rule: None,
            wake_until_us: 0,
            period_us: PERIOD_US,
        }
    }

    /// Said before [`State::frame`]: whether [`GATHER_WIDE_REST`]'s strikable slow-frame fallback is armed.
    fn set_wide_slow(&mut self, on: bool) {
        self.wide_slow_on = on;
    }

    /// Said before [`State::frame`]: 63 px border-fill ceiling within which soft cumulative drift may yield 1 frame off `Caches`.
    fn set_wide_hard_together(&mut self, hard: f32) {
        self.wide_hard_together = hard;
    }

    /// Sets the target refresh period used when `slow_us` is `None` (clamped at or above `PERIOD_US`).
    pub(super) fn set_period_us(&mut self, period_us: u64) {
        self.period_us = period_us.max(PERIOD_US);
    }

    /// Said before [`State::frame`]: rule used while `render/samplers.rs::camera_speed_mps() >= DRIVE_SPEED_MPS`.
    pub(super) fn drive_with(&mut self, rule: Option<Rule>) {
        self.drive_rule = rule;
    }

    /// Holds full-rate tracing for [`ROOM_WAKE_US`] on an indoor/outdoor crossing, room change or lightning flash.
    pub(super) fn wake_for_room(&mut self, now_us: u64) {
        self.wake_until_us = self.wake_until_us.max(now_us.saturating_add(ROOM_WAKE_US));
    }

    /// Whether the last frame used its driving-speed rule.
    pub(super) fn is_driving(&self) -> bool {
        self.view.driving
    }

    /// Shared camera speed observed in the last frame (m/s).
    pub(super) fn speed_mps(&self) -> f32 {
        self.view.speed_mps
    }

    /// Said before [`State::frame`]: see [`slowly`].
    fn goes(&mut self, slow_us: Option<u64>) {
        self.slow_us = slow_us;
    }

    /// Said before [`State::frame`]: whether `slow_us` may rest below 40 real fps (`PROBES_SLOW`: true; `motion_rest`: false).
    fn set_slow_below_40(&mut self, ok: bool) {
        self.slow_below_40 = ok;
    }

    /// Said before [`State::frame`]: whether [`beats::even`] keeps `probes_slow` on [`beats::HALF_US`] in the common period.
    pub(super) fn set_even(&mut self, even: bool) {
        self.even = even;
    }

    /// Said before [`State::frame`]: stage queried via [`beats::busy_for`] once `beat.frame` has recorded the current frame's `took_us`.
    pub(super) fn set_defer_stage(&mut self, stage: beats::Stage) {
        self.defer_stage = Some(stage);
    }

    /// Sets where in the common period this [`Beat`]'s turns lie (see [`Beat::set_place`]).
    pub(super) fn set_place(&mut self, place_us: u64) {
        self.beat.set_place(place_us);
    }

    /// Whether the points of our own light without rays rest in a frame that does `step` (`ESTIMATE_REST`), by the legacy rule alone.
    #[cfg(test)]
    fn light_rests(&mut self, now_us: u64, step: Step) -> bool {
        self.light_rests_in(now_us, step, false)
    }

    /// Whether the points of our own light without rays rest in a frame that does `step` (`ESTIMATE_REST`). Without `even`, they take turns with the probes
    /// via `behind_traced`. With `even` ([`beats::even`]), they run on [`beats::THIRD_US`] in the common period and defer one frame if `step == Step::Due`
    /// unless overdue by [`beats::HALF_US`], keeping all movement, turn and calm guards.
    fn light_rests_in(&mut self, now_us: u64, step: Step, even: bool) -> bool {
        let behind_traced = std::mem::replace(&mut self.was_traced, step != Step::Rests);
        let at = self.view.before.map(|eye| eye.place);
        let gone = at.zip(self.light_at).is_some_and(|(now, then)| !within(now, then, LIGHT_GOES));
        if !even {
            let free = step == Step::Due || step == Step::Rests && !behind_traced;
            let rests = free && !gone && self.view.strict_in == 0 && now_us + SOON_US < self.light_us + PERIOD_US;
            if !rests {
                (self.light_us, self.light_at) = (now_us, at);
            }
            return rests;
        }
        let must = !matches!(step, Step::Due | Step::Rests) || gone || self.view.strict_in != 0;
        let defer = !must
            && step == Step::Due
            && now_us < self.light_turn.due_us.saturating_add(beats::HALF_US)
            && now_us < self.light_us.saturating_add(PERIOD_US + beats::THIRD_US);
        let runs = !defer && self.light_turn.runs(must, now_us);
        if runs {
            if self.light_turn.due_us % PERIOD_US != beats::THIRD_US {
                self.light_turn.due_us = beats::next_place(now_us, beats::THIRD_US);
            }
            (self.light_us, self.light_at) = (now_us, at);
        }
        !runs
    }

    /// What the frame at `now_us` does where the probes go slowly, without common-period alignment.
    #[cfg(test)]
    fn choose_slowly(&self, now_us: u64, works: bool, turns: bool, period_us: u64) -> Step {
        self.choose_slowly_in(now_us, works, turns, period_us, false)
    }

    /// What the frame at `now_us` does where the probes go slowly. `turns`: too much is new in the picture since the last one that was traced. `aligned`:
    /// [`beats::even`] keeps due turns on [`beats::HALF_US`] in the common period.
    fn choose_slowly_in(&self, now_us: u64, works: bool, turns: bool, period_us: u64, aligned: bool) -> Step {
        let due_us = if aligned { self.slow_due_us } else { self.traced_us.saturating_add(period_us) };
        if !works {
            Step::Held
        } else if if self.slow_below_40 { self.beat.is_calm(now_us) } else { !self.beat.may_rest(now_us) } {
            Step::Calm
        } else if turns {
            Step::Lamp
        } else if now_us + SOON_US >= due_us {
            if aligned && self.defer_busy && now_us < due_us.saturating_add(PERIOD_US + 4_000) {
                Step::Rests
            } else {
                Step::Due
            }
        } else {
            Step::Rests
        }
    }

    /// Advances `slow_due_us` behind a traced frame while [`beats::even`] aligns `probes_slow` to [`beats::HALF_US`] (stepping smoothly during the `motion_rest` ramp).
    fn advance_slow(&mut self, now_us: u64, step: Step, period_us: u64) {
        if period_us > PERIOD_US && period_us < 2 * PERIOD_US {
            let next = self.slow_due_us.saturating_add(period_us);
            self.slow_due_us = if step == Step::Due && next >= now_us.saturating_add(beats::HALF_US) {
                next
            } else {
                now_us.saturating_add(period_us)
            };
            return;
        }
        let step_us = ((period_us + beats::HALF_US) / PERIOD_US).max(1) * PERIOD_US;
        let next = self.slow_due_us.saturating_add(step_us);
        self.slow_due_us = if step == Step::Due && self.slow_due_us % PERIOD_US == beats::HALF_US && next >= now_us.saturating_add(beats::HALF_US) {
            next
        } else {
            beats::next_slow_place(now_us, beats::HALF_US, period_us)
        };
    }

    /// Whether the last frame rested by a wider rule than [`STRICT`] alone.
    pub(super) fn rested_wider(&self) -> bool {
        self.wider
    }

    /// How many frames remain in the view-turn settling window after the last frame (0: steady).
    pub(super) fn settles_in(&self) -> u32 {
        self.view.settles_in
    }

    /// Said before [`State::frame`]: see [`Beat::stands_at`].
    pub(super) fn stands_at(&mut self, place: Option<Place>) {
        self.beat.stands_at(place);
    }

    /// How much of the last frame's picture was new at an edge. `None`: there were no two cameras to tell by.
    pub(super) fn unseen(&self) -> Option<f32> {
        self.view.told.then_some(self.view.unseen)
    }

    /// Whether the frame rests, and its number. `refuses`: what the title keeps of the frames before is not to be used, or nothing can rest. `count`: where the
    /// title counts, and how far off a frame at rest is. `rule`: how much new edge starts a pause and how long that lasts. `rayless`: without ray tracing
    /// it may rest too ([`may_rest_without_rays`]). `common`: its turns lie in the period that all share ([`beats`]).
    ///
    /// # Safety
    /// On the thread of the title's update, before the title counts the frame.
    pub(super) unsafe fn frame(&mut self, title: Title, works: bool, refuses: bool, (count, apart): (usize, u32), rule: Rule, [rayless, common]: [bool; 2]) -> Step {
        let now_us = beats::now_us();
        // SAFETY: by contract; questions the title asks there itself, and its own data.
        let (anew, eye, counted) = unsafe { (begins_anew(title.says(CUT), title.says(TIME_JUMPS), title.says(RAYS), rayless), Eye::of(title), title.read::<u32>(count)) };
        self.beat.frame(now_us, anew || refuses);
        if let Some(stage) = self.defer_stage {
            self.defer_busy = beats::busy_for(stage, self.beat.took_us(), self.period_us);
        }
        let speed = if self.drive_rule.is_some() { crate::render::samplers::camera_speed_mps() } else { 0.0 };
        let wake = now_us < self.wake_until_us;
        let turn_kind = self.view.turn_kind_at(eye, rule, self.drive_rule, speed);
        let soft_yield = should_yield_soft_drift(
            turn_kind,
            wake,
            self.defer_stage == Some(beats::Stage::Gather) && self.even && !self.beat.is_calm(now_us),
            beats::caches_ran_this_frame(),
            self.view.carried,
            self.wide_hard_together,
        );
        self.wide_yielded = soft_yield;
        let turns = wake || match turn_kind {
            TurnKind::Hard => true,
            TurnKind::SoftCarried => !soft_yield,
            TurnKind::None => false,
        };
        let works = works && !crate::script_watch::cutscene_plays();
        // While `REST_SLOW_EVEN` / slow rotation owns this frame, obey its single-slot cycle so rayless `motion_rest`/`probes_slow` never double-rests.
        let raw_step = match self.slow_us {
            Some(period_us) if !self.beat.goes_slowly() => self.choose_slowly_in(now_us, works, turns, period_us, self.even),
            _ => self.beat.choose_in_with_busy(now_us, works, Change::Nothing, turns, common, self.period_us, self.even && self.defer_busy),
        };
        // Fallback 1-in-3 slow-frame resting (inactive while `REST_SLOW_EVEN` is on).
        let calm_or_blocked = self.beat.is_calm(now_us) || !works || turns || self.slow_us.is_some();
        let (step, wide_slow_rested) = self.wide_slow.step(now_us, self.wide_slow_on, calm_or_blocked, raw_step);
        self.wide_slow_rested = wide_slow_rested;
        if step != Step::Rests {
            self.view.traced();
            self.traced_us = now_us;
            if let Some(period_us) = self.slow_us.filter(|_| self.even) {
                self.advance_slow(now_us, step, period_us);
            }
        }
        self.wider = step == Step::Rests && self.view.strict_in > 0;
        let before = self.counted.before(counted, step == Step::Rests, apart);
        if before != counted {
            // SAFETY: by contract.
            unsafe { title.write(count, before) };
        }
        step
    }
}

/// For the log: in how many frames since the last time the rays were traced, and why.
pub(crate) fn line() -> Option<String> {
    let [due, held, calm, turned, rests] = [0, 1, 2, 3, 4].map(|n: usize| FRAMES[n].swap(0, Relaxed));
    let ran = due + held + calm + turned;
    let [untrusted, unready] = WHY.each_ref().map(|n| n.swap(0, Relaxed));
    let [told, sum, most, wider] = EDGE.each_ref().map(|n| n.swap(0, Relaxed));
    (PLACED.get().is_some() && ran + rests > 0).then(|| {
        format!(
            "the light the rays gather: traced in {ran} of {} frames ({due} at their turn, {calm} in a slow frame, within two seconds of a load or a cut, or where it \
             cannot rest, {turned} while the view turned, {held} held off or in a cutscene), and shown again in {rests}; the title did not trust the frame before in \
             {untrusted}, and nothing was there to show it with in {unready}{}",
            ran + rests,
            edge_said(told, sum, most, wider)
        )
    })
}

/// For the log: how often [`GATHER_DRIVE`] was active at driving speed and rested.
pub(crate) fn drive_line() -> Option<String> {
    let [on, driving, rested, wakes, sum_cmps, max_cmps] = DRIVE_COUNTS.each_ref().map(|n| n.swap(0, Relaxed));
    format_drive_line("gather_drive", on, driving, rested, wakes, sum_cmps, max_cmps)
}

/// For the log: how often [`GATHER_REST_RR`] rested screen-probe gathering under Ray Reconstruction.
pub(crate) fn rr_line() -> Option<String> {
    format_rr_line(RR_COUNTS.each_ref().map(|n| n.swap(0, Relaxed)))
}

fn format_rr_line([on, rested, held_raw]: [u64; 3]) -> Option<String> {
    (on > 0 || held_raw > 0).then(|| {
        format!(
            "gather_rest_rr: rested in {rested} of {on} frames with Ray Reconstruction (held for raw reflections in {held_raw}; XIAOHU_NATIVE_PC_GATHER_REST_RR=0: not)"
        )
    })
}

/// For the log: how often [`GATHER_WIDE_REST`] widened the shared `within_fill_px` budget (63 px), yielded soft drift off `Caches`, or rested in `25.5..=35.0 ms`.
pub(crate) fn wide_rest_line() -> Option<String> {
    format_wide_rest_line_with_yields(WIDE_REST_COUNTS.each_ref().map(|n| n.swap(0, Relaxed)), WIDE_YIELDED.swap(0, Relaxed))
}

#[cfg(test)]
fn format_wide_rest_line(counts: [u64; 4]) -> Option<String> {
    format_wide_rest_line_with_yields(counts, 0)
}

fn format_wide_rest_line_with_yields([on, wide_fill, slow_rested, normal_rested]: [u64; 4], yielded: u64) -> Option<String> {
    (on > 0).then(|| {
        let narrow = on.saturating_sub(wide_fill);
        if yielded > 0 {
            format!(
                "gather_wide_rest: {on} frames ({wide_fill} at 58px same-surface, {narrow} at 31px, {slow_rested} rested in 25.5..35 ms, {normal_rested} normal rests, {yielded} yielded off caches; XIAOHU_NATIVE_PC_GATHER_WIDE_REST=0: not)"
            )
        } else {
            format!(
                "gather_wide_rest: {on} frames ({wide_fill} at 58px same-surface, {narrow} at 31px, {slow_rested} rested in 25.5..35 ms, {normal_rested} normal rests; XIAOHU_NATIVE_PC_GATHER_WIDE_REST=0: not)"
            )
        }
    })
}

/// For the log: how often [`GATHER_PACE`] softened rays-on gathering toward 20 Hz at speed or rested standing/walking turns.
pub(crate) fn pace_line() -> Option<String> {
    format_pace_line(PACE_COUNTS.each_ref().map(|n| n.swap(0, Relaxed)))
}

fn format_gather_1440_line([on, rested_driving, prefilter]: [u64; 3]) -> Option<String> {
    (on > 0 || prefilter > 0).then(|| {
        format!(
            "gather_1440_rest: driving rested in {rested_driving}/{on} frames, prefilter mips skipped {prefilter} on rested RT frames (XIAOHU_NATIVE_PC_GATHER_1440_REST=0: not)"
        )
    })
}

/// For the log: [`GATHER_1440_REST`] telemetry (`render/hooks.rs`).
pub(crate) fn gather_1440_line() -> Option<String> {
    format_gather_1440_line(GATHER_1440_COUNTS.each_ref().map(|n| n.swap(0, Relaxed)))
}

fn format_pace_line([on, fast, rested_fast, rested_slow, wakes, peak_cm_s]: [u64; 6]) -> Option<String> {
    (on > 0).then(|| {
        format!(
            "gather_pace: {fast}/{on} frames >=9 m/s toward 20 Hz (rested in {rested_fast}), {rested_slow} rested <6 m/s turning (peak {:.1} m/s, {wakes} room wakes; XIAOHU_NATIVE_PC_GATHER_PACE=0: not)",
            peak_cm_s as f64 / 100.0
        )
    })
}

pub(super) fn format_drive_line(name: &str, on: u64, driving: u64, rested: u64, wakes: u64, sum_cmps: u64, max_cmps: u64) -> Option<String> {
    (on > 0).then(|| {
        let avg_mps = if driving > 0 { sum_cmps as f64 / (driving as f64 * 100.0) } else { 0.0 };
        let max_mps = max_cmps as f64 / 100.0;
        format!("{name}: driving in {driving} of {on} frames (rested in {rested}, room wakes {wakes}; speed avg {avg_mps:.1} m/s, max {max_mps:.1} m/s)")
    })
}

/// For the log: how often [`SKY_WITH_REST`] let rayless gathering and reflections rest beside `SKY_LIGHT` or `REFLECT_SKY`, and how often `sky_meter`
/// and `sky_guard` held their values on rested frames.
pub(crate) fn sky_with_rest_line() -> Option<String> {
    format_sky_with_rest_line(SKY_REST_COUNTS.each_ref().map(|n| n.swap(0, Relaxed)))
}

fn format_sky_with_rest_line([gather_on, gather_rested, mirror_on, mirror_rested, meter_kept, guard_held]: [u64; 6]) -> Option<String> {
    (gather_on > 0 || mirror_on > 0 || meter_kept > 0 || guard_held > 0).then(|| {
        format!(
            "sky_with_rest: gather rested in {gather_rested} of {gather_on} frames, reflections rested in {mirror_rested} of {mirror_on}, \
             sky_meter kept {meter_kept} times, sky_guard rest-held {guard_held} times (XIAOHU_NATIVE_SKY_WITH_REST=0: not)"
        )
    })
}

/// What the line says of the view: how much of the picture a frame brought new at an edge (per cent; the strict rule lets 0.25 rest, a walk's 0.8), and
/// how many frames rested by the walk's rule alone.
fn edge_said(told: u64, sum: u64, most: u64, wider: u64) -> String {
    if told == 0 {
        return String::new();
    }
    let per_cent = |millionths: u64| millionths as f64 / 1e4;
    format!("; a frame brought {:.2} % of the picture new at an edge, {:.2} at the most; {wider} rested by a wider rule alone", per_cent(sum / told), per_cent(most))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if !GATHER_REST.wanted() {
        if GATHER_PACE.wanted() {
            GATHER_PACE.is_not("requires XIAOHU_NATIVE_PC_GATHER_REST=1");
        }
        if GATHER_1440_REST.wanted() {
            GATHER_1440_REST.is_not("requires XIAOHU_NATIVE_PC_GATHER_REST=1");
        }
        if GATHER_WIDE_REST.wanted() {
            GATHER_WIDE_REST.is_not("requires XIAOHU_NATIVE_PC_GATHER_REST=1");
        }
        if GATHER_REST_DEAD.wanted() {
            GATHER_REST_DEAD.is_not("requires XIAOHU_NATIVE_PC_GATHER_REST=1");
        }
        if GATHER_REST_RR.wanted() {
            GATHER_REST_RR.is_not("requires XIAOHU_NATIVE_PC_GATHER_REST=1");
        }
        return;
    }
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if let Some((rva, _)) = CODE.iter().find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
        return GATHER_REST.is_not(&format!("+{rva:#x} is not the code expected"));
    }
    if let Some((place, at, _)) = NAMED_AT.iter().find(|&&(place, at, after)| leads(at, code(at, 4).try_into().unwrap_or_default(), after) != place) {
        return GATHER_REST.is_not(&format!("the code at +{at:#x} does not name +{place:#x}"));
    }
    // SAFETY: by contract; the bytes are compared, and neither function has arguments.
    match unsafe { super::before(base, &GATHERS, gathers as *const () as usize, &BODY, "the light the rays gather") } {
        Ok(()) => {
            passes::asks();
            let _ = PLACED.set(Title(base));
            GATHER_REST.is_there("the rays of the light around are traced 30 times a second, not in every frame, while the view does not turn");
        }
        Err(e) => GATHER_REST.is_not(&e),
    }
}

/// An eye that looks along `yaw` (degrees) from `place`, with the title's axes: for the tests here and of [`super::fog_trails`].
#[cfg(test)]
pub(super) fn looking(yaw: f32, place: Axis) -> Eye {
    let (sine, cosine) = yaw.to_radians().sin_cos();
    let high = 21.5f32.to_radians().tan();
    Eye { axes: [[sine, -cosine, 0.0], [0.0, 0.0, 1.0], [-cosine, -sine, 0.0]], place, half: [high * 16.0 / 9.0, high] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_rays_nothing_rests_unless_its_own_part_says_so_and_nobody_tells_the_sky_by_that_light() {
        // As ever: a cut, a jump of the clock and a run without rays begin anew.
        assert_eq!([begins_anew(false, false, true, false), begins_anew(true, false, true, false), begins_anew(false, true, true, false)], [false, true, true]);
        assert!(begins_anew(false, false, false, false));
        // With the part a run without rays is as one with them, and a cut stays a cut.
        assert!(!begins_anew(false, false, false, true) && begins_anew(true, false, false, true) && begins_anew(false, true, false, true));
        assert!(!begins_anew(false, false, true, true));
        assert_eq!([may_rest_without_rays(false, false), may_rest_without_rays(true, false), may_rest_without_rays(true, true)], [false, true, false]);
        // With SKY_WITH_REST, gathering and reflections may rest alongside SKY_LIGHT / REFLECT_SKY whenever asked; off keeps the old block.
        assert_eq!(
            [
                may_rest_without_rays_with(false, false, false),
                may_rest_without_rays_with(false, true, true),
                may_rest_without_rays_with(true, false, false),
                may_rest_without_rays_with(true, true, false),
                may_rest_without_rays_with(true, true, true),
            ],
            [false, false, true, false, true]
        );
        // Log line omits when idle and reports all four counters when active.
        assert_eq!(format_sky_with_rest_line([0; 6]), None);
        assert_eq!(
            format_sky_with_rest_line([300, 180, 300, 150, 150, 180]).as_deref(),
            Some("sky_with_rest: gather rested in 180 of 300 frames, reflections rested in 150 of 300, sky_meter kept 150 times, sky_guard rest-held 180 times (XIAOHU_NATIVE_SKY_WITH_REST=0: not)")
        );
    }

    /// A view that turns by `degrees` a second at `fps`, without rays and slowly: how many of `frames` were traced, how many of those for the view, and the
    /// most that lay between two.
    fn traced_slowly(fps: u64, degrees: f32, frames: u64) -> (u64, u64, u64) {
        let (mut state, mut counts, mut since, mut most) = (State::new(0), [0; 2], 0, 0);
        for n in 1..=frames {
            let now_us = 10_000_000 + n * 1_000_000 / fps;
            let turns = state.view.turns_by(Some(looking(degrees * n as f32 / fps as f32, [0.0; 3])), SLOW);
            let step = state.choose_slowly(now_us, true, turns, slow_period_us(None));
            since += 1;
            if step != Step::Rests {
                (state.traced_us, most, since) = (now_us, most.max(since), 0);
                state.view.traced();
                counts[usize::from(step == Step::Lamp)] += 1;
            }
        }
        (counts[0] + counts[1], counts[1], most)
    }

    #[test]
    fn without_rays_the_probes_can_go_fifteen_times_a_second_also_while_the_view_turns() {
        // Standing: every fifth frame of 75 (the first of all had no camera before it).
        let (all, for_view, most) = traced_slowly(75, 0.0, 750);
        assert!((149..=152).contains(&all) && for_view <= 1 && most == 5, "{all} {for_view} {most}");
        // At 30 frames a second every second one, where the rule with rays lets none rest.
        assert!((149..=152).contains(&traced_slowly(30, 0.0, 300).0));
        // A slow turn costs nothing more, a quick one has them run for the picture's edge, and never is more than that new without.
        assert!((149..=152).contains(&traced_slowly(75, 30.0, 750).0));
        let (all, for_view, most) = traced_slowly(75, 180.0, 750);
        assert!(all > 250 && all < 500 && for_view > 200 && most <= 3, "{all} {for_view} {most}");
        // Held off or behind a cut they run in every frame.
        let mut state = State::new(0);
        state.traced_us = 1_000_000;
        assert_eq!([false, true].map(|works| state.choose_slowly(1_010_000, works, false, 66_666)), [Step::Held, Step::Rests]);
        state.beat.frame(1_010_000, true);
        assert_eq!([1_010_000, 1_010_000 + CALM_US].map(|now| state.choose_slowly(now, true, false, 66_666)), [Step::Calm, Step::Due]);
        assert_eq!([None, Some(f32::NAN), Some(1.0), Some(10.0), Some(99.0)].map(slow_period_us), [66_666, 66_666, 200_000, 100_000, 33_333]);
    }

    #[test]
    fn our_own_light_takes_turns_with_the_probes_and_does_not_rest_as_long_as_they_do_where_they_go_slowly() {
        let mut state = State::new(0);
        assert_eq!([Step::Lamp, Step::Calm, Step::Held].map(|step| state.light_rests(5_000_000, step)), [false; 3]);
        // At the usual pace, 75 frames a second: once it goes, never in a frame in which they are at their turn, and it rests in no more than two in a row.
        let mut state = State::new(0);
        let due = |n: u64| matches!(n % 5, 0 | 3);
        let rested: Vec<bool> = (0..30).map(|n| state.light_rests(6_000_000 + n * 13_333, if due(n) { Step::Due } else { Step::Rests })).collect();
        assert!((1..30).all(|n| !due(n) || rested[n as usize]), "{rested:?}");
        assert!(rested.windows(3).all(|three| three.contains(&false)) && rested.iter().filter(|rests| **rests).count() >= 17, "{rested:?}");
        // Nor where the camera has gone farther than that light is smooth over.
        let mut state = State::new(0);
        state.view.before = eye(0.0, [0.0; 3]);
        assert!(!state.light_rests(5_000_000, Step::Lamp));
        state.view.before = eye(0.0, [0.3, 0.0, 0.0]);
        assert!(state.light_rests(5_010_000, Step::Due));
        state.view.before = eye(0.0, [0.6, 0.0, 0.0]);
        assert!(!state.light_rests(5_020_000, Step::Due));
        let mut state = State::new(0);
        // Slowly, 75 frames a second: the probes rest in four of five, our light in no more than two in a row.
        state.goes(Some(66_666));
        let rested: Vec<bool> = (0..30).map(|n| state.light_rests(6_000_000 + n * 13_333, if n % 5 == 0 { Step::Due } else { Step::Rests })).collect();
        assert!(rested.windows(3).all(|three| three.contains(&false)) && rested.iter().filter(|rests| **rests).count() >= 12, "{rested:?}");
        // While the view turns it is worked out in every frame.
        state.view.strict_in = 3;
        assert!(!state.light_rests(7_000_000, Step::Rests) && !state.light_rests(7_000_001, Step::Rests));
    }

    /// The title's own step behind ours: one more, in 5 bits or in 16.
    #[test]
    fn traced_frames_are_counted_one_by_one_and_those_at_rest_apart() {
        for mask in [0x1F_u32, 0xFFFF] {
            let (mut counted, mut count) = (Counted { whole: None }, 3u32);
            let mut whole = count;
            for n in 0..200 {
                let rests = match n / 50 {
                    0 => false,
                    1 => n % 3 == 0,
                    2 => n % 2 == 0,
                    _ => n % 3 != 0,
                };
                count = counted.before(count, rests, APART).wrapping_add(1) & mask;
                assert_eq!(count, if rests { whole + APART } else { whole + 1 } & mask, "frame {n}");
                if !rests {
                    whole = count;
                }
            }
        }
    }

    fn eye(yaw: f32, place: Axis) -> Option<Eye> {
        Some(looking(yaw, place))
    }

    fn still(yaw: f32) -> View {
        let mut view = View::new();
        (0..=SETTLES).for_each(|_| _ = view.turns(eye(yaw, [0.0; 3])));
        assert!(!view.turns(eye(yaw, [0.0; 3])));
        view
    }

    #[test]
    fn our_light_begins_anew_behind_a_cut_and_behind_a_load() {
        let now = 10 * CALM_US;
        assert_eq!(begins_our_light_anew(false, now - 16_667, now), None);
        assert_eq!(begins_our_light_anew(true, now - 16_667, now), Some(now + CALM_US));
        // (A load stops the frames. The first frame of a run has none before it, which is one too.)
        assert_eq!([now - PAUSE_US, 0].map(|last| begins_our_light_anew(false, last, now)), [Some(now + CALM_US); 2]);
    }

    #[test]
    fn a_view_that_turns_is_traced_and_one_that_goes_straight_on_may_rest() {
        let mut view = still(20.0);
        // 30 m/s straight on at 60 frames a second, and the slightest sway of the camera.
        for n in 1..120 {
            let far = 0.5 * n as f32;
            let (sine, cosine) = 20f32.to_radians().sin_cos();
            assert!(!view.turns(eye(20.0 + 0.02 * (n % 2) as f32, [far * cosine, far * sine, 0.0])), "{n}");
        }
        // Looking around with 60 degrees a second.
        let mut view = still(20.0);
        assert!((1..30).all(|n| view.turns(eye(20.0 + n as f32, [0.0; 3]))));
        let later: Vec<bool> = (0..SETTLES + 2).map(|_| view.turns(eye(49.0, [0.0; 3]))).collect();
        assert_eq!(later.iter().filter(|turns| **turns).count() as u32, SETTLES - 1);
        assert!(view.turns(None), "what is no camera is not relied on");
        assert!(view.turns(eye(49.0, [0.0; 3])));
    }

    /// A walk with a slow look around: the pan comes on over ten frames, to 12 degrees a second at 60 frames a second, 0.2 m forward a frame.
    fn walked(frames: usize) -> Vec<Option<Eye>> {
        let (mut yaw, mut at) = (0.0f32, [0.0f32; 3]);
        (1..=frames)
            .map(|n| {
                yaw += 0.02 * n.min(10) as f32;
                let (sine, cosine) = yaw.to_radians().sin_cos();
                at = [at[0] + 0.2 * cosine, at[1] + 0.2 * sine, 0.0];
                eye(yaw, at)
            })
            .collect()
    }

    #[test]
    fn at_a_walk_both_go_on_resting_and_a_jolt_or_a_fast_turn_is_traced_at_once() {
        let (light, mirrors) = (walk_rule(None, false), walk_rule(None, true));
        assert_eq!((light.unseen, light.settles, light.uneven), (0.008, 4, 0.004));
        assert!((mirrors.unseen - 0.005).abs() < 1e-6 && mirrors.settles == 6 && (mirrors.uneven - 0.0025).abs() < 1e-6);
        // What somebody says is held between the strict rule's share and 2 %, and the reflections are never below the strict one.
        assert_eq!([walk_rule(Some(0.0), false).unseen, walk_rule(Some(1.0), false).unseen, walk_rule(Some(f32::NAN), false).unseen], [UNSEEN, 0.02, 0.008]);
        assert_eq!(walk_rule(Some(0.003), true).unseen, UNSEEN);
        // The walk: by the strict rule every frame of the steady pan is traced, by the walk's none of them, from its first step on.
        for rule in [light, mirrors] {
            let (mut strict, mut wide) = (still_by(0.0, STRICT), still_by(0.0, rule));
            for (n, eye) in walked(120).into_iter().enumerate() {
                assert!(!wide.turns_by(eye, rule), "a walk, frame {n}, {rule:?}: {}", wide.unseen);
                assert!(n < 10 || strict.turns_by(eye, STRICT), "strict, frame {n}");
                assert!(n < 10 || wide.strict_in > 0, "the strict rule is kept count of beside the other, frame {n}");
            }
            // Out of that pan, looking around with 60 degrees a second is traced in every frame; so is a frame without a camera, and the one behind it.
            let mut yaw = 0.2 * 120.0 - 0.02 * 45.0;
            let at = walked(120).last().unwrap().unwrap().place;
            let mut next = |by: f32| {
                yaw += by;
                eye(yaw, at)
            };
            assert!((0..30).all(|_| wide.turns_by(next(1.0), rule)), "{rule:?}");
            assert!(wide.turns_by(None, rule) && wide.turns_by(next(0.0), rule));
            // A flick of the stick out of a view that stood (0.4 of a degree in one frame: under the light's share, but a jolt): traced at once, and
            // the frames behind it, then at rest again.
            let mut jolted = still_by(0.0, rule);
            assert!(jolted.turns_by(eye(0.4, [0.0; 3]), rule), "a jolt, {rule:?}: {}", jolted.unseen);
            let later: Vec<bool> = (0..rule.settles + 2).map(|_| jolted.turns_by(eye(0.4, [0.0; 3]), rule)).collect();
            assert_eq!(later.iter().filter(|turns| **turns).count() as u32, rule.settles - 1, "{rule:?}");
        }
        // The same flick is under the share of the rule for a drive, which knows no jolt: it is the jolt that has the light traced.
        assert!(!still_by(0.0, DRIVE).turns_by(eye(0.4, [0.0; 3]), DRIVE));
        // By the rules there were before, a jolt is nothing of its own.
        assert!(STRICT.uneven.is_infinite() && DRIVE.uneven.is_infinite());
        assert_eq!(edge_said(0, 5, 5, 5), "");
        assert_eq!(edge_said(4, 16_000, 9_000, 3), "; a frame brought 0.40 % of the picture new at an edge, 0.90 at the most; 3 rested by a wider rule alone");
    }

    #[test]
    fn while_the_view_turns_a_little_the_light_rests_and_its_strip_never_adds_up() {
        // 45 degrees a second at 60 frames a second, 1.4 % a frame: one frame rests, and with a second one it would be too much.
        let mut view = still_by(0.0, TURN);
        for n in 1..60 {
            let turns = view.turns_by(eye(0.75 * n as f32, [0.0; 3]), TURN);
            assert_eq!(turns, n % 2 == 0, "frame {n}: {}", view.unseen);
            if turns {
                view.traced();
            }
        }
        // The same turn at 120: two rest before one is traced, and by the others' rules nothing adds up.
        let mut view = still_by(0.0, TURN);
        let mut in_a_row = (0, 0);
        for n in 1..120 {
            let turns = view.turns_by(eye(0.375 * n as f32, [0.0; 3]), TURN);
            in_a_row.0 = if turns { 0 } else { in_a_row.0 + 1 };
            in_a_row.1 = in_a_row.1.max(in_a_row.0);
            if turns {
                view.traced();
            }
        }
        assert_eq!(in_a_row.1, 2);
        assert!([STRICT, DRIVE, walk_rule(None, false), walk_rule(None, true)].iter().all(|rule| rule.together.is_infinite()));
        // Looking around with 60 degrees a second is traced in every frame, and in those behind it.
        let mut view = still_by(20.0, TURN);
        assert!((1..30).all(|n| view.turns_by(eye(20.0 + n as f32, [0.0; 3]), TURN)));
        let later: Vec<bool> = (0..TURN.settles + 2).map(|_| view.turns_by(eye(49.0, [0.0; 3]), TURN)).collect();
        assert_eq!(later.iter().filter(|turns| **turns).count() as u32, TURN.settles - 1);
        // So is a slide of 12 m/s along a wall 5 m off, as the bench's camera has it, and a frame without a camera.
        let mut view = still_by(0.0, TURN);
        assert!((1..30).all(|n| view.turns_by(eye(0.0, [0.0, -0.25 * n as f32, 0.0]), TURN)));
        assert!(view.turns_by(None, TURN));
    }

    fn still_by(yaw: f32, rule: Rule) -> View {
        let mut view = View::new();
        (0..=rule.settles).for_each(|_| _ = view.turns_by(eye(yaw, [0.0; 3]), rule));
        assert!(!view.turns_by(eye(yaw, [0.0; 3]), rule));
        view
    }

    #[test]
    fn on_a_drive_gentle_curves_rest_while_sharp_bends_and_fast_slides_still_trace() {
        assert_eq!((rule_of(false), rule_of(true)), (STRICT, DRIVE));
        if std::env::var_os(REST_DRIVE).is_none() {
            assert_eq!(rule(), STRICT);
        }
        // A gentle curve (20 degrees a second) at 12 m/s and 60 frames a second, plus a 6-degree hill (0.02 m up a frame): strict traces, drive rests.
        let (mut strict, mut drive) = (still_by(0.0, STRICT), still_by(0.0, DRIVE));
        let mut at = [0.0f32; 3];
        for n in 1..90 {
            let yaw = n as f32 / 3.0;
            let (sine, cosine) = yaw.to_radians().sin_cos();
            at = [at[0] + 0.2 * cosine, at[1] + 0.2 * sine, at[2] + 0.02];
            assert!(strict.turns_by(eye(yaw, at), STRICT), "strict curve {n}");
            assert!(!drive.turns_by(eye(yaw, at), DRIVE), "drive curve {n}");
        }
        // The same 20 degrees a second bend at 25 m/s and 90 frames a second rests too.
        let mut drive = still_by(0.0, DRIVE);
        let mut at = [0.0f32; 3];
        for n in 1..90 {
            let yaw = n as f32 * (20.0 / 90.0);
            let (sine, cosine) = yaw.to_radians().sin_cos();
            at = [at[0] + (25.0 / 90.0) * cosine, at[1] + (25.0 / 90.0) * sine, 0.0];
            assert!(!drive.turns_by(eye(yaw, at), DRIVE), "drive 90fps bend {n}");
        }
        // A sharper 45 degrees a second bend still traces even at 90 frames a second (0.5 degrees a frame -> 0.94 % > 0.8 %).
        let mut drive = still_by(0.0, DRIVE);
        let mut at = [0.0f32; 3];
        for n in 1..30 {
            let yaw = 0.5 * n as f32;
            let (sine, cosine) = yaw.to_radians().sin_cos();
            at = [at[0] + (25.0 / 90.0) * cosine, at[1] + (25.0 / 90.0) * sine, 0.0];
            assert!(drive.turns_by(eye(yaw, at), DRIVE), "sharp bend {n}");
        }
        // Mild lateral drift (3 m/s at 60 fps = 0.05 m a frame) rests under drive, while a 12 m/s sideways slide (0.20 m a frame) still traces so 3 to 5 m walls and parked cars do not smear.
        let (mut strict, mut drive) = (still_by(0.0, STRICT), still_by(0.0, DRIVE));
        for n in 1..30 {
            let at = eye(0.0, [0.0, -0.05 * n as f32, 0.0]);
            assert!(strict.turns_by(at, STRICT), "strict mild sideways {n}");
            assert!(!drive.turns_by(at, DRIVE), "drive mild sideways {n}");
        }
        let mut drive = still_by(0.0, DRIVE);
        for n in 1..30 {
            assert!(drive.turns_by(eye(0.0, [0.0, -0.20 * n as f32, 0.0]), DRIVE), "fast sideways {n}");
        }
        // Looking around at 60 degrees a second still traces every frame, and settles in DRIVE.settles frames behind it.
        let mut drive = still_by(20.0, DRIVE);
        assert!((1..30).all(|n| drive.turns_by(eye(20.0 + n as f32, [0.0; 3]), DRIVE)));
        let later: Vec<bool> = (0..DRIVE.settles + 2).map(|_| drive.turns_by(eye(49.0, [0.0; 3]), DRIVE)).collect();
        assert_eq!(later.iter().filter(|turns| **turns).count() as u32, DRIVE.settles - 1);
        assert!(drive.turns_by(None, DRIVE), "what is no camera is not relied on");
        assert!(drive.turns_by(eye(49.0, [0.0; 3]), DRIVE));
    }

    #[test]
    fn with_beats_even_slow_probes_keep_half_phase_and_fifteen_hz_across_frame_rates() {
        let period = slow_period_us(None);
        for (fps, offset) in [(30u64, 0u64), (30, 3), (30, 16_667), (60, 0), (75, 0), (81, 0), (90, 0), (120, 0)] {
            let (mut state, mut caches) = (State::new(beats::HALF_US), Beat::new(0));
            let (mut ran, mut both) = (0u64, 0u64);
            let frames = 12 * fps;
            let frame_us = 1_000_000 / fps;
            for n in 1..=frames {
                let now = 10_000_000 + offset + n * frame_us;
                caches.frame(now, false);
                let c = caches.choose_in(now, true, Change::Nothing, false, true);
                let step = state.choose_slowly_in(now, true, false, period, true);
                if step != Step::Rests {
                    state.traced_us = now;
                    state.advance_slow(now, step, period);
                    assert_eq!(state.slow_due_us % PERIOD_US, beats::HALF_US, "{fps} {offset} {n}");
                }
                if n > 2 * fps {
                    ran += u64::from(step == Step::Due);
                    both += u64::from(c == Step::Due && step == Step::Due);
                }
            }
            assert!((147..=153).contains(&ran), "{fps} fps (offset {offset}): {ran} in 10 s");
            if fps >= 75 {
                assert_eq!(both, 0, "{fps} fps: {both} probe+gather collisions");
            }
        }
        // Recovers back onto HALF_US after a cut or a turn, and with aligned=false matches legacy choose_slowly.
        let mut state = State::new(beats::HALF_US);
        state.traced_us = 1_000_000;
        state.beat.frame(1_010_000, true);
        assert_eq!(state.choose_slowly_in(1_010_000, true, false, period, true), Step::Calm);
        let after = 1_010_000 + CALM_US;
        let step = state.choose_slowly_in(after, true, true, period, true);
        assert_eq!(step, Step::Lamp);
        state.advance_slow(after, step, period);
        assert_eq!(state.slow_due_us % PERIOD_US, beats::HALF_US);
        assert_eq!(state.choose_slowly_in(after + 10_000, true, false, period, false), state.choose_slowly(after + 10_000, true, false, period));
    }

    #[test]
    fn with_beats_even_our_light_takes_third_phase_and_keeps_its_guards() {
        let mut state = State::new(beats::HALF_US);
        assert_eq!([Step::Lamp, Step::Calm, Step::Held].map(|step| state.light_rests_in(5_000_000, step, true)), [false; 3]);
        // Movement beyond LIGHT_GOES and strict_in > 0 still prevent resting.
        state.view.before = eye(0.0, [0.0; 3]);
        assert!(!state.light_rests_in(5_000_000, Step::Lamp, true));
        state.view.before = eye(0.0, [0.6, 0.0, 0.0]);
        assert!(!state.light_rests_in(5_010_000, Step::Rests, true));
        state.view.before = eye(0.0, [0.6, 0.0, 0.0]);
        state.view.strict_in = 2;
        assert!(!state.light_rests_in(5_020_000, Step::Rests, true));
        // Steady play at 81 and 120 fps beside caches (0) and slow probes (HALF_US): never runs on gather's Due, stays ~30 Hz, and avoids caches.
        let period = slow_period_us(None);
        for fps in [81u64, 120] {
            let (mut even_state, mut old_state, mut caches) = (State::new(beats::HALF_US), State::new(beats::HALF_US), Beat::new(0));
            let (mut even_ran, mut even_with_g, mut even_with_c, mut old_with_c) = (0u64, 0u64, 0u64, 0u64);
            let frame_us = 1_000_000 / fps;
            for n in 1..=12 * fps {
                let now = 10_000_000 + n * frame_us;
                caches.frame(now, false);
                let c = caches.choose_in(now, true, Change::Nothing, false, true);
                let g = even_state.choose_slowly_in(now, true, false, period, true);
                if g != Step::Rests {
                    even_state.traced_us = now;
                    even_state.advance_slow(now, g, period);
                }
                let e_even = !even_state.light_rests_in(now, g, true);
                let e_old = !old_state.light_rests_in(now, g, false);
                if n > 2 * fps {
                    even_ran += u64::from(e_even);
                    even_with_g += u64::from(e_even && g == Step::Due);
                    even_with_c += u64::from(e_even && c == Step::Due);
                    old_with_c += u64::from(e_old && c == Step::Due);
                }
            }
            assert!((295..=305).contains(&even_ran), "{fps}: even_ran={even_ran}");
            assert_eq!(even_with_g, 0, "{fps}: ran with gather Due");
            assert!(even_with_c <= old_with_c / 3, "{fps}: even_with_c={even_with_c}, old_with_c={old_with_c}");
            if fps == 120 {
                assert_eq!(even_with_c, 0, "120 fps: estimate collided with caches");
            }
        }
    }

    #[test]
    fn no_rule_lets_more_in_at_an_edge_than_can_be_filled() {
        for rule in [PACE_DRIVE_RAYS, DRIVE_RAYS, TURN, MIRROR_DRIVE_RAYS] {
            for width in [1488.0f32, 1704.0, 1920.0, 2560.0, 3840.0] {
                let fit = fits(rule, width);
                assert!(fit.together * width <= 32.0 && fit.unseen * width <= 32.0, "{fit:?} at {width}");
                assert_eq!((fit.settles, fit.near), (rule.settles, rule.near));
            }
            assert_eq!(fits(rule, 1488.0), rule, "as it was where it fits");
            assert_eq!(fits(rule, 0.0), rule, "not known yet");
        }
        assert_eq!(fits(STRICT, 2560.0), STRICT);
    }

    #[test]
    fn gather_pace_ramps_to_twenty_hz_at_speed_bounds_32px_and_rests_walking_turns() {
        // Strictly within the 32-pixel 5-ring fill of 34fb51b8.rested.compute.hlsl at 1704x960 (and 1488x832), rays-ON only.
        assert!(PACE_DRIVE_RAYS.together * 1704.0 <= 32.0 && PACE_DRIVE_RAYS.unseen * 1704.0 <= 32.0);
        assert_eq!(gather_pace_rule(false), None);

        // Speed hysteresis: < 9 m/s stays at 30 Hz, >= 9 m/s ramps softly to 20 Hz, holds at 7.5 m/s, ramps out <= 6 m/s, crash-stops, resets on block/pause/NaN.
        let mut p = GatherPace::new();
        let mut now = 1_000_000u64;
        assert_eq!((GatherPace::period_us(0.0), GatherPace::period_us(1.0)), (PERIOD_US, FAST_PERIOD_US));
        assert_eq!(p.step(now, 0.0, false), (0.0, false));
        for spd in [0.0, 4.5, 8.5] {
            now += 13_333;
            assert_eq!(p.step(now, spd, false), (0.0, false), "below 9 m/s stays 30 Hz: {spd}");
        }
        now += 13_333;
        let (t1, eng1) = p.step(now, 11.5, false);
        assert!(eng1 && t1 > 0.0 && t1 < 0.1, "soft ramp-in at city cruise: {t1}");
        for _ in 0..45 {
            now += 13_333;
            p.step(now, 11.5, false);
        }
        assert!((p.factor - 1.0).abs() < 1e-4 && GatherPace::period_us(p.factor) == FAST_PERIOD_US);
        now += 13_333;
        assert!(p.step(now, 7.5, false).1, "hysteresis holds at 7.5 m/s");
        now += 13_333;
        let (t2, eng2) = p.step(now, 5.0, false);
        assert!(!eng2 && t2 > 0.9 && t2 < 1.0, "soft ramp-out below 6 m/s: {t2}");
        for _ in 0..9 {
            now += 13_333;
            p.step(now, 0.0, false);
        }
        assert_eq!(p.factor, 0.0, "crash stop ramps out promptly");
        for _ in 0..45 {
            now += 13_333;
            p.step(now, 11.5, false);
        }
        now += 13_333;
        assert_eq!(p.step(now, 11.5, true), (0.0, false), "blocked resets immediately");
        assert_eq!(GatherPace::period_us(p.factor), PERIOD_US);
        for _ in 0..45 {
            now += 13_333;
            p.step(now, 12.0, false);
        }
        assert_eq!(p.step(now + PAUSE_US, 12.0, false), (0.0, false));
        assert_eq!(p.step(now + PAUSE_US + 13_333, f32::NAN, false), (0.0, false));

        // Bench-style 0.82 %/frame at 15 m (2.45 % at 5 m): DRIVE_RAYS traces every 2nd frame (30/60), while PACE_DRIVE_RAYS rests 2 in a row (20/60).
        let (mut old_v, mut pace_v) = (still_by(0.0, STRICT), still_by(0.0, STRICT));
        let (mut old_tr, mut pace_tr) = (0u32, 0u32);
        for n in 1..=60 {
            let e = eye(0.0, [0.0, -0.172 * n as f32, 0.0]);
            if old_v.turns_at(e, STRICT, Some(DRIVE_RAYS), 11.5) {
                old_v.traced();
                old_tr += 1;
            }
            if pace_v.turns_at(e, TURN, Some(PACE_DRIVE_RAYS), 11.5) {
                pace_v.traced();
                pace_tr += 1;
            }
        }
        assert!(pace_tr < old_tr && pace_tr <= 22 && old_tr >= 28, "pace={pace_tr} vs drive={old_tr}");

        // Walking with gentle pan (< 6 m/s, 3 m/s + 15 deg/s at 75 fps): STRICT traces every frame, TURN base rests.
        let (mut strict_walk, mut pace_walk) = (still_by(0.0, STRICT), still_by(0.0, TURN));
        let (mut sw_tr, mut pw_tr) = (0u32, 0u32);
        let mut at = [0.0f32; 3];
        for n in 1..=60 {
            let yaw = (15.0 / 75.0) * n as f32;
            let (s, c) = yaw.to_radians().sin_cos();
            at = [at[0] + (3.0 / 75.0) * c, at[1] + (3.0 / 75.0) * s, 0.0];
            let e = eye(yaw, at);
            if strict_walk.turns_at(e, STRICT, Some(DRIVE_RAYS), 3.0) {
                strict_walk.traced();
                sw_tr += 1;
            }
            if pace_walk.turns_at(e, TURN, Some(PACE_DRIVE_RAYS), 3.0) {
                pace_walk.traced();
                pw_tr += 1;
            }
        }
        assert_eq!(sw_tr, 60);
        assert!(pw_tr <= 20, "walking pan traced {pw_tr}/60");

        // Sharp 90 deg/s turn at 25 m/s still traces every frame.
        let mut sharp = still_by(0.0, STRICT);
        let mut at = [0.0f32; 3];
        for n in 1..=15 {
            let yaw = 1.5 * n as f32;
            let (s, c) = yaw.to_radians().sin_cos();
            at = [at[0] + (25.0 / 60.0) * c, at[1] + (25.0 / 60.0) * s, 0.0];
            assert!(sharp.turns_at(eye(yaw, at), TURN, Some(PACE_DRIVE_RAYS), 25.0), "90 deg/s frame {n}");
        }

        // Log line formatting.
        assert_eq!(format_pace_line([0; 6]), None);
        assert_eq!(
            format_pace_line([300, 240, 145, 30, 1, 1_190]).as_deref(),
            Some("gather_pace: 240/300 frames >=9 m/s toward 20 Hz (rested in 145), 30 rested <6 m/s turning (peak 11.9 m/s, 1 room wakes; XIAOHU_NATIVE_PC_GATHER_PACE=0: not)")
        );
    }

    #[test]
    fn at_driving_speed_near_plane_and_drive_rules_rest_while_standing_and_walking_keep_strict() {
        // Walking (3 m/s < DRIVE_SPEED_MPS) or guarded/NaN speed keeps STRICT even when a driving rule is supplied.
        let mut walk_view = still_by(0.0, STRICT);
        let mut at = [0.0f32; 3];
        for n in 1..=30 {
            let yaw = 0.3 * n as f32;
            let (s, c) = yaw.to_radians().sin_cos();
            at = [at[0] + 0.05 * c, at[1] + 0.05 * s, 0.0];
            let spd = if n == 15 { f32::NAN } else if n == 16 { 0.0 } else { 3.0 };
            assert!(walk_view.turns_at(eye(yaw, at), STRICT, Some(DRIVE_RAYS), spd), "walking keeps strict, frame {n}");
            assert!(!walk_view.driving);
        }

        // Gentle highway curve at 25 m/s, 70 fps (18 deg/s = 0.257 deg/frame): STRICT traces every frame, DRIVE_RAYS and MIRROR_DRIVE_RAYS rest.
        let (mut strict, mut gather, mut mirror) = (still_by(0.0, STRICT), still_by(0.0, STRICT), still_by(0.0, STRICT));
        let (mut gather_rested, mut mirror_rested) = (0u32, 0u32);
        let mut at = [0.0f32; 3];
        for n in 1..=60 {
            let yaw = (18.0 / 70.0) * n as f32;
            let (s, c) = yaw.to_radians().sin_cos();
            at = [at[0] + (25.0 / 70.0) * c, at[1] + (25.0 / 70.0) * s, 0.0];
            assert!(strict.turns_at(eye(yaw, at), STRICT, None, 25.0), "strict curve frame {n}");
            let g_turns = gather.turns_at(eye(yaw, at), STRICT, Some(DRIVE_RAYS), 25.0);
            if g_turns {
                gather.traced();
            } else {
                gather_rested += 1;
            }
            let m_turns = mirror.turns_at(eye(yaw, at), STRICT, Some(MIRROR_DRIVE_RAYS), 25.0);
            if m_turns {
                mirror.traced();
            } else {
                mirror_rested += 1;
            }
            assert!(gather.driving && mirror.driving);
        }
        assert!(gather_rested >= 35 && mirror_rested >= 30, "{gather_rested} {mirror_rested}");

        // Corner drift (dx=0.15 m, dy=0.25 m at 60 fps = 17.5 m/s): 5 m near plane trips TURN, while DRIVE_NEAR=15 m lets DRIVE_RAYS rest.
        let (mut turn_5m, mut drive_15m) = (still_by(0.0, TURN), still_by(0.0, STRICT));
        for n in 1..=10 {
            let e = eye(0.0, [0.15 * n as f32, -0.25 * n as f32, 0.0]);
            assert!(turn_5m.turns_at(e, TURN, None, 17.5), "5 m near trips TURN, frame {n}");
            let d_turns = drive_15m.turns_at(e, STRICT, Some(DRIVE_RAYS), 17.5);
            if n == 1 {
                assert!(!d_turns, "15 m near rests on corner drift");
            }
            if d_turns {
                drive_15m.traced();
            }
        }

        // Sharp 90 deg/s turn at 25 m/s (60 fps = 1.5 deg/frame) traces under DRIVE_RAYS, MIRROR_DRIVE_RAYS and MIRROR_DRIVE_RAYLESS.
        for rule in [DRIVE_RAYS, MIRROR_DRIVE_RAYS, MIRROR_DRIVE_RAYLESS] {
            let mut v = still_by(0.0, STRICT);
            let mut at = [0.0f32; 3];
            for n in 1..=15 {
                let yaw = 1.5 * n as f32;
                let (s, c) = yaw.to_radians().sin_cos();
                at = [at[0] + (25.0 / 60.0) * c, at[1] + (25.0 / 60.0) * s, 0.0];
                assert!(v.turns_at(eye(yaw, at), STRICT, Some(rule), 25.0), "90 deg/s {rule:?} frame {n}");
            }
        }

        // gather_drive is rays-ON only; room crossing flag and log formatting.
        assert_eq!(gather_drive_rule(false), None);
        crossed_room();
        assert!(ROOM_CROSSED.swap(false, Relaxed));
        assert!(!ROOM_CROSSED.swap(false, Relaxed));
        let mut state = State::new(0);
        state.wake_for_room(1_000_000);
        assert!(1_000_000 < state.wake_until_us && 1_499_999 < state.wake_until_us && !(1_500_000 < state.wake_until_us));
        // motion_rest (`slow_below_40 = false`) stops resting below 40 real fps, while explicit PROBES_SLOW (`true`) keeps resting at 30 fps.
        let mut motion_state = State::new(beats::HALF_US);
        motion_state.set_slow_below_40(false);
        let mut now = 10_000_000u64;
        for _ in 0..90 {
            now += 33_333;
            motion_state.beat.frame(now, false);
        }
        assert_eq!(motion_state.choose_slowly_in(now, true, false, 66_666, true), Step::Calm);
        assert_eq!(format_drive_line("gather_drive", 0, 0, 0, 0, 0, 0), None);
        assert_eq!(
            format_drive_line("gather_drive", 300, 200, 110, 2, 500_000, 2_800).as_deref(),
            Some("gather_drive: driving in 200 of 300 frames (rested in 110, room wakes 2; speed avg 25.0 m/s, max 28.0 m/s)")
        );
        assert_eq!(
            format_drive_line("mirror_drive", 300, 200, 100, 1, 500_000, 2_800).as_deref(),
            Some("mirror_drive: driving in 200 of 300 frames (rested in 100, room wakes 1; speed avg 25.0 m/s, max 28.0 m/s)")
        );
    }

    #[test]
    fn gather_1440_rest_restores_straight_driving_at_2560_45fps_while_keeping_31px_rotation_cap() {
        let eye = |yaw, place| Some(looking(yaw, place));
        // At 1704 px, fits_for_width is identical to fits.
        assert_eq!(fits_for_width(PACE_DRIVE_RAYS, 1704.0, true), fits(PACE_DRIVE_RAYS, 1704.0));
        // At 2560 px, unseen/together stay strictly <= 31/2560 while driving near scales 15 -> ~22.54 m.
        let stock_2560 = fits(PACE_DRIVE_RAYS, 2560.0);
        let scaled_2560 = fits_for_width(PACE_DRIVE_RAYS, 2560.0, true);
        assert_eq!(scaled_2560.unseen, stock_2560.unseen);
        assert_eq!(scaled_2560.together, stock_2560.together);
        assert!((scaled_2560.near - DRIVE_NEAR * (2560.0 / 1704.0)).abs() < 0.01);
        // Walking rule (`near == NEAR = 5 m`) is untouched.
        assert_eq!(fits_for_width(TURN, 2560.0, true), fits(TURN, 2560.0));
        // Lateral/cornering parallax matching nv-prof at 2560 px / 45 fps (~5.3% at 5 m):
        // stock 15 m gives 1.80% > 1.21% (0 rested), while scaled 22.5 m gives 1.20% < 1.21% (rests).
        let (mut v_stock, mut v_scaled) = (View::new(), View::new());
        let (mut rested_stock, mut rested_scaled) = (0u32, 0u32);
        for n in 0..30u32 {
            let e = eye(0.0, [0.10 * n as f32, -0.45 * n as f32, 0.0]);
            if v_stock.turns_at(e, STRICT, Some(stock_2560), 20.0) {
                v_stock.traced();
            } else if n >= 6 {
                rested_stock += 1;
            }
            if v_scaled.turns_at(e, STRICT, Some(scaled_2560), 20.0) {
                v_scaled.traced();
            } else if n >= 6 {
                rested_scaled += 1;
            }
        }
        assert_eq!(rested_stock, 0, "stock 15 m fails to rest at 2560 px / 45 fps lateral parallax");
        assert!(rested_scaled >= 10, "scaled 22.5 m near restores driving rest: got {rested_scaled}");
        // Fast camera yaw (90 deg/s at 45 fps = 2.0 deg/frame) still traces immediately under scaled_2560.
        let mut v_rot = View::new();
        for n in 0..10u32 {
            assert!(v_rot.turns_at(eye(2.0 * n as f32, [0.0; 3]), STRICT, Some(scaled_2560), 17.0), "rot {n}");
        }
        assert_eq!(format_gather_1440_line([0, 0, 0]), None);
        let line = format_gather_1440_line([300, 150, 150]).unwrap();
        assert!(line.contains("150/300") && line.contains("prefilter mips skipped 150"), "{line}");
    }

    #[test]
    fn gather_wide_rest_shares_fits_px_at_63px_and_breaks_slow_frame_cliff_at_one_in_three() {
        // Shared `fits_px`: 5-ring (31 px) clamps TURN (1.5%) and PACE_DRIVE_RAYS (1.85%) to 1.21% at 2560w; 6-ring (63 px) preserves both and bounds 4K to <= 63 px.
        assert!((fits_px(TURN, 2560.0, FILLS).unseen - 31.0 / 2560.0).abs() < 1e-6);
        assert_eq!(fits_px(TURN, 2560.0, WIDE_FILLS), TURN);
        assert_eq!(fits_px(PACE_DRIVE_RAYS, 2560.0, WIDE_FILLS), PACE_DRIVE_RAYS);
        let fit_4k = fits_px(PACE_DRIVE_RAYS, 3840.0, WIDE_FILLS);
        assert!(fit_4k.unseen * 3840.0 <= 64.0 && fit_4k.together * 3840.0 <= 64.0);

        // Slow-frame fallback: in 25.5..=35.0 ms (27 ms = 37 fps), WideSlow converts Step::Calm to Step::Rests at most 1 in 3 frames.
        let mut ws = WideSlow::new();
        let mut now = 10_000_000u64;
        let mut rested = 0u32;
        let mut prev_rested = false;
        for _ in 0..30 {
            now += 27_000;
            let (step, took) = ws.step(now, true, false, Step::Calm);
            if step == Step::Rests {
                assert!(took && !prev_rested, "never two slow rests in a row");
                rested += 1;
                prev_rested = true;
            } else {
                assert!(!took);
                prev_rested = false;
            }
        }
        assert!((9..=10).contains(&rested), "expected ~1/3 slow rests, got {rested}");

        // Never rests on >35 ms hitches, when blocked/calm/turning, or when disabled.
        let mut ws_hitch = WideSlow::new();
        let mut now_h = 20_000_000u64;
        for _ in 0..12 {
            now_h += 38_000;
            assert_eq!(ws_hitch.step(now_h, true, false, Step::Calm), (Step::Calm, false));
        }
        let mut ws_guard = WideSlow::new();
        let mut now_g = 30_000_000u64;
        for _ in 0..3 {
            now_g += 27_000;
            assert_eq!(ws_guard.step(now_g, true, false, Step::Calm), (Step::Calm, false));
        }
        now_g += 27_000;
        assert_eq!(ws_guard.step(now_g, true, true, Step::Calm), (Step::Calm, false), "blocked/calm stays traced");
        now_g += 27_000;
        assert_eq!(ws_guard.step(now_g, false, false, Step::Calm), (Step::Calm, false), "disabled stays traced");
        now_g += 27_000;
        assert_eq!(ws_guard.step(now_g, true, false, Step::Calm), (Step::Rests, true), "unblocked and enabled rests on next frame");

        // Log formatting.
        assert_eq!(format_wide_rest_line([0; 4]), None);
        assert_eq!(
            format_wide_rest_line([300, 240, 42, 88]).as_deref(),
            Some("gather_wide_rest: 300 frames (240 at 58px same-surface, 60 at 31px, 42 rested in 25.5..35 ms, 88 normal rests; XIAOHU_NATIVE_PC_GATHER_WIDE_REST=0: not)")
        );
    }

    #[test]
    fn gather_rest_rr_log_line_formats_counts_and_omits_zero() {
        assert_eq!(format_rr_line([0, 0, 0]), None);
        assert_eq!(
            format_rr_line([300, 100, 0]).as_deref(),
            Some("gather_rest_rr: rested in 100 of 300 frames with Ray Reconstruction (held for raw reflections in 0; XIAOHU_NATIVE_PC_GATHER_REST_RR=0: not)")
        );
        assert_eq!(
            format_rr_line([0, 0, 300]).as_deref(),
            Some("gather_rest_rr: rested in 0 of 0 frames with Ray Reconstruction (held for raw reflections in 300; XIAOHU_NATIVE_PC_GATHER_REST_RR=0: not)")
        );
    }

    #[test]
    fn wide_drive_rule_and_soft_yield_keep_gather_off_caches_within_63px() {
        // Without wide_budget, wide_drive_rule matches stock 31 px clamp; with wide_budget, single-frame unseen stays tight while cumulative
        // together widens to WIDE_DRIVE_TOGETHER (0.034 = 57.9 px at 1704w) and clamps cleanly to <= 63 px / width at 2560w and 4K.
        let (stock_1704, _) = wide_drive_rule(PACE_DRIVE_RAYS, 1704.0, false, false);
        assert!((stock_1704.together - FILLS / 1704.0).abs() < 1e-6);
        let (wide_1704, hard_1704) = wide_drive_rule(PACE_DRIVE_RAYS, 1704.0, false, true);
        assert_eq!(wide_1704.unseen, PACE_DRIVE_RAYS.unseen);
        assert!((wide_1704.together - WIDE_DRIVE_TOGETHER).abs() < 1e-6);
        assert!((hard_1704 - WIDE_FILLS / 1704.0).abs() < 1e-6);
        assert!(wide_1704.together * 1704.0 <= WIDE_FILLS);
        let (stock, stock_hard) = wide_drive_rule(PACE_DRIVE_RAYS, 2560.0, true, false);
        assert_eq!(stock, fits_for_width(PACE_DRIVE_RAYS, 2560.0, true));
        assert_eq!(stock_hard, stock.together);
        let (wide, hard) = wide_drive_rule(PACE_DRIVE_RAYS, 2560.0, true, true);
        assert_eq!(wide.unseen, PACE_DRIVE_RAYS.unseen);
        assert!((wide.together - WIDE_FILLS / 2560.0).abs() < 1e-6);
        assert!((hard - WIDE_FILLS / 2560.0).abs() < 1e-6);
        let (wide_4k, hard_4k) = wide_drive_rule(PACE_DRIVE_RAYS, 3840.0, true, true);
        assert!(wide_4k.together * 3840.0 <= WIDE_FILLS + 1e-3 && hard_4k * 3840.0 <= WIDE_FILLS + 1e-3);

        // Soft cumulative drift yields 1 frame off Caches only when inside hard 63 px fill; hard turns, room wakes, or >63 px always trace.
        assert!(should_yield_soft_drift(TurnKind::SoftCarried, false, true, true, 0.024, hard));
        assert!(!should_yield_soft_drift(TurnKind::SoftCarried, false, true, false, 0.024, hard));
        assert!(!should_yield_soft_drift(TurnKind::SoftCarried, false, true, true, 0.026, hard));
        assert!(!should_yield_soft_drift(TurnKind::Hard, false, true, true, 0.020, hard));
        assert!(!should_yield_soft_drift(TurnKind::SoftCarried, true, true, true, 0.024, hard));
        let line = format_wide_rest_line_with_yields([300, 260, 0, 170], 14).unwrap();
        assert!(line.contains("260 at 58px same-surface, 40 at 31px") && line.contains("14 yielded off caches"), "{line}");
    }

    #[test]
    fn wide_budget_stays_31px_unless_fast_move_or_fast_turn_and_snaps_back_on_stop() {
        // Standing, slow walking/panning (< WIDE_FAST_TURN_MIN), slow cruising (< 9 m/s), blocked, unsettled, or shader-off stay strictly 31 px.
        assert!(!wide_budget_active(false, false, true, 0.012, true));
        assert!(!wide_budget_active(true, true, true, 0.012, true));
        assert!(!wide_budget_active(true, false, false, 0.0, true));
        assert!(!wide_budget_active(true, false, false, 0.0089, true));
        assert!(!wide_budget_active(true, false, false, 0.012, false));
        // Active only while moving fast (pace_active: >= 9 m/s) or in a settled fast smooth turn (>= WIDE_FAST_TURN_MIN).
        assert!(wide_budget_active(true, false, true, 0.0, true));
        assert!(wide_budget_active(true, false, false, WIDE_FAST_TURN_MIN, true));
        assert!(wide_budget_active(true, false, false, 0.013, true));

        // wide_turn_rule stays strictly <= 31 px when inactive, widens cumulative together to 57.9 px (1704w) / 63 px (2560w/4K) when active.
        assert_eq!(wide_turn_rule(TURN, 1704.0, false), fits(TURN, 1704.0));
        assert_eq!(wide_turn_rule(TURN, 2560.0, false), fits(TURN, 2560.0));
        let wt_1704 = wide_turn_rule(TURN, 1704.0, true);
        assert_eq!(wt_1704.unseen, TURN.unseen);
        assert!((wt_1704.together - WIDE_DRIVE_TOGETHER).abs() < 1e-6 && wt_1704.together * 1704.0 < WIDE_FILLS);
        let wt_2560 = wide_turn_rule(TURN, 2560.0, true);
        assert_eq!(wt_2560.unseen, TURN.unseen);
        assert!((wt_2560.together - WIDE_FILLS / 2560.0).abs() < 1e-6);

        // Snap-back on stop: after 2 rested fast-turn frames (~40 px carried), dropping wide_budget to false snaps rule back to 31 px and forces trace.
        let mut v = View::new();
        let e0 = Some(looking(0.0, [0.0; 3]));
        assert_eq!(v.turn_kind_at(e0, wide_turn_rule(TURN, 1704.0, false), None, 0.0), TurnKind::Hard);
        let e1 = Some(looking(0.7, [0.0; 3]));
        assert_eq!(v.turn_kind_at(e1, wide_turn_rule(TURN, 1704.0, false), None, 0.0), TurnKind::Hard);
        for n in 2..6u32 {
            let _ = v.turn_kind_at(Some(looking(0.7 * n as f32, [0.0; 3])), wide_turn_rule(TURN, 1704.0, false), None, 0.0);
        }
        v.traced();
        let mut yaw = 3.5f32;
        // Two smooth fast-turn frames (~0.011/frame) rest under wide_budget = true (carried ~0.022 > 0.015, <= 0.034).
        for _ in 0..2 {
            yaw += 0.65;
            let k = v.turn_kind_at(Some(looking(yaw, [0.0; 3])), wide_turn_rule(TURN, 1704.0, true), None, 0.0);
            assert_eq!(k, TurnKind::None, "fast smooth turn rests inside 58 px same-surface cap");
        }
        assert!(v.carried > TURN.together && v.carried <= WIDE_DRIVE_TOGETHER);
        // Camera stops turning: wide_budget snaps to false (31 px) -> SoftCarried triggers an immediate clean trace.
        let stop = v.turn_kind_at(Some(looking(yaw, [0.0; 3])), wide_turn_rule(TURN, 1704.0, false), None, 0.0);
        assert_eq!(stop, TurnKind::SoftCarried, "stopping snaps cap back to 31 px and flushes carried border");
    }
}