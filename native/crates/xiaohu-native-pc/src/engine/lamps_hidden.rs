//! Skip dynamic paraboloid shadow maps for lamps hidden behind static buildings (`XIAOHU_NATIVE_PC_LAMPS_HIDDEN=1`; off by itself until measured and looked at).
//!
//! The title chooses which local lamps draw shadow maps on the processor (`title+0x1518430`), testing each lamp against the camera frustum (`title+0x4f1c9c0`)
//! but never against its own `128x72` CPU static-building depth buffer (`title+0x4835f10`). Lamps behind solid buildings inside the frustum still copy their
//! kept static map (`CS_DepthCopy`) and draw moving or swaying shadow casters every frame, even by day when nothing visible lies inside their light volume.
//!
//! **How.** In the main update graph (`title+0x1ef8b50`), CPU static-occluder rasterization (`title+0xbc7120`, task 8) runs strictly before lamp selection
//! (`title+0x1518420`, task 62), and the title's own occlusion join (`title+0x3d83340`, task 74) runs strictly after task 62. We wrap `0x1518424 -> 0x1518430`
//! to check wait-free whether this frame's 12 tile workers are done (`[0x801db00] == 1` and `AtomicI32([ctx + 0x1c18]) == 0`). When ready, we reduce the 12 tile
//! screen bounds and min-z locally on the stack (matching `title+0xbabc50`, with zero writes to `ctx` and zero waits). Then at the main-camera visibility call
//! (`0x328142c -> 0x4f1c9c0`, called only from `0x1518430`), for each frustum-visible `MOVING` lamp that either already has a valid kept static map or is
//! dynamic-only, we compute its world-space AABB via `title+0x51cbac0`, pad it by [`AABB_PAD`] metres, and query `title+0x4835f10`.
//!
//! **Instant return, zero one-time work skipped.** Hidden lamps take the title's own frustum-cull exit: 0 `CS_DepthCopy`, 0 paraboloid draws, their kept static
//! map stays allocated, and they are omitted from this frame's fade table (`0x849c0b0`). On the very frame a lamp peeks out from behind a building, it misses
//! last frame's fade table, enters `state = 4 (FRESH)` in `0x55bbc90`, transitions straight to `state = 0 (ON)` with `fade = 0xFF`, and renders its map in that
//! very frame (0 fade-in). Static-only lamps (`!MOVING`) and lamps without a built kept static map are never occluded, so one-time static map builds are never
//! skipped or deferred to a corner turn.
//!
//! **When not.** Skipped whenever [`super::view_guards::hold`] fires (cutscene, `MODE >= 2`, planar/car mirror drawn in this frame, or camera cut), when
//! looking closely or aiming a weapon, when the 12 CPU Hi-Z tile workers are not finished yet (wait-free, no stall), or when the lamp selector's viewport does
//! not match the Hi-Z camera. Safe with ray tracing on and off (no RT pass binds the local shadow table).
//! **Daytime outdoors at speed (`XIAOHU_NATIVE_PC_DAY_LAMPS_AT_SPEED=1`; off by default).** By day in bright sun (`08:00..=16:30`, dry, `INDOORS < 0.25`)
//! while driving fast (`>= 9 m/s` via V04's shared speed measure), local lamps' dynamic shadow maps are washed out by direct sunlight and unseen in motion.
//! Sharing the same [`SELECT_CALL`] and [`VISIBLE_CALL`] hooks with [`LAMPS_HIDDEN`], `DAY_LAMPS_AT_SPEED` takes the same frustum-cull exit for [`eligible`]
//! moving lamps without needing CPU Hi-Z to finish, leaving static-only and unbuilt static maps untouched and restoring every lamp on frame 0 (0 fade-in) on
//! slowing down, approaching a tunnel/garage (`INDOORS >= 0.25`), rain, dusk/night, aiming, cutscenes, mirrors, or Photo Mode.
use std::cell::Cell;
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering::*};

use super::parts::{DAY_LAMPS_AT_SPEED, LAMPS_HIDDEN};
use super::probe_rest::{CAMERA, CAMERA_PLACE, CAMERAS, INDOORS, leads, light_is_there};
use super::rain;
use super::view_guards::{self, Hold};

/// `select()`: the single call to the lamp shadow selector (`title+0x1518430`, inside `0x1518420`).
const SELECT_CALL: (usize, [u8; 5], usize) = (0x151_8424, [0xE8, 0x07, 0x00, 0x00, 0x00], 0x151_8430);
/// `main_visible()`: the main-camera frustum test inside `title+0x3281320` (called only by `0x1518430`), separate from the mirror test at `+0x328148c`.
const VISIBLE_CALL: (usize, [u8; 5], usize) = (0x328_142C, [0xE8, 0x8F, 0xB5, 0xC9, 0x01], 0x4F1_C9C0);

/// Functions of the title's called read-only: lamp world AABB, CPU Hi-Z occlusion query.
const LAMP_BOUNDS: usize = 0x51C_BAC0;
const HIZ_QUERY: usize = 0x483_5F10;

/// CPU Hi-Z globals (slot 0 = main camera): active flag (set 1 in `0x3258d80`, cleared 0 in `0x80cff0`), context pointer table, view-proj, proj scale, min-z.
const HIZ_ACTIVE: usize = 0x801_DB00;
const HIZ_CTX: usize = 0x928_E5E0;
const HIZ_VIEW_PROJ: usize = 0x92D_7950;
const HIZ_SCALE: usize = 0x92D_7940;
const HIZ_MIN_Z: usize = 0x928_E5C0;

/// Offsets inside the CPU Hi-Z context (`*HIZ_CTX`): atomic pending job count, 12 tile min-z floats, 12 tile xy bounds, `128x72` depth buffer pointer.
const CTX_PENDING: usize = 0x1C18;
const CTX_TILE_Z: usize = 0x1C28;
const CTX_TILE_XY: usize = 0x1C60;
const CTX_HIZ_PTR: usize = 0x1D50;
const TILES: usize = 12;

/// Camera index base (`+0x58` = `CAMERA_IN_USE`, `+0x5C` = alternate) and TLS thread-flags offset (`[gs:0x58][slot]+0x12D8`), matching `0xbc7140` & `0x1518430`.
const CAM_IDX_BASE: usize = 0xA21_0CB8;
const TLS_FLAGS: usize = 0x12D8;
const CAMERA_LOOK: usize = 0xE0;

/// Kept static shadow-map table (`0x54` entries of `0x150` bytes).
const KEPT_MAPS: usize = 0x84C_57C0;
const KEPT_MAP_STRIDE: usize = 0x150;
const KEPT_MAP_COUNT: usize = 0x54;
const KEPT_MAP_NAME: usize = 0x130;
const KEPT_MAP_FLAGS: usize = 0x14B;
const KEPT_MAP_STATIC_GOOD: u8 = 0x08;

/// Offsets inside a lamp struct (`stride 0x3D0` in `0x8871f40`): flags words, unique name, kept map slot index (`i32`, `< 0` if none).
const LAMP_FLAGS_7C: usize = 0x7C;
const LAMP_FLAGS_80: usize = 0x80;
const LAMP_NAME: usize = 0x340;
const LAMP_MAP: usize = 0x354;
const LAMP_STANDING: u32 = 0x80;
const LAMP_MOVING: u32 = 0x100;
const LAMP_CACHED_EXTRA: u32 = 0x10_0000;

/// Conservative world-space AABB inflation (metres) around `0x51cbac0` against `128x72` Hi-Z pixel edges.
const AABB_PAD: f32 = 0.25;
/// Maximum squared camera position / look-vector difference between `CAMERAS[cam_idx]` and the lamp selector's `view`.
const MAX_EYE_DIFF_SQ: f32 = 0.01;
const MAX_LOOK_DIFF_SQ: f32 = 0.001;
/// Bright daytime window (hours, inclusive) in which outdoor sunlight washes out local lamp shadow maps (`08:00..=16:30`, inside `07:00..17:00`).
const DAY_START_HOUR: f32 = 8.0;
const DAY_END_HOUR: f32 = 16.5;
/// Maximum camera-indoors share (`0xAB4_BE0C`) treated as open-sky outdoors; outdoor storefront slides stay in `0.00..0.11`, tunnel/garage entry crosses `0.50`.
const OUTDOORS_MAX: f32 = 0.25;

/// Exact constants of `title+0xbabc50` tile-bounds reduction.
const BIG: f32 = 100_000_000.0;
const NEG_TWO: f32 = -2.0;
const EPS_POS: f32 = 9.999999747378752e-5; // 0x38D1_B717
const EPS_NEG: f32 = -9.999999747378752e-5; // 0xB8D1_B717
const FALLBACK_MIN: f32 = f32::from_bits(0xBF80_0347); // -1.0001
const FALLBACK_MAX: f32 = f32::from_bits(0xBF7F_F972); // -0.9999

/// Code checked before anything is put in place.
const CODE: [(usize, &[u8]); 13] = [
    (SELECT_CALL.0, &SELECT_CALL.1),
    (VISIBLE_CALL.0, &VISIBLE_CALL.1),
    (0x151_89D0, &[0xE8, 0xEB, 0x30, 0xCB, 0x03]),
    (0x151_8A7F, &[0x48, 0x8D, 0x15, 0x3A, 0xCD, 0xFA, 0x06, 0xF6, 0x84, 0x11, 0x4B, 0x01, 0x00, 0x00, 0x08]),
    (0x151_875E, &[0x8B, 0x81, 0xD8, 0x12, 0x00, 0x00]),
    (0x151_8C4D, &[0x44, 0x8B, 0xBB, 0x54, 0x03, 0x00, 0x00]),
    (0x151_8EE2, &[0x4C, 0x8B, 0x8B, 0x40, 0x03, 0x00, 0x00]),
    (0x4DD_4320, &[0x89, 0xC8, 0x48, 0x8D, 0x15, 0xB7, 0xA2, 0x4B, 0x04, 0x48, 0x8B, 0x04, 0xC2, 0x48, 0x8B, 0x80, 0x50, 0x1D, 0x00, 0x00, 0xC3]),
    (0xBAB_C00, &[0x56, 0x48, 0x83, 0xEC, 0x20, 0x8B, 0x81, 0x18, 0x1C, 0x00, 0x00, 0x85, 0xC0, 0x75, 0x0A, 0x48, 0x83, 0xC4, 0x20, 0x5E, 0xE9, 0x37, 0x00, 0x00]),
    (0xBAB_E04, &[0xC5, 0xFA, 0x11, 0x91, 0x30, 0x1D, 0x00, 0x00]),
    (0xBAB_E68, &[0xC5, 0xF8, 0x29, 0x81, 0x20, 0x1D, 0x00, 0x00, 0xC3]),
    (HIZ_QUERY, &[0x56, 0x57, 0x48, 0x81, 0xEC, 0x18, 0x01, 0x00, 0x00, 0x4C, 0x8B, 0x94, 0x24, 0x68, 0x01, 0x00]),
    (LAMP_BOUNDS, &[0x48, 0x81, 0xEC, 0xC8, 0x00, 0x00, 0x00, 0xC5, 0x78, 0x29, 0xBC, 0x24, 0xB0, 0x00, 0x00, 0x00]),
];

/// Places named by RIP-relative displacements in the title's code: `(target, disp_at, trailing_bytes)`.
const NAMED_AT: [(usize, usize, usize); 10] = [
    (SELECT_CALL.2, SELECT_CALL.0 + 1, 0),
    (VISIBLE_CALL.2, VISIBLE_CALL.0 + 1, 0),
    (LAMP_BOUNDS, 0x151_89D1, 0),
    (HIZ_QUERY, 0x644_75E, 0),
    (HIZ_ACTIVE, 0x325_8D94, 0),
    (HIZ_CTX, 0x4DD_4325, 0),
    (HIZ_VIEW_PROJ, 0x644_701, 0),
    (HIZ_SCALE, 0x644_59C, 0),
    (HIZ_MIN_Z, 0x644_60D, 0),
    (CAM_IDX_BASE, 0x151_87A0, 0),
];

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Vec4([f32; 4]);

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Aabb {
    min: Vec4,
    max: Vec4,
}

#[derive(Clone, Copy)]
struct FrameCtx {
    base: usize,
    view_proj: *const [f32; 16],
    hi_z: *const u8,
    eye_pos: Vec4,
    look: [f32; 3],
    scale_vec: Vec4,
    min_z: f32,
    tile_bounds: Vec4,
    tile_min_z: Vec4,
}

#[derive(Clone, Copy)]
enum FrameMode {
    /// `DAY_LAMPS_AT_SPEED`: bright dry daytime outdoors at driving speed — skip eligible moving lamp shadow maps.
    DayAtSpeed { base: usize },
    /// `LAMPS_HIDDEN`: CPU Hi-Z occlusion culling behind static buildings.
    HiZ(FrameCtx),
}

type SelectFn = unsafe extern "system" fn();
type MainVisibleFn = unsafe extern "system" fn(*const u8, *const u8, f32) -> u8;
type LampBoundsFn = unsafe extern "system" fn(*const u8, *mut Aabb, *const Vec4);
type HiZQueryFn = unsafe extern "system" fn(
    *mut Vec4,
    u8,
    *const [f32; 16],
    *const Vec4,
    f32,
    *const u8,
    *const Vec4,
    *const Vec4,
    *const Vec4,
    *const Vec4,
    *const Vec4,
    *const Vec4,
);

static BASE: AtomicUsize = AtomicUsize::new(0);
static CLOCK: AtomicUsize = AtomicUsize::new(0);
/// Counters since the last log line (each guard and skip reason counted separately).
static COUNTS: [AtomicU64; 17] = [const { AtomicU64::new(0) }; 17];
static DAY_COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

const D_FRAMES: usize = 0;
const D_ACTIVE: usize = 1;
const D_SLOW: usize = 2;
const D_NIGHT: usize = 3;
const D_RAIN: usize = 4;
const D_INDOORS: usize = 5;
const D_CUTSCENE: usize = 6;
const D_MIRROR: usize = 7;
const D_CLOSE: usize = 8;
const D_AIMING: usize = 9;
const D_CULLED: usize = 10;
const D_SKIP_STATIC: usize = 11;

const C_FRAMES: usize = 0;
const C_READY: usize = 1;
const C_MIRROR: usize = 2;
const C_CUT: usize = 3;
const C_CUTSCENE: usize = 4;
const C_MODE: usize = 5;
const C_CLOSE: usize = 6;
const C_AIMING: usize = 7;
const C_HIZ_OFF: usize = 8;
const C_PENDING: usize = 9;
const C_CAM: usize = 10;
const C_TESTED: usize = 11;
const C_CULLED: usize = 12;
const C_KEPT: usize = 13;
const C_SKIP_CAM: usize = 14;
const C_SKIP_STATIC: usize = 15;
const C_SKIP_AABB: usize = 16;

thread_local! {
    static FRAME: Cell<Option<FrameMode>> = const { Cell::new(None) };
}

struct ClearFrame;
impl Drop for ClearFrame {
    fn drop(&mut self) {
        FRAME.with(|cell| cell.set(None));
    }
}

/// Exact x86 `vminss(a, b)` (`if a < b { a } else { b }`) and `vmaxps(a, b)` (`if a > b { a } else { b }`).
#[inline]
fn min_ss(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

#[inline]
fn max_ss(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

/// Reduces the 12 tile min-z values (`ctx + 0x1C28`) and 12 tile screen bounds (`ctx + 0x1C60`) into `(tile_bounds, tile_min_z)` matching `title+0xbabc50`.
fn reduce_tiles(z_tiles: &[f32; TILES], xy_tiles: &[[f32; 4]; TILES]) -> (Vec4, Vec4) {
    let mut min_z = f32::MAX;
    let mut min_xy = [f32::MAX, f32::MAX];
    let mut max_xy = [-f32::MAX, -f32::MAX];
    for &z in z_tiles {
        min_z = min_ss(z, min_z);
    }
    for t in xy_tiles {
        min_xy[0] = min_ss(t[0], min_xy[0]);
        min_xy[1] = min_ss(t[1], min_xy[1]);
        max_xy[0] = max_ss(t[2], max_xy[0]);
        max_xy[1] = max_ss(t[3], max_xy[1]);
    }
    let lo = [0, 1].map(|k| if 0.0 <= min_xy[k] && min_xy[k] < BIG { min_xy[k] + EPS_NEG } else { FALLBACK_MIN });
    let hi = [0, 1].map(|k| if NEG_TWO < max_xy[k] && max_xy[k] < BIG { max_xy[k] + EPS_POS } else { FALLBACK_MAX });
    (Vec4([lo[0], lo[1], hi[0], hi[1]]), Vec4([min_z; 4]))
}

/// Whether `view`'s camera position and look vector match the Hi-Z camera within tight tolerances (non-finite values never match).
fn same_camera(a_eye: [f32; 3], a_look: [f32; 3], b_eye: [f32; 3], b_look: [f32; 3]) -> bool {
    let dist_sq = |a: [f32; 3], b: [f32; 3]| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2);
    let d_eye = dist_sq(a_eye, b_eye);
    let d_look = dist_sq(a_look, b_look);
    d_eye.is_finite() && d_look.is_finite() && d_eye <= MAX_EYE_DIFF_SQ && d_look <= MAX_LOOK_DIFF_SQ
}

/// Whether a lamp is eligible for CPU Hi-Z occlusion culling: must cast moving shadows, and if it uses a kept static map that map must already be built & valid.
fn eligible(flags_7c: u32, flags_80: u32, has_valid_static: bool) -> bool {
    if (flags_7c & LAMP_MOVING) == 0 {
        return false;
    }
    let uses_static_cache = (flags_7c & LAMP_STANDING) != 0 || (flags_80 & LAMP_CACHED_EXTRA) != 0;
    !uses_static_cache || has_valid_static
}

/// Inflates `aabb` by `pad` on x, y, z and returns `false` if any coordinate is non-finite.
fn pad_aabb(aabb: &mut Aabb, pad: f32) -> bool {
    for k in 0..3 {
        let lo = aabb.min.0[k] - pad;
        let hi = aabb.max.0[k] + pad;
        if !lo.is_finite() || !hi.is_finite() || lo > hi {
            return false;
        }
        aabb.min.0[k] = lo;
        aabb.max.0[k] = hi;
    }
    aabb.min.0[3] = 0.0;
    aabb.max.0[3] = 0.0;
    true
}

/// Interprets `title+0x4835f10`'s 4-float output: hidden iff any lane is `<= 0.0` (NaN is conservatively treated as visible).
fn is_hidden(out: [f32; 4]) -> bool {
    out.iter().any(|&v| v <= 0.0)
}

/// Whether the title's `[hour, minute, second]` clock lies inside bright midday sun (`08:00..=16:30`); invalid values fail closed (`false`).
fn is_bright_day([hour, minute, second]: [i32; 3]) -> bool {
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..60).contains(&second) {
        return false;
    }
    let h = hour as f32 + minute as f32 / 60.0 + second as f32 / 3600.0;
    (DAY_START_HOUR..=DAY_END_HOUR).contains(&h)
}

/// Whether the camera-indoors share (`0xAB4_BE0C`) is clearly open-sky outdoors; non-finite or negative values fail closed (`false`).
fn is_outdoors(indoors: f32) -> bool {
    indoors.is_finite() && indoors >= 0.0 && indoors < OUTDOORS_MAX
}

/// Checks whether `DAY_LAMPS_AT_SPEED` should skip eligible moving local-lamp shadow maps on this frame.
///
/// # Safety
/// Called on the update-graph thread inside `0x1518420`, with `view_guards`, `INDOORS`, and `CLOCK` verified in `install`.
unsafe fn prepare_day(base: usize) -> Option<FrameMode> {
    DAY_COUNTS[D_FRAMES].fetch_add(1, Relaxed);
    if !crate::render::samplers::is_fast() {
        DAY_COUNTS[D_SLOW].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: verified by `view_guards::verify` in `place`. (`check_cut = false`: V04 speed already resets on cuts.)
    if let Some(h) = unsafe { view_guards::hold(base, false) } {
        let c = match h {
            Hold::Mirror => D_MIRROR,
            Hold::Cutscene | Hold::Mode | Hold::Cut => D_CUTSCENE,
        };
        DAY_COUNTS[c].fetch_add(1, Relaxed);
        return None;
    }
    if super::is_looked_at_closely() {
        DAY_COUNTS[D_CLOSE].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: the title's program of this build lies at `base`.
    if unsafe { super::aim_range::is_aiming(base) } {
        DAY_COUNTS[D_AIMING].fetch_add(1, Relaxed);
        return None;
    }
    let clock = CLOCK.load(Acquire);
    if clock == 0 {
        DAY_COUNTS[D_NIGHT].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: mapped title clock (`weekday, day, month, year, hour, minute, second`), verified via `hooks.weather`.
    let hms = unsafe { ((clock + 16) as *const [i32; 3]).read_volatile() };
    if !is_bright_day(hms) {
        DAY_COUNTS[D_NIGHT].fetch_add(1, Relaxed);
        return None;
    }
    if rain::is_raining(base) {
        DAY_COUNTS[D_RAIN].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: `INDOORS` (`0xAB4_BE0C`) is verified by `probe_rest::light_is_there` in `install`.
    let indoors = unsafe { ((base + INDOORS) as *const f32).read_volatile() };
    if !is_outdoors(indoors) {
        DAY_COUNTS[D_INDOORS].fetch_add(1, Relaxed);
        return None;
    }
    DAY_COUNTS[D_ACTIVE].fetch_add(1, Relaxed);
    Some(FrameMode::DayAtSpeed { base })
}

/// Prepares the wait-free Hi-Z snapshot for this frame's `0x1518430` call, or returns `None` if guarded or not ready.
///
/// # Safety
/// Called on the update-graph thread inside `0x1518420`, strictly after `0xbc7120` and strictly before `0x3d83340`.
unsafe fn prepare(base: usize) -> Option<FrameCtx> {
    COUNTS[C_FRAMES].fetch_add(1, Relaxed);
    // SAFETY: verified by `view_guards::verify` in `place`.
    if let Some(h) = unsafe { view_guards::hold(base, true) } {
        let c = match h {
            Hold::Cutscene => C_CUTSCENE,
            Hold::Mode => C_MODE,
            Hold::Mirror => C_MIRROR,
            Hold::Cut => C_CUT,
        };
        COUNTS[c].fetch_add(1, Relaxed);
        return None;
    }
    if super::is_looked_at_closely() {
        COUNTS[C_CLOSE].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: the title's program of this build lies at `base`.
    if unsafe { super::aim_range::is_aiming(base) } {
        COUNTS[C_AIMING].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: `[HIZ_ACTIVE]` is set to 1 in `0x3258d80` (task 8) and cleared to 0 in `0x80cff0` (task 74, after us).
    let active = unsafe { ((base + HIZ_ACTIVE) as *const u8).read_volatile() };
    if active != 1 {
        COUNTS[C_HIZ_OFF].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: slot 0 CPU Hi-Z context pointer.
    let ctx = unsafe { ((base + HIZ_CTX) as *const *const u8).read_volatile() };
    if ctx.is_null() || (ctx as usize) & 0xF != 0 {
        COUNTS[C_HIZ_OFF].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: `ctx + 0x1C18` is the 4-byte atomic countdown decremented with `lock xadd -1` by every occlusion worker.
    let pending = unsafe { AtomicI32::from_ptr(ctx.add(CTX_PENDING) as *mut i32).load(Acquire) };
    if pending != 0 {
        COUNTS[C_PENDING].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: with `pending == 0` (Acquire), all 12 tile workers have finished writing Hi-Z and tile bounds (Release).
    let hi_z = unsafe { (ctx.add(CTX_HIZ_PTR) as *const *const u8).read_volatile() };
    if hi_z.is_null() {
        COUNTS[C_HIZ_OFF].fetch_add(1, Relaxed);
        return None;
    }
    let tls = super::thread_block();
    if tls == 0 {
        COUNTS[C_CAM].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: matches `0xbc718d..0xbc71ea` and `0x1518752..0x15187ac`.
    let cam_idx = unsafe {
        let flags = ((tls + TLS_FLAGS) as *const u32).read_volatile();
        let off = if (flags & 0x26) != 0 { 0x5C } else { 0x58 };
        ((base + CAM_IDX_BASE + off) as *const u32).read_volatile() as usize
    };
    if cam_idx >= 2 {
        COUNTS[C_CAM].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: `cam_idx < 2`; all globals and tile arrays are initialized by `0xbc7120` and immutable until task 74.
    let (eye_pos, look, scale_vec, min_z, z_tiles, xy_tiles) = unsafe {
        let cam = base + CAMERAS + cam_idx * CAMERA;
        let eye: [f32; 4] = ((cam + CAMERA_PLACE) as *const [f32; 4]).read_volatile();
        let look4: [f32; 4] = ((cam + CAMERA_LOOK) as *const [f32; 4]).read_volatile();
        let scale = ((base + HIZ_SCALE + cam_idx * 8) as *const f32).read_volatile();
        let min_z = ((base + HIZ_MIN_Z + cam_idx * 16) as *const f32).read_volatile();
        let z_tiles = (ctx.add(CTX_TILE_Z) as *const [f32; TILES]).read();
        let xy_tiles = (ctx.add(CTX_TILE_XY) as *const [[f32; 4]; TILES]).read();
        (Vec4(eye), [look4[0], look4[1], look4[2]], Vec4([scale; 4]), min_z, z_tiles, xy_tiles)
    };
    if !scale_vec.0[0].is_finite() || !min_z.is_finite() {
        COUNTS[C_CAM].fetch_add(1, Relaxed);
        return None;
    }
    let (tile_bounds, tile_min_z) = reduce_tiles(&z_tiles, &xy_tiles);
    COUNTS[C_READY].fetch_add(1, Relaxed);
    Some(FrameCtx { base, view_proj: (base + HIZ_VIEW_PROJ) as *const [f32; 16], hi_z, eye_pos, look, scale_vec, min_z, tile_bounds, tile_min_z })
}

/// Checks whether `lamp` has a valid, already-built kept static shadow map in `0x84c57c0`.
///
/// # Safety
/// `lamp` is a valid lamp entry passed by `0x1518430` and `base` is the mapped title image.
unsafe fn has_valid_kept_map(base: usize, lamp: *const u8) -> bool {
    // SAFETY: offsets verified in `CODE` (`0x1518a7f`, `0x1518c4d`, `0x1518ee2`).
    unsafe {
        let map_idx = (lamp.add(LAMP_MAP) as *const i32).read_volatile();
        if !(0..KEPT_MAP_COUNT as i32).contains(&map_idx) {
            return false;
        }
        let slot = (base + KEPT_MAPS + map_idx as usize * KEPT_MAP_STRIDE) as *const u8;
        let lamp_name = (lamp.add(LAMP_NAME) as *const u64).read_volatile();
        let slot_name = (slot.add(KEPT_MAP_NAME) as *const u64).read_volatile();
        let slot_flags = slot.add(KEPT_MAP_FLAGS).read_volatile();
        slot_name == lamp_name && (slot_flags & KEPT_MAP_STATIC_GOOD) != 0
    }
}

/// Replacement for `call 0x1518430` at `0x1518424`.
unsafe extern "system" fn select() {
    let base = BASE.load(Acquire);
    let mode = if base != 0 {
        let day = if DAY_LAMPS_AT_SPEED.is_in_place() && DAY_LAMPS_AT_SPEED.works() {
            // SAFETY: called from `0x1518420` in the update graph.
            unsafe { prepare_day(base) }
        } else {
            None
        };
        day.or_else(|| {
            if LAMPS_HIDDEN.is_in_place() && LAMPS_HIDDEN.works() {
                // SAFETY: called from `0x1518420` in the update graph.
                unsafe { prepare(base) }.map(FrameMode::HiZ)
            } else {
                None
            }
        })
    } else {
        None
    };
    let _clear = ClearFrame;
    FRAME.with(|cell| cell.set(mode));
    // SAFETY: the title's own `0x1518430`, taking no arguments.
    unsafe { std::mem::transmute::<usize, SelectFn>(base + SELECT_CALL.2)() };
}

/// Replacement for `call 0x4f1c9c0` at `0x328142c` (main-camera frustum visibility inside `0x3281320`).
unsafe extern "system" fn main_visible(lamp: *const u8, view: *const u8, dist: f32) -> u8 {
    let base = BASE.load(Acquire);
    // SAFETY: the title's own `0x4f1c9c0` with its exact arguments.
    let visible = unsafe { std::mem::transmute::<usize, MainVisibleFn>(base + VISIBLE_CALL.2)(lamp, view, dist) };
    if visible == 0 || lamp.is_null() || view.is_null() {
        return visible;
    }
    let Some(mode) = FRAME.with(Cell::get) else {
        return 1;
    };
    match mode {
        FrameMode::DayAtSpeed { base } => {
            // SAFETY: `lamp` is a valid lamp entry passed by `0x1518430`.
            let (flags_7c, flags_80) = unsafe {
                (
                    (lamp.add(LAMP_FLAGS_7C) as *const u32).read_volatile(),
                    (lamp.add(LAMP_FLAGS_80) as *const u32).read_volatile(),
                )
            };
            let needs_static = (flags_7c & LAMP_MOVING) != 0 && ((flags_7c & LAMP_STANDING) != 0 || (flags_80 & LAMP_CACHED_EXTRA) != 0);
            // SAFETY: `lamp` is a valid lamp entry and `base` is the mapped title image.
            let valid_static = needs_static && unsafe { has_valid_kept_map(base, lamp) };
            if !eligible(flags_7c, flags_80, valid_static) {
                DAY_COUNTS[D_SKIP_STATIC].fetch_add(1, Relaxed);
                return 1;
            }
            DAY_COUNTS[D_CULLED].fetch_add(1, Relaxed);
            0
        }
        FrameMode::HiZ(ctx) => {
            // SAFETY: `view` is the `0x730`-byte viewport just read by `0x4f1c9c0`; `lamp` is a valid lamp entry.
            let (view_eye, view_look, flags_7c, flags_80) = unsafe {
                let eye4 = (view.add(CAMERA_PLACE) as *const [f32; 4]).read_volatile();
                let look4 = (view.add(CAMERA_LOOK) as *const [f32; 4]).read_volatile();
                let flags_7c = (lamp.add(LAMP_FLAGS_7C) as *const u32).read_volatile();
                let flags_80 = (lamp.add(LAMP_FLAGS_80) as *const u32).read_volatile();
                ([eye4[0], eye4[1], eye4[2]], [look4[0], look4[1], look4[2]], flags_7c, flags_80)
            };
            if !same_camera(view_eye, view_look, [ctx.eye_pos.0[0], ctx.eye_pos.0[1], ctx.eye_pos.0[2]], ctx.look) {
                COUNTS[C_SKIP_CAM].fetch_add(1, Relaxed);
                return 1;
            }
            let needs_static = (flags_7c & LAMP_MOVING) != 0 && ((flags_7c & LAMP_STANDING) != 0 || (flags_80 & LAMP_CACHED_EXTRA) != 0);
            // SAFETY: `lamp` is a valid lamp entry and `ctx.base` is the mapped title image.
            let valid_static = needs_static && unsafe { has_valid_kept_map(ctx.base, lamp) };
            if !eligible(flags_7c, flags_80, valid_static) {
                COUNTS[C_SKIP_STATIC].fetch_add(1, Relaxed);
                return 1;
            }
            let zero = Vec4([0.0; 4]);
            let mut aabb = Aabb { min: Vec4([f32::MAX; 4]), max: Vec4([-f32::MAX; 4]) };
            // SAFETY: `0x51cbac0` computes the world-space AABB into a 16-byte aligned `Aabb` from a 16-byte aligned zero offset.
            unsafe { std::mem::transmute::<usize, LampBoundsFn>(ctx.base + LAMP_BOUNDS)(lamp, &mut aabb, &zero) };
            if !pad_aabb(&mut aabb, AABB_PAD) {
                COUNTS[C_SKIP_AABB].fetch_add(1, Relaxed);
                return 1;
            }
            let mut out = Vec4([1.0; 4]);
            // SAFETY: all vector arguments are 16-byte aligned `Vec4`; `ctx.hi_z` and `ctx.view_proj` are complete and read-only for this frame.
            unsafe {
                std::mem::transmute::<usize, HiZQueryFn>(ctx.base + HIZ_QUERY)(
                    &mut out,
                    0,
                    ctx.view_proj,
                    &ctx.scale_vec,
                    ctx.min_z,
                    ctx.hi_z,
                    &ctx.eye_pos,
                    &aabb.min,
                    &aabb.max,
                    &zero,
                    &ctx.tile_bounds,
                    &ctx.tile_min_z,
                );
            }
            COUNTS[C_TESTED].fetch_add(1, Relaxed);
            if is_hidden(out.0) {
                COUNTS[C_CULLED].fetch_add(1, Relaxed);
                0
            } else {
                COUNTS[C_KEPT].fetch_add(1, Relaxed);
                1
            }
        }
    }
}

/// For the log: how many frames had CPU Hi-Z ready and how many moving lamps were culled behind buildings.
pub(crate) fn line() -> Option<String> {
    let counts = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    told(&counts)
}

/// For the log: how often `DAY_LAMPS_AT_SPEED` skipped moving local-lamp shadow maps outdoors in bright daylight at speed.
pub(crate) fn day_speed_line() -> Option<String> {
    let counts = std::array::from_fn(|i| DAY_COUNTS[i].swap(0, Relaxed));
    told_day(&counts, crate::render::samplers::camera_speed_mps())
}

fn told_day(c: &[u64; 12], mps: f32) -> Option<String> {
    (c[D_FRAMES] > 0).then(|| {
        format!(
            "daytime lamps at speed: active in {} of {} frames ({mps:.1} m/s; held: {} slow, {} dusk/night, {} rain, {} indoors, {} cutscene/mode, {} mirror, {} close, {} aiming), {} moving lamps skipped ({} static kept)",
            c[D_ACTIVE],
            c[D_FRAMES],
            c[D_SLOW],
            c[D_NIGHT],
            c[D_RAIN],
            c[D_INDOORS],
            c[D_CUTSCENE],
            c[D_MIRROR],
            c[D_CLOSE],
            c[D_AIMING],
            c[D_CULLED],
            c[D_SKIP_STATIC],
        )
    })
}

fn told(c: &[u64; 17]) -> Option<String> {
    (c[C_FRAMES] > 0).then(|| {
        format!(
            "hidden lamps' maps: in {} of {} frames (held: {} mirror, {} cut, {} cutscene, {} mode, {} close, {} aiming, {} hiz-off, {} pending, {} cam), {} of {} tested moving lamps culled behind buildings ({} kept; skipped: {} cam, {} static, {} aabb)",
            c[C_READY],
            c[C_FRAMES],
            c[C_MIRROR],
            c[C_CUT],
            c[C_CUTSCENE],
            c[C_MODE],
            c[C_CLOSE],
            c[C_AIMING],
            c[C_HIZ_OFF],
            c[C_PENDING],
            c[C_CAM],
            c[C_CULLED],
            c[C_TESTED],
            c[C_KEPT],
            c[C_SKIP_CAM],
            c[C_SKIP_STATIC],
            c[C_SKIP_AABB],
        )
    })
}

/// # Safety
/// See [`super::install`].
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if let Some((rva, _)) = CODE.iter().find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
        return Err(format!("+{rva:#x} is not the code expected"));
    }
    if let Some((place, at, after)) = NAMED_AT.iter().find(|&&(place, at, after)| leads(at, code(at, 4).try_into().unwrap_or_default(), after) != place) {
        return Err(format!("the code at +{at:#x} does not name +{place:#x}"));
    }
    // SAFETY: by contract.
    unsafe { view_guards::verify(base) }?;
    BASE.store(base, Release);
    // (Install the inner visibility site first: without `select`, `FRAME` stays `None` so it passes straight through.)
    // SAFETY: by contract; bytes are verified above and signatures match.
    unsafe { xiaohu_native_loader::call_site(base + VISIBLE_CALL.0, &VISIBLE_CALL.1, main_visible as *const () as usize) }
        .map_err(|e| format!("+{:#x}: {e}", VISIBLE_CALL.0))?;
    // SAFETY: as above.
    unsafe { xiaohu_native_loader::call_site(base + SELECT_CALL.0, &SELECT_CALL.1, select as *const () as usize) }
        .map_err(|e| format!("+{:#x}: {e}", SELECT_CALL.0))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let hidden = LAMPS_HIDDEN.wanted();
    let day_speed = DAY_LAMPS_AT_SPEED.wanted();
    if !hidden && !day_speed {
        return;
    }
    let clock = if day_speed {
        super::places().ok().and_then(|h| h.weather.as_ref()).map_or(0, |w| base + w.globals.clock)
    } else {
        0
    };
    let day_ready = if day_speed {
        if clock == 0 {
            Err("the title's clock is not in the hooks table".to_owned())
        } else {
            // SAFETY: by contract.
            unsafe { light_is_there(base) }
        }
    } else {
        Ok(())
    };
    let want_day = day_speed && day_ready.is_ok();
    if let Err(e) = day_ready {
        DAY_LAMPS_AT_SPEED.is_not(&e);
    }
    if !hidden && !want_day {
        return;
    }
    if want_day {
        CLOCK.store(clock, Release);
    }
    // SAFETY: by contract.
    match unsafe { place(base) } {
        Ok(()) => {
            if hidden {
                LAMPS_HIDDEN.is_there("lamps behind buildings skip their dynamic shadow maps via the CPU occluder buffer; the log's line \"hidden lamps' maps:\" counts them");
            }
            if want_day {
                DAY_LAMPS_AT_SPEED.is_there("outdoors in bright dry daylight at driving speed, moving lamps skip their dynamic shadow maps; the log's line \"daytime lamps at speed:\" counts them");
            }
        }
        Err(e) => {
            if hidden {
                LAMPS_HIDDEN.is_not(&e);
            }
            if want_day {
                DAY_LAMPS_AT_SPEED.is_not(&e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_reduction_matches_empty_and_populated_tiles() {
        let empty_z = [f32::MAX; TILES];
        let empty_xy = [[f32::MAX, f32::MAX, -f32::MAX, -f32::MAX]; TILES];
        let (bounds, min_z) = reduce_tiles(&empty_z, &empty_xy);
        assert_eq!(bounds.0, [FALLBACK_MIN, FALLBACK_MIN, FALLBACK_MAX, FALLBACK_MAX]);
        assert_eq!(min_z.0, [f32::MAX; 4]);

        let mut z = [10.0; TILES];
        z[7] = 2.5;
        let mut xy = [[f32::MAX, f32::MAX, -f32::MAX, -f32::MAX]; TILES];
        xy[0] = [10.0, 20.0, 50.0, 60.0];
        xy[11] = [4.0, 25.0, 90.0, 40.0];
        let (bounds, min_z) = reduce_tiles(&z, &xy);
        assert_eq!(bounds.0, [4.0 + EPS_NEG, 20.0 + EPS_NEG, 90.0 + EPS_POS, 60.0 + EPS_POS]);
        assert_eq!(min_z.0, [2.5; 4]);
    }

    #[test]
    fn only_moving_lamps_with_built_static_or_dynamic_only_are_eligible() {
        assert!(!eligible(LAMP_STANDING, 0, true), "static-only lamp must never be culled");
        assert!(!eligible(LAMP_STANDING | LAMP_MOVING, 0, false), "unbuilt static map must not be deferred");
        assert!(eligible(LAMP_STANDING | LAMP_MOVING, 0, true), "built static + moving lamp is eligible");
        assert!(eligible(LAMP_MOVING, 0, false), "dynamic-only lamp (headlights) is eligible");
        assert!(!eligible(LAMP_MOVING, LAMP_CACHED_EXTRA, false), "extra-cached lamp without built static stays");
        assert!(eligible(LAMP_MOVING, LAMP_CACHED_EXTRA, true), "extra-cached lamp with built static is eligible");
    }

    #[test]
    fn aabb_padding_camera_check_and_hidden_result_are_conservative() {
        let mut aabb = Aabb { min: Vec4([1.0, 2.0, 3.0, 0.0]), max: Vec4([4.0, 5.0, 6.0, 0.0]) };
        assert!(pad_aabb(&mut aabb, AABB_PAD));
        assert_eq!(aabb.min.0, [0.75, 1.75, 2.75, 0.0]);
        assert_eq!(aabb.max.0, [4.25, 5.25, 6.25, 0.0]);

        let mut bad = Aabb { min: Vec4([f32::NAN, 0.0, 0.0, 0.0]), max: Vec4([1.0; 4]) };
        assert!(!pad_aabb(&mut bad, AABB_PAD));

        assert!(same_camera([10.0, 20.0, 30.0], [0.0, 1.0, 0.0], [10.02, 20.0, 30.0], [0.0, 1.0, 0.0]));
        assert!(!same_camera([10.0, 20.0, 30.0], [0.0, 1.0, 0.0], [12.0, 20.0, 30.0], [0.0, 1.0, 0.0]));
        assert!(!same_camera([10.0, 20.0, 30.0], [0.0, 1.0, 0.0], [10.0, 20.0, 30.0], [1.0, 0.0, 0.0]));

        assert!(is_hidden([0.0; 4]));
        assert!(is_hidden([1.0, -0.1, 1.0, 1.0]));
        assert!(!is_hidden([1.0; 4]));
        assert!(!is_hidden([f32::MAX; 4]));
        assert!(!is_hidden([f32::NAN; 4]), "NaN must be treated as visible");
    }

    #[test]
    fn call_displacements_and_log_line_match() {
        assert_eq!(leads(SELECT_CALL.0 + 1, SELECT_CALL.1[1..].try_into().unwrap(), 0), SELECT_CALL.2);
        assert_eq!(leads(VISIBLE_CALL.0 + 1, VISIBLE_CALL.1[1..].try_into().unwrap(), 0), VISIBLE_CALL.2);
        assert_eq!(align_of::<Vec4>(), 16);
        assert_eq!(size_of::<Aabb>(), 32);
        assert!(told(&[0; 17]).is_none());
        let line = told(&[100, 90, 1, 2, 1, 0, 1, 1, 1, 2, 1, 500, 320, 180, 3, 35, 2]).unwrap();
        assert!(line.starts_with("hidden lamps' maps: in 90 of 100 frames (held: 1 mirror, 2 cut, 1 cutscene, 0 mode, 1 close, 1 aiming, 1 hiz-off, 2 pending, 1 cam)"), "{line}");
        assert!(line.contains("320 of 500 tested moving lamps culled behind buildings (180 kept; skipped: 3 cam, 35 static, 2 aabb)"), "{line}");
    }

    #[test]
    fn daytime_and_outdoors_guards_fail_closed_and_format_log_line() {
        assert!(!is_bright_day([7, 59, 59]));
        assert!(is_bright_day([8, 0, 0]));
        assert!(is_bright_day([12, 30, 0]));
        assert!(is_bright_day([16, 30, 0]));
        assert!(!is_bright_day([16, 30, 1]));
        assert!(!is_bright_day([23, 0, 0]));
        assert!(!is_bright_day([-1, 0, 0]));
        assert!(!is_bright_day([24, 0, 0]));
        assert!(!is_bright_day([12, 60, 0]));

        assert!(is_outdoors(0.0));
        assert!(is_outdoors(0.11), "outdoor storefront slide stays outdoors");
        assert!(is_outdoors(0.24));
        assert!(!is_outdoors(0.25), "tunnel mouth holds off before crossing 0.5");
        assert!(!is_outdoors(0.5));
        assert!(!is_outdoors(-0.01));
        assert!(!is_outdoors(f32::NAN));
        assert!(!is_outdoors(f32::INFINITY));

        assert!(told_day(&[0; 12], 0.0).is_none());
        let line = told_day(&[100, 80, 10, 2, 1, 3, 1, 1, 1, 1, 640, 24], 24.5).unwrap();
        assert!(line.starts_with("daytime lamps at speed: active in 80 of 100 frames (24.5 m/s; held: 10 slow, 2 dusk/night, 1 rain, 3 indoors, 1 cutscene/mode, 1 mirror, 1 close, 1 aiming)"), "{line}");
        assert!(line.ends_with("640 moving lamps skipped (24 static kept)"), "{line}");
    }
}
