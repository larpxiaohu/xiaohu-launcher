//! Off-screen and far-away people skip face and cloth GPU neural networks (`XIAOHU_NATIVE_PC_FACE_REACH=1`; off by itself until measured and looked at).
//!
//! Each frame the title runs small GPU neural networks (`title+0x6E9390`, `CS_MatMulOperation`, `CS_SiluOperation`, etc. in render phase 36) for facial
//! wrinkles and cloth micro-deformations. Every call to `0x6E9390` comes from only two job functions in this build:
//!
//! 1. `title+0x2BB3E70` (one call at `+0x2BB416D`): per-entity character ML nets. Reads `entity = *(job_ctx + 0x40)` and looks up ped visibility/LOD
//!    component `0x0ABBE8D0` (`vis` at `+0xE8`, `look_lod` at `+0xA4`, raw camera distance in metres at `+0x6C`). Its gate (`+0x4FB2390`) still lets
//!    off-screen proximity peds (`vis == 4`) run out to 20 m and runs all on-screen peds regardless of pixel size.
//! 2. `title+0x48B1350` (three calls at `+0x48B158F`, `+0x48B1654`, `+0x48B16C6`): per-rig ML nets. Reads `owner = *(job_ctx + 0x50)`, where
//!    `0x53EA4A0 -> 0x2BAB350` copied `vis` (`+0x64`), `look_lod` (`+0x65`) and adjusted `joint_lod` (`+0x66`; `vis` is initialized to `0xFF` for non-peds).
//!    When a native mask check fails, `0x48B1350` calls `title+0x3AA910(net)` to release GPU slots `[net+0x40]`/`[net+0x58]` and zero output callbacks; on
//!    the next run, `0x6E9390 -> 0x6E9A30` re-allocates them automatically.
//!
//! **What this skips.**
//!
//! * **Off-screen (zero pixels changed):** whenever `(vis & 0x0B) == 0` (neither main camera bit `0x01`, nor reflection bit `0x02`, nor forced/cutscene bit
//!   `0x08`), the net is skipped. Skinned meshes and shadow maps still animate normally; only 1-3 mm ML micro-deformations are omitted.
//! * **Far / sub-pixel faces and cloth:** when `(vis & 0x08) == 0`, `0x2BB3E70` skips nets beyond `XIAOHU_NATIVE_PC_FACE_REACH_M` metres (default `10.0`,
//!   where a 0.20 m face is ~16 drawn pixels tall at 1440p DLSS Balanced and a 2 mm wrinkle is ~0.16 px; `0` disables the distance tier), and `0x48B1350`
//!   skips nets at `look_lod >= XIAOHU_NATIVE_PC_FACE_REACH_LOD` (default `1`, keeping `look_lod == 0` near peds and the player at full 60 Hz; `0` disables
//!   the LOD tier so only off-screen peds skip).
//!
//! Skips inside `0x48B1350` call `0x3AA910(net)` (matching `+0x48B1596`/`+0x48B1663`/`+0x48B16CD`); skips inside `0x2BB3E70` return directly (matching
//! `+0x2BB4140..+0x2BB4156 -> +0x2BB4172`). Never skips during cutscenes (`script_watch::cutscene_plays` or `MODE >= 2`), Photo Mode / close inspection
//! (`is_looked_at_closely`), aiming/scopes (`aim_range::is_aiming`), or while `FACE_REACH` is held off.
//! **At driving speed (`XIAOHU_NATIVE_PC_FACES_AT_SPEED=1`; off by default).** Shares the exact same hooks and leaves standing, walking, cutscenes, aiming
//! and Photo Mode completely untouched; while moving at driving speed (`>= 9 m/s` on, `<= 5 m/s` off via V04's shared speed measure), skips off-screen and
//! `> 6.0 m` (`2bb`) / `look_lod >= 1` (`48b`) face and cloth ML networks, always keeping the player and anyone within 6 m (`look_lod == 0`) at full 60 Hz.
use std::cell::Cell;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

use super::parts::{FACE_REACH, FACES_AT_SPEED, FACES_OFFSCREEN};

/// The two sole callers of [`RUN_NET`], the GPU ML network runner, and its slot-release helper.
const CALLER_2BB: usize = 0x2BB_3E70;
const CALLER_2BB_ENTRY: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];
const CALLER_48B: usize = 0x48B_1350;
const CALLER_48B_ENTRY: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];
const RUN_NET: usize = 0x6E_9390;
const RUN_NET_ENTRY: [u8; 16] = [0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x58];
const RELEASE_NET: usize = 0x3A_A910;
const RELEASE_NET_ENTRY: [u8; 14] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x8B, 0x41, 0x40, 0x83, 0xF8, 0xFF, 0x75, 0x3F];

/// The four verified `call 0x6E9390` sites across the entire image.
const CALL_2BB_RUN: (usize, [u8; 5]) = (0x2BB_416D, [0xE8, 0x1E, 0x52, 0xB3, 0xFD]);
const CALL_48B_RUNS: [(usize, [u8; 5]); 3] = [
    (0x48B_158F, [0xE8, 0xFC, 0x7D, 0xE3, 0xFB]),
    (0x48B_1654, [0xE8, 0x37, 0x7D, 0xE3, 0xFB]),
    (0x48B_16C6, [0xE8, 0xC5, 0x7C, 0xE3, 0xFB]),
];

/// Engine globals: ped visibility/LOD component type index (`u8`) and play/cutscene mode (`u32`, `>= 2` is cutscene).
const COMP_IDX: usize = 0xABB_E8D0;
const MODE: usize = 0x925_1CD0;

/// Struct offsets verified by [`CODE`].
const JOB_2BB_ENTITY: usize = 0x40;
const ENTITY_SLOTS: usize = 0x18;
const ENTITY_SLOTS_PER_TYPE: usize = 6;
const ENTITY_COMPS: usize = 0xA0;
const ENTITY_SLOT_NONE: u8 = 0x1E;
const COMP_DIST_M: usize = 0x6C;
const COMP_VIS: usize = 0xE8;

const JOB_48B_OWNER: usize = 0x50;
const OWNER_VIS: usize = 0x64;
const OWNER_LOOK_LOD: usize = 0x65;

/// Visibility bits in `comp+0xE8` / `owner+0x64`: main camera (`0x01`), reflection/secondary (`0x02`), forced/cutscene (`0x08`).
const VIS_MAIN: u8 = 0x01;
const VIS_REFL: u8 = 0x02;
const VIS_FORCED: u8 = 0x08;
const VIS_SHOWN_OR_FORCED: u8 = VIS_MAIN | VIS_REFL | VIS_FORCED;

/// Optional threshold overrides (`0` disables that far tier, leaving off-screen-only skipping).
const DIST_SWITCH: &str = "XIAOHU_NATIVE_PC_FACE_REACH_M";
const LOD_SWITCH: &str = "XIAOHU_NATIVE_PC_FACE_REACH_LOD";
const DEFAULT_MAX_DIST_M: f32 = 10.0;
const DEFAULT_MIN_LOD: u8 = 2;
const SPEED_MAX_DIST_M: f32 = 6.0;
const SPEED_MIN_LOD: u8 = 1;
const MAX_VALID_LOD: u8 = 4;

/// Code checked before anything is put in place.
const CODE: [(usize, &[u8]); 18] = [
    (CALLER_2BB, &CALLER_2BB_ENTRY),
    (CALLER_48B, &CALLER_48B_ENTRY),
    (RUN_NET, &RUN_NET_ENTRY),
    (RELEASE_NET, &RELEASE_NET_ENTRY),
    (CALL_2BB_RUN.0, &CALL_2BB_RUN.1),
    (CALL_48B_RUNS[0].0, &CALL_48B_RUNS[0].1),
    (CALL_48B_RUNS[1].0, &CALL_48B_RUNS[1].1),
    (CALL_48B_RUNS[2].0, &CALL_48B_RUNS[2].1),
    // `48b1350`'s three native mask-fail calls to `0x3AA910`.
    (0x48B_1596, &[0xE8, 0x75, 0x93, 0xAF, 0xFB]),
    (0x48B_1663, &[0xE8, 0xA8, 0x92, 0xAF, 0xFB]),
    (0x48B_16CD, &[0xE8, 0x3E, 0x92, 0xAF, 0xFB]),
    // `2bb3e70`: `mov rdi, [rcx+40h]`; `movzx eax, byte ptr [COMP_IDX]`; reads `[r13+98h]`, `[r13+0E8h]`, `[r13+0A4h]`.
    (0x2BB_3EB9, &[0x48, 0x8B, 0x79, 0x40]),
    (0x2BB_3F9B, &[0x0F, 0xB6, 0x05, 0x2E, 0xA9, 0x00, 0x08]),
    (
        0x2BB_407C,
        &[
            0x45, 0x8A, 0xA5, 0x98, 0x00, 0x00, 0x00, 0x41, 0x8A, 0xAD, 0xE8, 0x00, 0x00, 0x00, 0x45, 0x0F, 0xB6, 0xAD, 0xA4, 0x00, 0x00, 0x00,
        ],
    ),
    // `4fb2390`: `vmovss xmm6, [rdx+6Ch]` (raw camera distance in metres).
    (0x4FB_242D, &[0xC5, 0xFA, 0x10, 0x72, 0x6C]),
    // `48b1350`: `mov r12, [rcx+50h]`; reads `[r12+64h]`, `[r12+65h]`, `[r12+66h]`.
    (0x48B_1377, &[0x4C, 0x8B, 0x61, 0x50]),
    (
        0x48B_154C,
        &[
            0x41, 0x8A, 0x44, 0x24, 0x64, 0x84, 0x41, 0x7C, 0x74, 0x40, 0x0F, 0xB6, 0x41, 0x7D, 0x41, 0x0F, 0xB6, 0x54, 0x24, 0x65, 0x0F, 0xA3, 0xD0, 0x73,
            0x31, 0x0F, 0xB6, 0x41, 0x7E, 0x41, 0x0F, 0xB6, 0x54, 0x24, 0x66, 0x0F, 0xA3, 0xD0,
        ],
    ),
    // `2bc2dc5`: `mov edx, dword ptr [MODE]`.
    (0x2BC_2DC5, &[0x8B, 0x15, 0x05, 0xEF, 0x68, 0x06]),
];

type CallerFn = unsafe extern "system" fn(usize) -> u8;
type RunNetFn = unsafe extern "system" fn(usize, usize, usize, usize, usize, f32);
type ReleaseNetFn = unsafe extern "system" fn(usize);

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_2BB: AtomicUsize = AtomicUsize::new(0);
static ORIG_48B: AtomicUsize = AtomicUsize::new(0);
static MAX_DIST_BITS: AtomicU32 = AtomicU32::new(DEFAULT_MAX_DIST_M.to_bits());
static MIN_LOD: AtomicU8 = AtomicU8::new(DEFAULT_MIN_LOD);

const C_RUN_2BB: usize = 0;
const C_OFF_2BB: usize = 1;
const C_FAR_2BB: usize = 2;
const C_RUN_48B: usize = 3;
const C_OFF_48B: usize = 4;
const C_FAR_48B: usize = 5;
const C_GUARDED: usize = 6;
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

const S_RUN_2BB: usize = 0;
const S_OFF_2BB: usize = 1;
const S_FAR_2BB: usize = 2;
const S_RUN_48B: usize = 3;
const S_OFF_48B: usize = 4;
const S_FAR_48B: usize = 5;
const S_SLOW: usize = 6;
const S_GUARDED: usize = 7;
static SPEED_COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

const O_RUN_2BB: usize = 0;
const O_OFF_2BB: usize = 1;
const O_RUN_48B: usize = 2;
const O_OFF_48B: usize = 3;
const O_GUARDED: usize = 4;
static OFFSCREEN_COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

thread_local! {
    static CTX_2BB: Cell<usize> = const { Cell::new(0) };
    static CTX_48B: Cell<usize> = const { Cell::new(0) };
}

struct Restore2bb(usize);
impl Drop for Restore2bb {
    fn drop(&mut self) {
        CTX_2BB.with(|cell| cell.set(self.0));
    }
}

struct Restore48b(usize);
impl Drop for Restore48b {
    fn drop(&mut self) {
        CTX_48B.with(|cell| cell.set(self.0));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Run,
    SkipOffscreen,
    SkipFar,
}

fn decide_2bb(vis: u8, dist_m: f32, max_dist_m: f32) -> Decision {
    if (vis & VIS_SHOWN_OR_FORCED) == 0 {
        return Decision::SkipOffscreen;
    }
    if (vis & VIS_FORCED) == 0 && max_dist_m > 0.0 && dist_m.is_finite() && dist_m > max_dist_m {
        return Decision::SkipFar;
    }
    Decision::Run
}

fn decide_48b(vis: u8, look_lod: u8, min_lod: u8) -> Decision {
    if (vis & VIS_SHOWN_OR_FORCED) == 0 {
        return Decision::SkipOffscreen;
    }
    if (vis & VIS_FORCED) == 0 && min_lod > 0 && look_lod >= min_lod && look_lod <= MAX_VALID_LOD {
        return Decision::SkipFar;
    }
    Decision::Run
}

/// Effective `(max_dist_m, min_lod)` for this call, or `None` when none of `FACE_REACH`, `FACES_AT_SPEED`, or `FACES_OFFSCREEN` applies right now.
/// `FACES_OFFSCREEN` alone yields `Some((0.0, 0))` (skip off-screen only, keeping every on-screen person and planar mirror at full rate).
/// When combined with `FACE_REACH` or `FACES_AT_SPEED`, takes the tighter far threshold while never touching `look_lod == 0`.
fn active_limits_with(face_reach_on: bool, speed_on: bool, is_fast: bool, offscreen_on: bool, reach_dist: f32, reach_lod: u8) -> Option<(f32, u8)> {
    let speed_active = speed_on && is_fast;
    match (face_reach_on, speed_active) {
        (false, false) => offscreen_on.then_some((0.0, 0)),
        (true, false) => Some((reach_dist, reach_lod)),
        (false, true) => Some((SPEED_MAX_DIST_M, SPEED_MIN_LOD)),
        (true, true) => {
            let dist = if reach_dist > 0.0 { reach_dist.min(SPEED_MAX_DIST_M) } else { SPEED_MAX_DIST_M };
            let lod = if reach_lod > 0 { reach_lod.min(SPEED_MIN_LOD) } else { SPEED_MIN_LOD };
            Some((dist, lod))
        }
    }
}

#[cfg(test)]
fn active_limits(face_reach_on: bool, speed_on: bool, is_fast: bool, reach_dist: f32, reach_lod: u8) -> Option<(f32, u8)> {
    active_limits_with(face_reach_on, speed_on, is_fast, false, reach_dist, reach_lod)
}

fn parse_max_dist(raw: Option<&str>) -> f32 {
    raw.and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(DEFAULT_MAX_DIST_M)
}

fn parse_min_lod(raw: Option<&str>) -> u8 {
    match raw.and_then(|s| s.trim().parse::<u8>().ok()) {
        Some(0) | Some(5..) => 0,
        Some(v) => v,
        None => DEFAULT_MIN_LOD,
    }
}

/// Looks up the ped visibility/LOD component (`COMP_IDX`) on `entity`, matching `0x2BB3F9B..0x2BB3FF2`.
///
/// # Safety
/// `entity` is null or points to a valid live entity struct with its slot table at `+0x18` and component pointer array at `+0xA0`.
unsafe fn ped_comp(entity: usize, comp_idx: u8) -> Option<usize> {
    if entity == 0 {
        return None;
    }
    let off = (comp_idx as usize) * ENTITY_SLOTS_PER_TYPE;
    for k in 0..ENTITY_SLOTS_PER_TYPE {
        // SAFETY: by contract, matches `0x2BB3FA8..0x2BB3FDD`.
        let slot = unsafe { ((entity + ENTITY_SLOTS + off + k) as *const u8).read_volatile() };
        if slot < ENTITY_SLOT_NONE {
            // SAFETY: by contract, `slot < 0x1E` indexes `[entity + 0xA0 + slot * 8]`.
            let comp = unsafe { ((entity + ENTITY_COMPS + (slot as usize) * 8) as *const usize).read_volatile() };
            return (comp != 0).then_some(comp);
        }
    }
    None
}

/// Whether skipping is disabled by scene state (cutscene, Photo Mode / close view, `MODE >= 2`, or aiming/scoped).
///
/// # Safety
/// `base` is the mapped title image.
#[inline]
unsafe fn is_scene_guarded(base: usize) -> bool {
    if crate::script_watch::cutscene_plays() || super::is_looked_at_closely() {
        return true;
    }
    // SAFETY: `MODE` (`0x0925_1CD0`) is verified in `CODE`; `aim_range::is_aiming` reads the title's own aiming byte.
    unsafe { ((base + MODE) as *const u32).read_volatile() >= 2 || super::aim_range::is_aiming(base) }
}

fn format_counts(c: &[u64; 7]) -> String {
    let ran = c[C_RUN_2BB] + c[C_RUN_48B];
    let off = c[C_OFF_2BB] + c[C_OFF_48B];
    let far = c[C_FAR_2BB] + c[C_FAR_48B];
    format!(
        "face_reach: ran {ran}, skipped {off} off-screen and {far} far (2bb: {}/{}/{}, 48b: {}/{}/{}, guarded {})",
        c[C_RUN_2BB], c[C_OFF_2BB], c[C_FAR_2BB], c[C_RUN_48B], c[C_OFF_48B], c[C_FAR_48B], c[C_GUARDED]
    )
}

/// Periodic summary line for `render/hooks.rs::others_lines` (avoids per-call worker-thread log spam).
pub(crate) fn line() -> Option<String> {
    let counts = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    told(&counts)
}

/// Periodic summary line for `FACES_AT_SPEED`.
pub(crate) fn speed_line() -> Option<String> {
    let counts = std::array::from_fn(|i| SPEED_COUNTS[i].swap(0, Relaxed));
    told_speed(&counts, crate::render::samplers::camera_speed_mps())
}

/// Periodic summary line for `FACES_OFFSCREEN`.
pub(crate) fn offscreen_line() -> Option<String> {
    let counts = std::array::from_fn(|i| OFFSCREEN_COUNTS[i].swap(0, Relaxed));
    told_offscreen(&counts)
}

fn told(c: &[u64; 7]) -> Option<String> {
    (c.iter().copied().sum::<u64>() > 0).then(|| format_counts(c))
}

fn told_speed(c: &[u64; 8], mps: f32) -> Option<String> {
    (c.iter().copied().sum::<u64>() > 0).then(|| {
        let ran = c[S_RUN_2BB] + c[S_RUN_48B];
        let off = c[S_OFF_2BB] + c[S_OFF_48B];
        let far = c[S_FAR_2BB] + c[S_FAR_48B];
        format!(
            "faces at speed: ({mps:.1} m/s) at speed ran {ran}, skipped {off} off-screen and {far} far (2bb: {}/{}/{}, 48b: {}/{}/{}; slow {}, guarded {})",
            c[S_RUN_2BB], c[S_OFF_2BB], c[S_FAR_2BB], c[S_RUN_48B], c[S_OFF_48B], c[S_FAR_48B], c[S_SLOW], c[S_GUARDED]
        )
    })
}

#[inline]
fn note(kind: usize) {
    COUNTS[kind].fetch_add(1, Relaxed);
}

fn told_offscreen(c: &[u64; 5]) -> Option<String> {
    (c.iter().copied().sum::<u64>() > 0).then(|| {
        let ran = c[O_RUN_2BB] + c[O_RUN_48B];
        let off = c[O_OFF_2BB] + c[O_OFF_48B];
        format!(
            "faces_offscreen: ran {ran}, skipped {off} off-screen (2bb: {}/{}, 48b: {}/{}, guarded {})",
            c[O_RUN_2BB], c[O_OFF_2BB], c[O_RUN_48B], c[O_OFF_48B], c[O_GUARDED]
        )
    })
}

#[inline]
fn note_speed(kind: usize) {
    SPEED_COUNTS[kind].fetch_add(1, Relaxed);
}

#[inline]
fn note_offscreen(kind: usize) {
    OFFSCREEN_COUNTS[kind].fetch_add(1, Relaxed);
}

/// Detour for `title+0x2BB3E70`: publishes the job's `entity` pointer on this thread for [`run_from_2bb`].
unsafe extern "system" fn wrap_2bb(job_ctx: usize) -> u8 {
    let entity = if job_ctx != 0 {
        // SAFETY: `job_ctx` is the valid job struct passed to `0x2BB3E70`; `+0x40` is verified in `CODE`.
        unsafe { ((job_ctx + JOB_2BB_ENTITY) as *const usize).read_volatile() }
    } else {
        0
    };
    let prev = CTX_2BB.with(|cell| cell.replace(entity));
    let _restore = Restore2bb(prev);
    let orig = ORIG_2BB.load(Acquire);
    // SAFETY: `ORIG_2BB` is initialized by `detour` before the jump is written, with exact signature.
    unsafe { std::mem::transmute::<usize, CallerFn>(orig)(job_ctx) }
}

/// Detour for `title+0x48B1350`: publishes the job's `owner` (`r12`) pointer on this thread for [`run_from_48b`].
unsafe extern "system" fn wrap_48b(job_ctx: usize) -> u8 {
    let owner = if job_ctx != 0 {
        // SAFETY: `job_ctx` is the valid job struct passed to `0x48B1350`; `+0x50` is verified in `CODE`.
        unsafe { ((job_ctx + JOB_48B_OWNER) as *const usize).read_volatile() }
    } else {
        0
    };
    let prev = CTX_48B.with(|cell| cell.replace(owner));
    let _restore = Restore48b(prev);
    let orig = ORIG_48B.load(Acquire);
    // SAFETY: `ORIG_48B` is initialized by `detour` before the jump is written, with exact signature.
    unsafe { std::mem::transmute::<usize, CallerFn>(orig)(job_ctx) }
}

/// Replacement for `call 0x6E9390` at `+0x2BB416D`.
unsafe extern "system" fn run_from_2bb(net: usize, a2: usize, a3: usize, a4: usize, a5: usize, dt: f32) {
    let base = BASE.load(Acquire);
    if base != 0 && net != 0 {
        let reach_placed = FACE_REACH.is_in_place();
        let speed_placed = FACES_AT_SPEED.is_in_place();
        let offscreen_placed = FACES_OFFSCREEN.is_in_place();
        let reach_on = reach_placed && FACE_REACH.works();
        let speed_on = speed_placed && FACES_AT_SPEED.works();
        let offscreen_on = offscreen_placed && FACES_OFFSCREEN.works();
        let is_fast = speed_on && crate::render::samplers::is_fast();
        if speed_on && !is_fast {
            note_speed(S_SLOW);
        }
        if let Some((max_dist, _)) = active_limits_with(reach_on, speed_on, is_fast, offscreen_on, f32::from_bits(MAX_DIST_BITS.load(Relaxed)), MIN_LOD.load(Relaxed)) {
            // SAFETY: `base` is the mapped title image.
            if unsafe { is_scene_guarded(base) } {
                if reach_on {
                    COUNTS[C_GUARDED].fetch_add(1, Relaxed);
                }
                if is_fast {
                    SPEED_COUNTS[S_GUARDED].fetch_add(1, Relaxed);
                }
                if offscreen_on {
                    OFFSCREEN_COUNTS[O_GUARDED].fetch_add(1, Relaxed);
                }
            } else {
                let entity = CTX_2BB.with(Cell::get);
                // SAFETY: `COMP_IDX` is verified in `CODE`; `entity` is live throughout `0x2BB3E70`.
                let comp = unsafe {
                    let idx = ((base + COMP_IDX) as *const u8).read_volatile();
                    ped_comp(entity, idx)
                };
                if let Some(comp) = comp {
                    // SAFETY: `comp` is the live ped visibility/LOD component just read at `+0x2BB407C`.
                    let (vis, dist_m) = unsafe {
                        let vis = ((comp + COMP_VIS) as *const u8).read_volatile();
                        let dist_m = ((comp + COMP_DIST_M) as *const f32).read_volatile();
                        (vis, dist_m)
                    };
                    match decide_2bb(vis, dist_m, max_dist) {
                        Decision::SkipOffscreen => {
                            if reach_on {
                                note(C_OFF_2BB);
                            }
                            if is_fast {
                                note_speed(S_OFF_2BB);
                            }
                            if offscreen_on {
                                note_offscreen(O_OFF_2BB);
                            }
                            return;
                        }
                        Decision::SkipFar => {
                            if reach_on {
                                note(C_FAR_2BB);
                            }
                            if is_fast {
                                note_speed(S_FAR_2BB);
                            }
                            if offscreen_on {
                                note_offscreen(O_RUN_2BB);
                            }
                            return;
                        }
                        Decision::Run => {}
                    }
                }
            }
            if reach_on {
                note(C_RUN_2BB);
            }
            if is_fast {
                note_speed(S_RUN_2BB);
            }
            if offscreen_on {
                note_offscreen(O_RUN_2BB);
            }
        } else {
            if reach_placed {
                COUNTS[C_GUARDED].fetch_add(1, Relaxed);
                note(C_RUN_2BB);
            }
            if offscreen_placed {
                OFFSCREEN_COUNTS[O_GUARDED].fetch_add(1, Relaxed);
                note_offscreen(O_RUN_2BB);
            }
        }
    }
    // SAFETY: calls `title+0x6E9390` with its exact arguments.
    unsafe { std::mem::transmute::<usize, RunNetFn>(base + RUN_NET)(net, a2, a3, a4, a5, dt) };
}

/// Replacement for `call 0x6E9390` at `+0x48B158F`, `+0x48B1654`, and `+0x48B16C6`.
unsafe extern "system" fn run_from_48b(net: usize, a2: usize, a3: usize, a4: usize, a5: usize, dt: f32) {
    let base = BASE.load(Acquire);
    if base != 0 && net != 0 {
        let reach_placed = FACE_REACH.is_in_place();
        let speed_placed = FACES_AT_SPEED.is_in_place();
        let offscreen_placed = FACES_OFFSCREEN.is_in_place();
        let reach_on = reach_placed && FACE_REACH.works();
        let speed_on = speed_placed && FACES_AT_SPEED.works();
        let offscreen_on = offscreen_placed && FACES_OFFSCREEN.works();
        let is_fast = speed_on && crate::render::samplers::is_fast();
        if speed_on && !is_fast {
            note_speed(S_SLOW);
        }
        if let Some((_, min_lod)) = active_limits_with(reach_on, speed_on, is_fast, offscreen_on, f32::from_bits(MAX_DIST_BITS.load(Relaxed)), MIN_LOD.load(Relaxed)) {
            // SAFETY: `base` is the mapped title image.
            if unsafe { is_scene_guarded(base) } {
                if reach_on {
                    COUNTS[C_GUARDED].fetch_add(1, Relaxed);
                }
                if is_fast {
                    SPEED_COUNTS[S_GUARDED].fetch_add(1, Relaxed);
                }
                if offscreen_on {
                    OFFSCREEN_COUNTS[O_GUARDED].fetch_add(1, Relaxed);
                }
            } else {
                let owner = CTX_48B.with(Cell::get);
                if owner != 0 {
                    // SAFETY: `owner` (`r12`) is live throughout `0x48B1350` and just read at `+0x48B154C`.
                    let (vis, look_lod) = unsafe {
                        let vis = ((owner + OWNER_VIS) as *const u8).read_volatile();
                        let look_lod = ((owner + OWNER_LOOK_LOD) as *const u8).read_volatile();
                        (vis, look_lod)
                    };
                    match decide_48b(vis, look_lod, min_lod) {
                        Decision::SkipOffscreen => {
                            if reach_on {
                                note(C_OFF_48B);
                            }
                            if is_fast {
                                note_speed(S_OFF_48B);
                            }
                            if offscreen_on {
                                note_offscreen(O_OFF_48B);
                            }
                            // SAFETY: matches `0x48B1596`/`0x48B1663`/`0x48B16CD` native skip path.
                            unsafe { std::mem::transmute::<usize, ReleaseNetFn>(base + RELEASE_NET)(net) };
                            return;
                        }
                        Decision::SkipFar => {
                            if reach_on {
                                note(C_FAR_48B);
                            }
                            if is_fast {
                                note_speed(S_FAR_48B);
                            }
                            if offscreen_on {
                                note_offscreen(O_RUN_48B);
                            }
                            // SAFETY: matches `0x48B1596`/`0x48B1663`/`0x48B16CD` native skip path.
                            unsafe { std::mem::transmute::<usize, ReleaseNetFn>(base + RELEASE_NET)(net) };
                            return;
                        }
                        Decision::Run => {}
                    }
                }
            }
            if reach_on {
                note(C_RUN_48B);
            }
            if is_fast {
                note_speed(S_RUN_48B);
            }
            if offscreen_on {
                note_offscreen(O_RUN_48B);
            }
        } else {
            if reach_placed {
                COUNTS[C_GUARDED].fetch_add(1, Relaxed);
                note(C_RUN_48B);
            }
            if offscreen_placed {
                OFFSCREEN_COUNTS[O_GUARDED].fetch_add(1, Relaxed);
                note_offscreen(O_RUN_48B);
            }
        }
    }
    // SAFETY: calls `title+0x6E9390` with its exact arguments.
    unsafe { std::mem::transmute::<usize, RunNetFn>(base + RUN_NET)(net, a2, a3, a4, a5, dt) };
}

/// # Safety
/// See [`super::install`].
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: mapped title code, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if let Some((rva, _)) = CODE.iter().find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
        return Err(format!("+{rva:#x} is not the code expected"));
    }
    let max_dist = parse_max_dist(std::env::var(DIST_SWITCH).ok().as_deref());
    let min_lod = parse_min_lod(std::env::var(LOD_SWITCH).ok().as_deref());
    MAX_DIST_BITS.store(max_dist.to_bits(), Relaxed);
    MIN_LOD.store(min_lod, Relaxed);
    BASE.store(base, Release);

    // Install call-site hooks before caller detours: without `wrap_*`, TLS context is 0 and calls pass through.
    // SAFETY: bytes verified above; signatures match.
    unsafe { xiaohu_native_loader::call_site(base + CALL_2BB_RUN.0, &CALL_2BB_RUN.1, run_from_2bb as *const () as usize) }
        .map_err(|e| format!("+{:#x}: {e}", CALL_2BB_RUN.0))?;
    for &(rva, bytes) in &CALL_48B_RUNS {
        // SAFETY: bytes verified above; signatures match.
        unsafe { xiaohu_native_loader::call_site(base + rva, &bytes, run_from_48b as *const () as usize) }
            .map_err(|e| format!("+{rva:#x}: {e}"))?;
    }
    // SAFETY: 12-byte push prologues with zero RIP-relative operands, verified above.
    unsafe { xiaohu_native_loader::detour(base + CALLER_2BB, &CALLER_2BB_ENTRY, &[], wrap_2bb as *const () as usize, &ORIG_2BB) }
        .map_err(|e| format!("+{CALLER_2BB:#x}: {e}"))?;
    // SAFETY: as above.
    unsafe { xiaohu_native_loader::detour(base + CALLER_48B, &CALLER_48B_ENTRY, &[], wrap_48b as *const () as usize, &ORIG_48B) }
        .map_err(|e| format!("+{CALLER_48B:#x}: {e}"))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let reach = FACE_REACH.wanted();
    let at_speed = FACES_AT_SPEED.wanted();
    let offscreen = FACES_OFFSCREEN.wanted();
    if !reach && !at_speed && !offscreen {
        return;
    }
    // SAFETY: by contract.
    match unsafe { place(base) } {
        Ok(()) => {
            if reach {
                FACE_REACH.is_there("off-screen and far-away people skip face and cloth GPU networks; the log's line \"face_reach:\" counts them");
            }
            if at_speed {
                FACES_AT_SPEED.is_there("at driving speed, off-screen and >6 m (look_lod >= 1) people skip face and cloth GPU networks while the player and <6 m stay full; the log's line \"faces at speed:\" counts them");
            }
            if offscreen {
                FACES_OFFSCREEN.is_there("off-screen people alone skip face and cloth GPU networks while every on-screen person and planar mirror stays full; the log's line \"faces_offscreen:\" counts them");
            }
        }
        Err(e) => {
            if reach {
                FACE_REACH.is_not(&e);
            }
            if at_speed {
                FACES_AT_SPEED.is_not(&e);
            }
            if offscreen {
                FACES_OFFSCREEN.is_not(&e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offscreen_and_far_decisions_for_2bb() {
        assert_eq!(decide_2bb(0x00, 1.0, 10.0), Decision::SkipOffscreen);
        assert_eq!(decide_2bb(0x04, 2.0, 10.0), Decision::SkipOffscreen);
        assert_eq!(decide_2bb(0x04, 2.0, 0.0), Decision::SkipOffscreen);
        assert_eq!(decide_2bb(VIS_MAIN, 9.9, 10.0), Decision::Run);
        assert_eq!(decide_2bb(VIS_MAIN, 10.0, 10.0), Decision::Run);
        assert_eq!(decide_2bb(VIS_REFL, 5.0, 10.0), Decision::Run);
        assert_eq!(decide_2bb(VIS_MAIN, 10.1, 10.0), Decision::SkipFar);
        assert_eq!(decide_2bb(VIS_REFL, 15.0, 10.0), Decision::SkipFar);
        assert_eq!(decide_2bb(VIS_MAIN, 50.0, 0.0), Decision::Run);
        assert_eq!(decide_2bb(VIS_MAIN, f32::NAN, 10.0), Decision::Run);
        assert_eq!(decide_2bb(VIS_MAIN, f32::INFINITY, 10.0), Decision::Run);
        assert_eq!(decide_2bb(VIS_FORCED, 50.0, 10.0), Decision::Run);
        assert_eq!(decide_2bb(0xFF, 50.0, 10.0), Decision::Run);
    }

    #[test]
    fn offscreen_and_lod_decisions_for_48b() {
        assert_eq!(decide_48b(0x00, 0, 1), Decision::SkipOffscreen);
        assert_eq!(decide_48b(0x04, 0, 0), Decision::SkipOffscreen);
        assert_eq!(decide_48b(VIS_MAIN, 0, 1), Decision::Run);
        assert_eq!(decide_48b(VIS_REFL, 0, 1), Decision::Run);
        assert_eq!(decide_48b(VIS_MAIN, 1, 1), Decision::SkipFar);
        assert_eq!(decide_48b(VIS_MAIN, 3, 2), Decision::SkipFar);
        assert_eq!(decide_48b(VIS_MAIN, 1, 2), Decision::Run);
        assert_eq!(decide_48b(VIS_MAIN, 2, 0), Decision::Run);
        assert_eq!(decide_48b(VIS_MAIN, 0xFF, 1), Decision::Run);
        assert_eq!(decide_48b(VIS_FORCED, 4, 1), Decision::Run);
        assert_eq!(decide_48b(0xFF, 4, 1), Decision::Run);
    }

    #[test]
    fn env_parsing_handles_defaults_disable_and_garbage() {
        assert_eq!(parse_max_dist(None), 10.0);
        assert_eq!(parse_max_dist(Some("0")), 0.0);
        assert_eq!(parse_max_dist(Some("14.5")), 14.5);
        assert_eq!(parse_max_dist(Some("-3")), 10.0);
        assert_eq!(parse_max_dist(Some("NaN")), 10.0);

        assert_eq!(parse_min_lod(None), 2);
        assert_eq!(parse_min_lod(Some("0")), 0);
        assert_eq!(parse_min_lod(Some("2")), 2);
        assert_eq!(parse_min_lod(Some("5")), 0);
        assert_eq!(parse_min_lod(Some("bad")), 2);
    }

    #[test]
    fn ped_comp_lookup_finds_first_non_sentinel_slot() {
        let mut buf = [0u64; 64];
        {
            let bytes = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, 512) };
            for k in 0..ENTITY_SLOTS_PER_TYPE {
                bytes[ENTITY_SLOTS + 2 * ENTITY_SLOTS_PER_TYPE + k] = ENTITY_SLOT_NONE;
            }
        }
        assert_eq!(unsafe { ped_comp(buf.as_ptr() as usize, 2) }, None);
        assert_eq!(unsafe { ped_comp(0, 2) }, None);

        let fake_comp: usize = 0x1234_5678;
        buf[(ENTITY_COMPS / 8) + 5] = fake_comp as u64;
        {
            let bytes = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, 512) };
            bytes[ENTITY_SLOTS + 2 * ENTITY_SLOTS_PER_TYPE + 3] = 5;
        }
        assert_eq!(unsafe { ped_comp(buf.as_ptr() as usize, 2) }, Some(fake_comp));
    }

    #[test]
    fn restore_guards_unwind_nested_tls_context() {
        CTX_2BB.with(|c| c.set(0));
        {
            let p1 = CTX_2BB.with(|c| c.replace(0x111));
            let _g1 = Restore2bb(p1);
            assert_eq!(CTX_2BB.with(Cell::get), 0x111);
            {
                let p2 = CTX_2BB.with(|c| c.replace(0x222));
                let _g2 = Restore2bb(p2);
                assert_eq!(CTX_2BB.with(Cell::get), 0x222);
            }
            assert_eq!(CTX_2BB.with(Cell::get), 0x111);
        }
        assert_eq!(CTX_2BB.with(Cell::get), 0);
    }

    #[test]
    fn log_line_sums_both_callers() {
        assert_eq!(told(&[0; 7]), None);
        let counts = [10, 20, 30, 40, 50, 60, 5];
        assert_eq!(
            told(&counts).as_deref(),
            Some("face_reach: ran 50, skipped 70 off-screen and 90 far (2bb: 10/20/30, 48b: 40/50/60, guarded 5)")
        );
    }

    #[test]
    fn speed_limits_compose_monotonically_and_leave_slow_untouched() {
        assert_eq!(active_limits(false, false, false, 10.0, 2), None);
        assert_eq!(active_limits(false, true, false, 10.0, 2), None, "slow driving/standing untouched");
        assert_eq!(active_limits(false, true, true, 10.0, 2), Some((SPEED_MAX_DIST_M, SPEED_MIN_LOD)));
        assert_eq!(active_limits(true, true, false, 10.0, 2), Some((10.0, 2)));
        assert_eq!(active_limits(true, true, true, 10.0, 2), Some((SPEED_MAX_DIST_M, SPEED_MIN_LOD)));
        assert_eq!(active_limits(true, true, true, 4.0, 1), Some((4.0, 1)));
        assert_eq!(active_limits(true, true, true, 0.0, 0), Some((SPEED_MAX_DIST_M, SPEED_MIN_LOD)));

        assert_eq!(told_speed(&[0; 8], 0.0), None);
        let sc = [5, 15, 25, 10, 20, 30, 40, 2];
        assert_eq!(
            told_speed(&sc, 25.0).as_deref(),
            Some("faces at speed: (25.0 m/s) at speed ran 15, skipped 35 off-screen and 55 far (2bb: 5/15/25, 48b: 10/20/30; slow 40, guarded 2)")
        );
    }

    #[test]
    fn offscreen_only_skips_only_unseen_and_keeps_every_onscreen_person() {
        assert_eq!(active_limits_with(false, false, false, false, 10.0, 2), None);
        assert_eq!(active_limits_with(false, false, false, true, 10.0, 2), Some((0.0, 0)));
        assert_eq!(active_limits_with(true, false, false, true, 10.0, 2), Some((10.0, 2)));
        assert_eq!(active_limits_with(false, true, true, true, 10.0, 2), Some((SPEED_MAX_DIST_M, SPEED_MIN_LOD)));
        let (max_dist, min_lod) = active_limits_with(false, false, false, true, 10.0, 2).unwrap();
        assert_eq!(decide_2bb(0x00, 1.0, max_dist), Decision::SkipOffscreen);
        assert_eq!(decide_2bb(0x04, 15.0, max_dist), Decision::SkipOffscreen);
        assert_eq!(decide_2bb(VIS_MAIN, 500.0, max_dist), Decision::Run);
        assert_eq!(decide_2bb(VIS_REFL, 500.0, max_dist), Decision::Run);
        assert_eq!(decide_2bb(VIS_FORCED, 500.0, max_dist), Decision::Run);
        assert_eq!(decide_48b(0x00, 0, min_lod), Decision::SkipOffscreen);
        assert_eq!(decide_48b(0x04, 0, min_lod), Decision::SkipOffscreen);
        assert_eq!(decide_48b(VIS_MAIN, 4, min_lod), Decision::Run);
        assert_eq!(decide_48b(VIS_REFL, 4, min_lod), Decision::Run);
        assert_eq!(told_offscreen(&[0; 5]), None);
        assert_eq!(
            told_offscreen(&[10, 30, 20, 40, 5]).as_deref(),
            Some("faces_offscreen: ran 30, skipped 70 off-screen (2bb: 10/30, 48b: 20/40, guarded 5)")
        );
    }
}
