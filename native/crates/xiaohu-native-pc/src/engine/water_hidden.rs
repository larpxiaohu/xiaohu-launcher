//! Cull water surfaces hidden behind static buildings from the title's "water in the picture" flag (`XIAOHU_NATIVE_PC_WATER_HIDDEN=1`; off by itself until
//! measured and looked at).
//!
//! At the start of each frame the title computes `IN_PICTURE` (`byte [0x76AAAB6] & byte [0x76AAAB4]`, set in `title+0xF6AFE0`), which gates water simulation
//! (`water_rest` / `water_far`, phase 17) as well as water surface and lighting passes. Outdoors, `0xF6AFE0` ORs four terms:
//! 1. `title+0x26197C0`: tests the water render-list (`[rbp+0x4A4]` entries at `[rbp+0x4A8]`) against the CPU `128x72` static-building depth buffer
//!    (`title+0x4835F10`) and frustum (`title+0x3C9E80`), **only when `1 <= count <= 8`**; for `count >= 9` (typical in the city) it skips both tests and
//!    blindly returns `1`.
//! 2. `title+0x4E5F6D0 -> 0x4E60200 -> 0x461F0`: tests 512 m ocean tiles and their water sub-quads against `0x4835F10` (with wave-height margin `0x4DEE390`),
//!    except when a 512 m coarse tile returns `2` (wholly inside frustum and not 100% covered), where `0x4E60373` skips per-sub-quad testing and marks the whole
//!    512 m tile visible — leaking coastal tiles whose dry-land corner peeks past a roof while their water sub-quads are hidden.
//! 3. `title+0x653820 -> 0x2923FD0 -> [0x76AF280]`: already tests local water quads against `0x4835F10`.
//! 4. `title+0x4E5FD38 -> 0x46610 -> [0x76AF281 + side]`: near-plane underwater check (`0x479B0`), kept untouched.
//!
//! **Task-graph order (zero wait, same-frame Hi-Z).** In the main loop (`title+0x812620`), `[0x98F6A00]` (`0x1EF8B50`) launches the 12 CPU Hi-Z workers in task
//! 8 (`0xBC7120`) and joins/reduces them in task 74 (`0x3D83340 -> 0x80CFF0 -> 0xBABC00 -> 0xBABC50`, writing `[ctx+0x1D20]` / `[ctx+0x1D30]` and clearing
//! `[0x801DB00] = 0`) before signalling `[0x93F35D8 + 0x38CC]`, on which task 134 (`0x4E5F6D0`) directly depends. `0x21B6CA0` then joins both `[0x98F6A00]`
//! (`0x7B5A80`) and `[0x93F35D8]` (`0x6C5340`) before `0x23CF6A0` runs `[0x93F3628]` (`0x3D97300`), whose task 97 (`0xF6AFE0`) calls `0x26197C0`. Thus at both
//! hooked call sites this frame's `128x72` CPU Hi-Z is already complete, joined, and reduced: zero waiting, zero stale-frame reprojection, and zero writes to
//! `ctx`. On the very frame water peeks round a corner, from a roof, or at the horizon, this frame's Hi-Z already sees it and `IN_PICTURE` is `1` on frame 0.
//!
//! **How.**
//! - At `0xF6B0B7 -> 0x26197C0` (its only call): for `9 <= count <= 256`, run the same `0x4F412B0` + `0x4835F10` + `0x3C9E80` loop as `0x26197C0`, with
//!   conservative AABB padding ([`AABB_PAD_XY`] in XY, [`AABB_PAD_Z_DOWN`] / [`AABB_PAD_Z_UP`] in Z) so roof edges and wave crests stay seen.
//! - At `0x4E60273 -> 0x461F0` (coarse 512 m tile call inside `0x4E60200`): while no ocean quad has been seen yet this frame (`[ctx+0x300] == 0`), downgrade a
//!   coarse `2` to `1` so `0x4E60200` runs its own built-in per-sub-quad `0x461F0` loop (with `0x4DEE390` wave height and `0x4835F10` Hi-Z). Once any ocean quad
//!   is seen (`[ctx+0x300] != 0`), coarse `2` passes straight through, keeping horizon waves and coastal views identical to vanilla.
//!
//! **`water_calm` (`XIAOHU_NATIVE_PC_WATER_CALM=1`; off by itself, live).** Uses the same CPU Hi-Z check in the opposite direction:
//! `0xF6B0B7` returns the title's own `0x26197C0` result untouched and `0x4E60273` is not even hooked unless `WATER_HIDDEN` is wanted,
//! so `IN_PICTURE` and everything that draws water stay 100% vanilla. Our depth question only writes [`CALM_HINT`] (also checking terms
//! 2–4 of `0xF6AFE0`: ocean tiles, local quads, near-plane underwater), which [`super::water_rest`] consumes via [`take_calm`] to pace
//! phase 17 simulation at 30 Hz (never 0 Hz) with a 0.25 s post-seen holdover. Because nothing is left out of the picture and waves keep
//! stepping at 30 Hz, `water_calm` drops the mirror guard (`view_guards::hold_without_mirror`).
//!
//! **When not.** Whenever `WATER_HIDDEN` is held off, ray tracing is active (`finds_with_rays`), [`super::view_guards::hold`] fires (cutscene, `MODE >= 2`,
//! planar/car mirror drawn in this frame, or camera cut), when looking closely or aiming a weapon, if the CPU Hi-Z is not joined/ready (`[0x801DB00] != 0` or
//! `AtomicI32([ctx+0x1C18]) != 0`), or on any null/non-finite input: every case falls back to vanilla (in doubt water counts as seen).
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU64, AtomicUsize, Ordering::*};

use super::parts::{WATER_CALM, WATER_HIDDEN};
use super::probe_rest::{CAMERA, CAMERA_PLACE, CAMERAS, leads};
use super::view_guards::{self, Hold};

/// The single call to `0x26197C0` (water render-list visibility) inside `0xF6AFE0`.
const WATER_LIST_CALL: (usize, [u8; 5], usize) = (0xF6_B0B7, [0xE8, 0x04, 0xE7, 0x6A, 0x01], 0x261_97C0);
/// The coarse 512 m ocean-tile call to `0x461F0` inside `0x4E60200` (distinct from the per-sub-quad call at `+0x4E604AD`).
const OCEAN_TILE_CALL: (usize, [u8; 5], usize) = (0x4E6_0273, [0xE8, 0x78, 0x5F, 0x1E, 0xFB], 0x46_1F0);

/// Functions of the title's called read-only: frustum init, entity world AABB, CPU Hi-Z query, frustum clip.
const FRUSTUM_INIT: usize = 0x4_7530;
const ENTITY_BOUNDS: usize = 0x4F4_12B0;
const HIZ_QUERY: usize = 0x483_5F10;
const FRUSTUM_CLIP: usize = 0x3C_9E80;

/// Water render-list globals read by `0x26197C0`.
const WATER_PHASE_PTR: usize = 0x76A_F350;
const WATER_PHASE_LIST_IDX: usize = 0x0C;
const RENDER_SIDE: usize = 0xA21_0D10;
const RENDER_LISTS: usize = 0x97D_FE58;
const SIDE_STRIDE: usize = 0x548;
const LIST_BASE_OFF: usize = 0x210;
const LIST_SLOT_STRIDE: usize = 24;
const MAX_LIST_IDX: usize = 34;
const LIST_COUNT_OFF: usize = 0x4A4;
const LIST_PTR_OFF: usize = 0x4A8;
const LIST_ENTRY_STRIDE: usize = 0x20;

/// Vanilla tests up to 8 entities in `0x26197C0`; we extend up to `MAX_ENTITIES` and fall back to vanilla (`1`) above that.
const VANILLA_MAX: u32 = 8;
const MAX_ENTITIES: u32 = 256;

/// CPU Hi-Z globals (slot 0 = main camera), matching `0x26197C0` and `0x80CFF0`.
const HIZ_ACTIVE: usize = 0x801_DB00;
const HIZ_CTX: usize = 0x928_E5E0;
const HIZ_VIEW_PROJ: usize = 0x92D_7950;
const HIZ_SCALE: usize = 0x92D_7940;
const HIZ_MIN_Z: usize = 0x928_E5C0;

/// Offsets inside `*HIZ_CTX`: pending worker count (0 after task 74), reduced tile bounds (`Vec4`), reduced tile min-z (`f32`), `128x72` buffer ptr.
const CTX_PENDING: usize = 0x1C18;
const CTX_TILE_BOUNDS: usize = 0x1D20;
const CTX_TILE_MIN_Z: usize = 0x1D30;
const CTX_HIZ_PTR: usize = 0x1D50;

/// Camera index base (`+0x58` / `+0x5C`) and TLS thread-flags offset (`[gs:0x58][slot]+0x12D8`), matching `0x261987F..0x26198D6`.
const CAM_IDX_BASE: usize = 0xA21_0CB8;
const TLS_FLAGS: usize = 0x12D8;

/// `0x4E60200`'s `ocean_seen` byte inside its `rcx` struct.
const OCEAN_SEEN_OFF: usize = 0x300;

/// Terms 2–4 of `0xF6AFE0` (`0xF6B0BE..0xF6B0FC`), already computed before `0xF6B0B7`, read read-only by `water_calm`.
const WATER_SIDE_FN: usize = 0x4E6_0030;
const WATER_SIDE_IDX: usize = 0x76A_AACC;
const WATER_SIDE_FLIP: usize = 0x76A_F262;
const OCEAN_SLOTS: usize = 0x76A_AB00;
const OCEAN_SLOT_STRIDE: usize = 0x1FE4;
const OCEAN_COUNT_OFF: usize = 0x1FE0;
const LOCAL_WATER_SEEN: usize = 0x76A_F280;
const NEAR_WATER_SEEN: usize = 0x76A_F281;

/// Per-frame `water_calm` handoff written at `0xF6B0B7` and consumed (atomically reset to [`CALM_INDOOR`]) in `water_rest::simulate`.
pub(super) const CALM_INDOOR: u8 = 0;
pub(super) const CALM_OK: u8 = 1;
pub(super) const CALM_SEEN_LIST: u8 = 2;
pub(super) const CALM_SEEN_OCEAN: u8 = 3;
pub(super) const CALM_SEEN_LOCAL: u8 = 4;
pub(super) const CALM_SEEN_NEAR: u8 = 5;
pub(super) const CALM_GUARD_RAYS: u8 = 6;
pub(super) const CALM_GUARD_CUTSCENE: u8 = 7;
pub(super) const CALM_GUARD_CAMERA: u8 = 8;
pub(super) const CALM_GUARD_HIZ: u8 = 9;
const CALM_GUARD_OTHER: u8 = 10;
const CALM_OFF: u8 = 11;

/// Conservative world-space AABB padding (metres) around `0x4F412B0` against `128x72` pixel edges, roof slivers, and wave crests.
const AABB_PAD_XY: f32 = 0.5;
const AABB_PAD_Z_DOWN: f32 = 0.25;
const AABB_PAD_Z_UP: f32 = 1.0;

/// Code checked before anything is put in place.
const CODE: [(usize, &[u8]); 20] = [
    (WATER_LIST_CALL.0, &WATER_LIST_CALL.1),
    (OCEAN_TILE_CALL.0, &OCEAN_TILE_CALL.1),
    // cmp ebp, 2; jne +0x39 (coarse 512 m tile shortcut in 0x4E60200).
    (0x4E6_0373, &[0x83, 0xFD, 0x02, 0x75, 0x39]),
    // mov byte ptr [rsi+300h], 1 (ocean_seen flag set in 0x4E60200).
    (0x4E6_03A3, &[0xC6, 0x86, 0x00, 0x03, 0x00, 0x00, 0x01]),
    // mov word ptr [rsi+300h], 0 (ocean_seen / near_seen init in 0x46740).
    (0x4_6B8A, &[0x66, 0xC7, 0x86, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00]),
    // mov rax, qword ptr [76AF350h]; ret (0x4F50D60).
    (0x4F5_0D60, &[0x48, 0x8B, 0x05, 0xE9, 0xE5, 0x75, 0x02, 0xC3]),
    // call 0x4F50D60; movsxd rcx, [A210D10h]; mov eax, [rax+0Ch].
    (0x261_981B, &[0xE8, 0x40, 0x75, 0x93, 0x02, 0x48, 0x63, 0x0D, 0xE9, 0x74, 0xBF, 0x07, 0x8B, 0x40, 0x0C]),
    // mov eax, [rbp+4A4h]; lea ecx, [rax-9]; cmp ecx, -8; jae +0x0A; test eax, eax; setne al.
    (0x261_9847, &[0x8B, 0x85, 0xA4, 0x04, 0x00, 0x00, 0x8D, 0x48, 0xF7, 0x83, 0xF9, 0xF8, 0x73, 0x0A, 0x85, 0xC0, 0x0F, 0x95, 0xC0]),
    // lea r15, [rax+12D8h] (TLS flags in 0x26197C0).
    (0x261_988B, &[0x4C, 0x8D, 0xB8, 0xD8, 0x12, 0x00, 0x00]),
    // mov rax, [rbp+4A8h]; mov rcx, [rax+r13]; call 0x4F412B0.
    (0x261_994F, &[0x48, 0x8B, 0x85, 0xA8, 0x04, 0x00, 0x00, 0x4A, 0x8B, 0x0C, 0x28, 0xE8, 0x51, 0x79, 0x92, 0x02]),
    // mov rdx, [928E5E0h]; vbroadcastss xmm0, [rdx+1D30h]; vmovaps [rsp+100h], xmm0; vmovaps xmm0, [rdx+1D20h].
    (
        0x261_9A37,
        &[
            0x48, 0x8B, 0x15, 0xA2, 0x4B, 0xC7, 0x06, 0xC4, 0xE2, 0x79, 0x18, 0x82, 0x30, 0x1D, 0x00, 0x00, 0xC5, 0xF8, 0x29, 0x84, 0x24, 0x00,
            0x01, 0x00, 0x00, 0xC5, 0xF8, 0x28, 0x82, 0x20, 0x1D, 0x00, 0x00,
        ],
    ),
    // call 0x4835F10; vcmpnltps xmm0, xmm8, [rsp+110h]; vtestps xmm0, xmm0; jne +0x37.
    (0x261_9B6A, &[0xE8, 0xA1, 0xC3, 0x21, 0x02, 0xC5, 0xB8, 0xC2, 0x84, 0x24, 0x10, 0x01, 0x00, 0x00, 0x05, 0xC4, 0xE2, 0x79, 0x0E, 0xC0, 0x75, 0x37]),
    // call 0x3C9E80.
    (0x261_9BAA, &[0xE8, 0xD1, 0x02, 0xDB, 0xFD]),
    // 0x80CFF0: join ctx[rsi] via 0xBABC00 and clear byte [801DB00h + rsi] = 0.
    (
        0x80_CFF7,
        &[
            0x48, 0x8D, 0x05, 0xE2, 0x15, 0xA8, 0x08, 0x48, 0x8B, 0x0C, 0xF0, 0xE8, 0xF9, 0xEB, 0x39, 0x00, 0x48, 0x8D, 0x05, 0xF2, 0x0A, 0x81,
            0x07, 0xC6, 0x04, 0x06, 0x00,
        ],
    ),
    // 0xBABC00: reads pending worker count at [rcx+1C18h].
    (0xBAB_C00, &[0x56, 0x48, 0x83, 0xEC, 0x20, 0x8B, 0x81, 0x18, 0x1C, 0x00, 0x00, 0x85, 0xC0, 0x75, 0x0A]),
    // 0x4DD4320: reads Hi-Z buffer ptr at [ctx+1D50h].
    (0x4DD_4320, &[0x89, 0xC8, 0x48, 0x8D, 0x15, 0xB7, 0xA2, 0x4B, 0x04, 0x48, 0x8B, 0x04, 0xC2, 0x48, 0x8B, 0x80, 0x50, 0x1D, 0x00, 0x00, 0xC3]),
    // Called function prologues.
    (HIZ_QUERY, &[0x56, 0x57, 0x48, 0x81, 0xEC, 0x18, 0x01, 0x00, 0x00, 0x4C, 0x8B, 0x94, 0x24, 0x68, 0x01, 0x00]),
    (ENTITY_BOUNDS, &[0x48, 0x83, 0xEC, 0x48, 0xC5, 0x78, 0x29, 0x4C, 0x24, 0x30, 0xC5, 0x78, 0x29, 0x44, 0x24, 0x20]),
    (FRUSTUM_INIT, &[0x48, 0x83, 0xEC, 0x58, 0xC5, 0x78, 0x29, 0x54, 0x24, 0x40, 0xC5, 0x78, 0x29, 0x4C, 0x24, 0x30]),
    (FRUSTUM_CLIP, &[0x56, 0x53, 0x48, 0x81, 0xEC, 0xC8, 0x02, 0x00, 0x00, 0xC5, 0x78, 0x29, 0xAC, 0x24, 0xB0, 0x02]),
];

/// Places named by RIP-relative displacements in the title's code: `(target, disp_at, trailing_bytes)`.
const NAMED_AT: [(usize, usize, usize); 16] = [
    (WATER_LIST_CALL.2, WATER_LIST_CALL.0 + 1, 0),
    (OCEAN_TILE_CALL.2, OCEAN_TILE_CALL.0 + 1, 0),
    (WATER_PHASE_PTR, 0x4F5_0D63, 0),
    (RENDER_SIDE, 0x261_9823, 0),
    (RENDER_LISTS, 0x261_982D, 0),
    (CAM_IDX_BASE, 0x261_98CA, 0),
    (CAMERAS, 0x261_98F6, 0),
    (FRUSTUM_INIT, 0x261_9901, 0),
    (ENTITY_BOUNDS, 0x261_995B, 0),
    (HIZ_SCALE, 0x261_99BB, 0),
    (HIZ_MIN_Z, 0x261_9A1E, 0),
    (HIZ_CTX, 0x261_9A3A, 0),
    (HIZ_VIEW_PROJ, 0x261_9B66, 0),
    (HIZ_QUERY, 0x261_9B6B, 0),
    (FRUSTUM_CLIP, 0x261_9BAB, 0),
    (HIZ_ACTIVE, 0x80_D00A, 0),
];

/// Extra code checked before `WATER_CALM` reads terms 2–4 of `0xF6AFE0`.
const CALM_CODE: [(usize, &[u8]); 4] = [
    // `0x4E60030`: mov ecx, [0x76AAACC]; mov eax, 1; sub eax, ecx; cmp byte [0x76AF262], 0; cmove eax, ecx; ret.
    (
        WATER_SIDE_FN,
        &[
            0x8B, 0x0D, 0x96, 0xAA, 0x84, 0x02, 0xB8, 0x01, 0x00, 0x00, 0x00, 0x29, 0xC8, 0x80, 0x3D, 0x1E, 0xF2, 0x84, 0x02, 0x00, 0x0F, 0x44,
            0xC1, 0xC3,
        ],
    ),
    // `0xF6B0BE`: call 0x4E60030; mov dl, byte [0x76AF280].
    (0xF6_B0BE, &[0xE8, 0x6D, 0x4F, 0xEF, 0x03, 0x8A, 0x15, 0xB7, 0x41, 0x74, 0x06]),
    // `0xF6B0D4`: lea r9, [0x76AAB00]; imul r8, rcx, 0x1FE4; cmp dword [r8+r9+0x1FE0], 0.
    (
        0xF6_B0D4,
        &[
            0x4C, 0x8D, 0x0D, 0x25, 0xFA, 0x73, 0x06, 0x4C, 0x69, 0xC1, 0xE4, 0x1F, 0x00, 0x00, 0x43, 0x83, 0xBC, 0x08, 0xE0, 0x1F, 0x00, 0x00,
            0x00,
        ],
    ),
    // `0xF6B0F2`: lea rax, [0x76AF281]; mov al, byte [rcx+rax].
    (0xF6_B0F2, &[0x48, 0x8D, 0x05, 0x88, 0x41, 0x74, 0x06, 0x8A, 0x04, 0x01]),
];

/// RIP-relative targets checked for `WATER_CALM`: `(target, disp_at, trailing_bytes)`.
const CALM_NAMED_AT: [(usize, usize, usize); 6] = [
    (WATER_SIDE_IDX, 0x4E6_0032, 0),
    (WATER_SIDE_FLIP, 0x4E6_003F, 1),
    (WATER_SIDE_FN, 0xF6_B0BF, 0),
    (LOCAL_WATER_SEEN, 0xF6_B0C5, 0),
    (OCEAN_SLOTS, 0xF6_B0D7, 0),
    (NEAR_WATER_SEEN, 0xF6_B0F5, 0),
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

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Frustum([Vec4; 6]);

#[derive(Clone, Copy)]
struct HiZSnapshot {
    cam: *const u8,
    view_proj: *const [f32; 16],
    hi_z: *const u8,
    eye_pos: Vec4,
    scale_vec: Vec4,
    min_z: f32,
    tile_bounds: Vec4,
    tile_min_z: Vec4,
}

type WaterListFn = unsafe extern "system" fn() -> u8;
type OceanTileFn = unsafe extern "system" fn(*const u8, *const Vec4, *const Vec4, u32) -> u32;
type FrustumInitFn = unsafe extern "system" fn(*mut Frustum, *const u8);
type EntityBoundsFn = unsafe extern "system" fn(*const u8, *mut Aabb);
type FrustumClipFn = unsafe extern "system" fn(*const Frustum, *const Vec4, *const Vec4) -> u8;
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
/// Our own per-frame word for `water_calm` ("what the title sees of the water is hidden behind buildings in this frame").
/// Reset to [`CALM_INDOOR`] on every [`take_calm`] so an indoor frame where `0xF6B0B7` did not run never inherits a stale `CALM_OK`.
static CALM_HINT: AtomicU8 = AtomicU8::new(CALM_INDOOR);
/// Counters since the last log line (each guard counted separately).
static COUNTS: [AtomicU64; 15] = [const { AtomicU64::new(0) }; 15];

/// Consumes this frame's `water_calm` word (resetting to [`CALM_INDOOR`] for the next frame).
pub(super) fn take_calm() -> u8 {
    CALM_HINT.swap(CALM_INDOOR, AcqRel)
}

/// Pure form of `title+0x4E60030` (`side = if flip != 0 { 1 - idx } else { idx }`), rejecting values outside `0..2`.
fn water_side_of(idx: u32, flip: u8) -> Option<usize> {
    let side = if flip != 0 { 1u32.wrapping_sub(idx) } else { idx };
    (side < 2).then_some(side as usize)
}

const C_FRAMES: usize = 0;
const C_OVER8: usize = 1;
const C_HIDDEN: usize = 2;
const C_SEEN: usize = 3;
const C_MIRROR: usize = 4;
const C_CUT: usize = 5;
const C_CUTSCENE: usize = 6;
const C_MODE: usize = 7;
const C_RAYS: usize = 8;
const C_CLOSE: usize = 9;
const C_AIMING: usize = 10;
const C_HIZ: usize = 11;
const C_OTHER: usize = 12;
const C_TILES_REFINED: usize = 13;
const C_ENTITIES: usize = 14;

fn hold_counter(h: Hold) -> usize {
    match h {
        Hold::Cutscene => C_CUTSCENE,
        Hold::Mode => C_MODE,
        Hold::Mirror => C_MIRROR,
        Hold::Cut => C_CUT,
    }
}

/// Pads a water entity AABB conservatively against `128x72` pixel boundaries, roof edges, and wave crests.
/// Returns `false` if any coordinate is non-finite or inverted (caller treats as visible).
fn pad_water_aabb(aabb: &mut Aabb) -> bool {
    let pads_lo = [AABB_PAD_XY, AABB_PAD_XY, AABB_PAD_Z_DOWN];
    let pads_hi = [AABB_PAD_XY, AABB_PAD_XY, AABB_PAD_Z_UP];
    for k in 0..3 {
        let lo = aabb.min.0[k] - pads_lo[k];
        let hi = aabb.max.0[k] + pads_hi[k];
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

/// Interprets `title+0x4835F10`'s 4-float output matching `0x2619B6F` (`vcmpnltps xmm0, 0, out`):
/// hidden iff any lane is `<= 0.0` (NaN is conservatively treated as visible).
fn is_hidden(out: [f32; 4]) -> bool {
    out.iter().any(|&v| v <= 0.0)
}

/// Whether `0x4E60200`'s coarse 512 m tile result should be downgraded from `2` (wholly inside) to `1`
/// (test individual water sub-quads against `0x461F0` / `0x4835F10`).
fn should_refine_ocean_tile(result: u32, ocean_seen: u8, active: bool) -> bool {
    active && result == 2 && ocean_seen == 0
}

/// Verifies that this frame's CPU `128x72` Hi-Z is already joined and reduced (`[HIZ_ACTIVE] == 0`,
/// `AtomicI32([ctx + 0x1C18]) == 0`), returning `Some(ctx)` when ready.
///
/// # Safety
/// `base` is the verified mapped title image; called on the update/visibility graph after task 74.
unsafe fn hiz_ctx_ready(base: usize) -> Option<*const u8> {
    // SAFETY: verified in `install`; `[HIZ_ACTIVE]` is cleared to 0 by task 74 (`0x80CFF0`).
    let active = unsafe { ((base + HIZ_ACTIVE) as *const u8).read_volatile() };
    if active != 0 {
        return None;
    }
    // SAFETY: slot 0 CPU Hi-Z context pointer.
    let ctx = unsafe { ((base + HIZ_CTX) as *const *const u8).read_volatile() };
    if ctx.is_null() || (ctx as usize) & 0xF != 0 {
        return None;
    }
    // SAFETY: `ctx + 0x1C18` is the 4-byte atomic countdown decremented by the 12 tile workers and joined in task 74.
    let pending = unsafe { AtomicI32::from_ptr(ctx.add(CTX_PENDING) as *mut i32).load(Acquire) };
    (pending == 0).then_some(ctx)
}

/// Checks ray tracing, the shared view guards (cutscene, mode, mirror, camera cut), close-look/aiming
/// guards, and CPU Hi-Z readiness for `WATER_HIDDEN`.
///
/// # Safety
/// `base` is the verified mapped title image; called on the update/visibility graph after task 74.
unsafe fn hiz_ready_ctx(base: usize) -> Result<*const u8, usize> {
    // Ray-traced reflections can show water behind buildings (`!IN_PICTURE` skips phase 1 & 82).
    // Ask our own renderer (`finds_with_rays`), since the title's `RAYS` says yes with RT off too.
    if crate::render::finds_with_rays() {
        return Err(C_RAYS);
    }
    // SAFETY: verified by `view_guards::verify` in `install`.
    if let Some(h) = unsafe { view_guards::hold(base, true) } {
        return Err(hold_counter(h));
    }
    if super::is_looked_at_closely() {
        return Err(C_CLOSE);
    }
    // SAFETY: the title's program of this build lies at `base`.
    if unsafe { super::aim_range::is_aiming(base) } {
        return Err(C_AIMING);
    }
    // SAFETY: by contract.
    unsafe { hiz_ctx_ready(base) }.ok_or(C_HIZ)
}

/// Reads the already-reduced CPU `128x72` Hi-Z snapshot from a ready `ctx`.
/// Returns `Err(true)` if Hi-Z values are null/non-finite, `Err(false)` if TLS/camera index is unavailable.
///
/// # Safety
/// `base` is the verified mapped title image and `ctx` came from [`hiz_ctx_ready`] inside `0xF6AFE0`.
unsafe fn load_hiz_snapshot(base: usize, ctx: *const u8) -> Result<HiZSnapshot, bool> {
    // SAFETY: with `active == 0 && pending == 0`, task 74 (`0x80CFF0 -> 0xBABC00 -> 0xBABC50`) has finished writing `ctx`.
    let (hi_z, tile_bounds, tile_min_z_s) = unsafe {
        let hi_z = (ctx.add(CTX_HIZ_PTR) as *const *const u8).read_volatile();
        let tile_bounds = (ctx.add(CTX_TILE_BOUNDS) as *const [f32; 4]).read_volatile();
        let tile_min_z_s = (ctx.add(CTX_TILE_MIN_Z) as *const f32).read_volatile();
        (hi_z, tile_bounds, tile_min_z_s)
    };
    if hi_z.is_null() || !tile_min_z_s.is_finite() || !tile_bounds.iter().all(|v| v.is_finite()) {
        return Err(true);
    }
    let tls = super::thread_block();
    if tls == 0 {
        return Err(false);
    }
    // SAFETY: matches `0x261987F..0x26198D6` identically.
    let cam_idx = unsafe {
        let flags = ((tls + TLS_FLAGS) as *const u32).read_volatile();
        let off = if (flags & 0x26) != 0 { 0x5C } else { 0x58 };
        ((base + CAM_IDX_BASE + off) as *const u32).read_volatile() as usize
    };
    if cam_idx >= 2 {
        return Err(false);
    }
    // SAFETY: `cam_idx < 2`; camera and Hi-Z globals are immutable until next frame's task 8.
    let (cam, eye_pos, scale, min_z) = unsafe {
        let cam = (base + CAMERAS + cam_idx * CAMERA) as *const u8;
        let eye = (cam.add(CAMERA_PLACE) as *const [f32; 4]).read_volatile();
        let scale = ((base + HIZ_SCALE + cam_idx * 8) as *const f32).read_volatile();
        let min_z = ((base + HIZ_MIN_Z + cam_idx * 16) as *const f32).read_volatile();
        (cam, eye, scale, min_z)
    };
    if !scale.is_finite() || !min_z.is_finite() || !eye_pos[..3].iter().all(|v| v.is_finite()) {
        return Err(true);
    }
    Ok(HiZSnapshot {
        cam,
        view_proj: (base + HIZ_VIEW_PROJ) as *const [f32; 16],
        hi_z,
        eye_pos: Vec4(eye_pos),
        scale_vec: Vec4([scale; 4]),
        min_z,
        tile_bounds: Vec4(tile_bounds),
        tile_min_z: Vec4([tile_min_z_s; 4]),
    })
}

/// Loads the already-reduced CPU `128x72` Hi-Z snapshot for `WATER_HIDDEN`, or returns `Err(counter_index)`.
///
/// # Safety
/// `base` is the verified mapped title image; called inside `0xF6AFE0` strictly after `0x21B6CA0` joined `[0x98F6A00]`.
unsafe fn snapshot_hiz(base: usize) -> Result<HiZSnapshot, usize> {
    // SAFETY: by contract.
    let ctx = unsafe { hiz_ready_ctx(base) }?;
    // SAFETY: `ctx` is ready by `hiz_ready_ctx`.
    unsafe { load_hiz_snapshot(base, ctx) }.map_err(|is_hiz| if is_hiz { C_HIZ } else { C_OTHER })
}

/// Reads the current water entity render list `(count, entries_ptr)` matching `0x261981B..0x2619847`, or `None` on out-of-range/null.
///
/// # Safety
/// `base` is the verified mapped title image; called inside `0xF6AFE0`.
unsafe fn water_entity_list(base: usize) -> Option<(u32, *const u8)> {
    // SAFETY: offsets verified by `CODE` and `NAMED_AT` (`0x4F50D60`, `0x261981B..0x2619847`, `0x261994F`).
    unsafe {
        let phase = ((base + WATER_PHASE_PTR) as *const *const u8).read_volatile();
        if phase.is_null() {
            return None;
        }
        let side = ((base + RENDER_SIDE) as *const i32).read_volatile();
        if !(0..2).contains(&side) {
            return None;
        }
        let list_idx = (phase.add(WATER_PHASE_LIST_IDX) as *const u32).read_volatile() as usize;
        if list_idx >= MAX_LIST_IDX {
            return None;
        }
        let slot = base + RENDER_LISTS + side as usize * SIDE_STRIDE + list_idx * LIST_SLOT_STRIDE + LIST_BASE_OFF;
        let hdr = (slot as *const *const u8).read_volatile();
        if hdr.is_null() {
            return None;
        }
        let count = (hdr.add(LIST_COUNT_OFF) as *const u32).read_volatile();
        let entries = (hdr.add(LIST_PTR_OFF) as *const *const u8).read_volatile();
        Some((count, entries))
    }
}

enum EntityScan {
    AllHidden(u64),
    Seen(u64),
    Invalid(u64),
}

/// Tests `count` water render-list entries against this frame's CPU `128x72` Hi-Z (`0x4835F10`) and
/// frustum (`0x3C9E80`) with conservative AABB padding ([`pad_water_aabb`]).
///
/// # Safety
/// `base`, `hiz`, and `entries` (`count` entries of stride `0x20`) are valid inside `0xF6AFE0`.
unsafe fn scan_water_entities(base: usize, hiz: &HiZSnapshot, entries: *const u8, count: usize) -> EntityScan {
    let mut frustum = Frustum([Vec4([0.0; 4]); 6]);
    // SAFETY: `0x47530` fills a 96-byte 16-byte aligned frustum struct from `hiz.cam`, matching `0x26198D6..0x2619900`.
    unsafe { std::mem::transmute::<usize, FrustumInitFn>(base + FRUSTUM_INIT)(&mut frustum, hiz.cam) };
    // SAFETY: verified prologues in `CODE` and call targets in `NAMED_AT`.
    let bounds_fn = unsafe { std::mem::transmute::<usize, EntityBoundsFn>(base + ENTITY_BOUNDS) };
    // SAFETY: as above.
    let hiz_fn = unsafe { std::mem::transmute::<usize, HiZQueryFn>(base + HIZ_QUERY) };
    // SAFETY: as above.
    let clip_fn = unsafe { std::mem::transmute::<usize, FrustumClipFn>(base + FRUSTUM_CLIP) };
    let zero = Vec4([0.0; 4]);
    let mut tested = 0u64;
    for i in 0..count {
        // SAFETY: `count` entries of stride `0x20` live at `entries` (identical to `0x261994F..0x2619BC7`).
        let entity = unsafe { (entries.add(i * LIST_ENTRY_STRIDE) as *const *const u8).read_volatile() };
        if entity.is_null() {
            return EntityScan::Invalid(tested);
        }
        let mut aabb = Aabb { min: Vec4([f32::MAX; 4]), max: Vec4([-f32::MAX; 4]) };
        // SAFETY: `0x4F412B0` computes world AABB into a 16-byte aligned `Aabb`.
        unsafe { bounds_fn(entity, &mut aabb) };
        if !pad_water_aabb(&mut aabb) {
            return EntityScan::Invalid(tested);
        }
        tested += 1;
        let mut out = Vec4([1.0; 4]);
        // SAFETY: all vector args are 16-byte aligned; `hiz.hi_z` and `hiz.view_proj` are joined and read-only.
        unsafe {
            hiz_fn(
                &mut out,
                0,
                hiz.view_proj,
                &hiz.scale_vec,
                hiz.min_z,
                hiz.hi_z,
                &hiz.eye_pos,
                &aabb.min,
                &aabb.max,
                &zero,
                &hiz.tile_bounds,
                &hiz.tile_min_z,
            );
        }
        if is_hidden(out.0) {
            continue;
        }
        // SAFETY: `frustum`, `aabb.min`, `aabb.max` are 16-byte aligned and initialized.
        let in_frustum = unsafe { clip_fn(&frustum, &aabb.min, &aabb.max) } != 0;
        if in_frustum {
            return EntityScan::Seen(tested);
        }
    }
    EntityScan::AllHidden(tested)
}

/// Checks terms 2 (512 m ocean tile count), 3 (local water quads, already Hi-Z tested by `0x2923FD0`),
/// and 4 (near-plane underwater check) of `0xF6AFE0`, which have already finished before `0xF6B0B7`.
///
/// # Safety
/// `base` is the verified mapped title image (`CALM_CODE` / `CALM_NAMED_AT`); called inside `0xF6AFE0`.
unsafe fn other_water_terms(base: usize) -> Option<u8> {
    // SAFETY: verified by `CALM_CODE` and `CALM_NAMED_AT`.
    let (idx, flip) = unsafe {
        (
            ((base + WATER_SIDE_IDX) as *const u32).read_volatile(),
            ((base + WATER_SIDE_FLIP) as *const u8).read_volatile(),
        )
    };
    let Some(side) = water_side_of(idx, flip) else {
        return Some(CALM_GUARD_OTHER);
    };
    // SAFETY: `side < 2`, matching `0xF6B0C3..0xF6B0FC` identically.
    unsafe {
        let ocean_count = ((base + OCEAN_SLOTS + side * OCEAN_SLOT_STRIDE + OCEAN_COUNT_OFF) as *const i32).read_volatile();
        if ocean_count > 0 {
            return Some(CALM_SEEN_OCEAN);
        }
        let local = ((base + LOCAL_WATER_SEEN) as *const u8).read_volatile();
        if (local & 1) != 0 {
            return Some(CALM_SEEN_LOCAL);
        }
        let near = ((base + NEAR_WATER_SEEN + side) as *const u8).read_volatile();
        if near != 0 {
            return Some(CALM_SEEN_NEAR);
        }
    }
    None
}

/// Evaluates `water_calm` without altering the title's visibility result (`vanilla`).
/// Drops the mirror guard because nothing is left out of the picture and phase 17 keeps running at 30 Hz.
///
/// # Safety
/// `base` is the verified mapped title image; called inside `0xF6AFE0` strictly after task 74 joined `[0x98F6A00]`.
unsafe fn eval_calm(base: usize, vanilla: u8) -> u8 {
    if crate::render::finds_with_rays() {
        return CALM_GUARD_RAYS;
    }
    // SAFETY: verified by `view_guards::verify` in `install`.
    if let Some(h) = unsafe { view_guards::hold_without_mirror(base, true) } {
        return match h {
            Hold::Cutscene | Hold::Mode => CALM_GUARD_CUTSCENE,
            Hold::Cut => CALM_GUARD_CAMERA,
            Hold::Mirror => CALM_GUARD_OTHER,
        };
    }
    if super::is_looked_at_closely() {
        return CALM_GUARD_CAMERA;
    }
    // SAFETY: the title's program of this build lies at `base`.
    if unsafe { super::aim_range::is_aiming(base) } {
        return CALM_GUARD_CAMERA;
    }
    // SAFETY: terms 2–4 of `0xF6AFE0` already ran before `0xF6B0B7`.
    if let Some(why) = unsafe { other_water_terms(base) } {
        return why;
    }
    if vanilla == 0 {
        return CALM_OK;
    }
    // SAFETY: verified mapped title image inside `0xF6AFE0`.
    let Some((count, entries)) = (unsafe { water_entity_list(base) }) else {
        return CALM_GUARD_OTHER;
    };
    // For 1..=8 entities vanilla `0x26197C0` already ran Hi-Z + frustum and found a visible water entity.
    if count <= VANILLA_MAX {
        return CALM_SEEN_LIST;
    }
    if count > MAX_ENTITIES || entries.is_null() {
        return CALM_GUARD_OTHER;
    }
    // SAFETY: `0xF6AFE0` runs after `0x21B6CA0` joined `[0x98F6A00]` (task 74).
    let Some(ctx) = (unsafe { hiz_ctx_ready(base) }) else {
        return CALM_GUARD_HIZ;
    };
    // SAFETY: `ctx` is ready.
    let hiz = match unsafe { load_hiz_snapshot(base, ctx) } {
        Ok(hiz) => hiz,
        Err(true) => return CALM_GUARD_HIZ,
        Err(false) => return CALM_GUARD_OTHER,
    };
    // SAFETY: `hiz`, `entries`, and `count <= MAX_ENTITIES` are validated above.
    match unsafe { scan_water_entities(base, &hiz, entries, count as usize) } {
        EntityScan::AllHidden(_) => CALM_OK,
        EntityScan::Seen(_) => CALM_SEEN_LIST,
        EntityScan::Invalid(_) => CALM_GUARD_OTHER,
    }
}

/// Replacement for `call 0x26197C0` at `0xF6B0B7` (water render-list visibility in `0xF6AFE0`).
unsafe extern "system" fn water_list_visible() -> u8 {
    let base = BASE.load(Acquire);
    if base == 0 {
        return 1;
    }
    // SAFETY: the title's own `0x26197C0`, taking no arguments.
    let call_vanilla = || unsafe { std::mem::transmute::<usize, WaterListFn>(base + WATER_LIST_CALL.2)() };
    if WATER_HIDDEN.is_in_place() && WATER_HIDDEN.works() {
        CALM_HINT.store(CALM_OFF, Release);
        COUNTS[C_FRAMES].fetch_add(1, Relaxed);
        // SAFETY: verified mapped title image inside `0xF6AFE0`.
        let Some((count, entries)) = (unsafe { water_entity_list(base) }) else {
            COUNTS[C_OTHER].fetch_add(1, Relaxed);
            return call_vanilla();
        };
        if count <= VANILLA_MAX {
            return call_vanilla();
        }
        COUNTS[C_OVER8].fetch_add(1, Relaxed);
        if count > MAX_ENTITIES || entries.is_null() {
            COUNTS[C_OTHER].fetch_add(1, Relaxed);
            return call_vanilla();
        }
        // SAFETY: `0xF6AFE0` runs after `0x21B6CA0` joined `[0x98F6A00]` (task 74).
        let hiz = match unsafe { snapshot_hiz(base) } {
            Ok(hiz) => hiz,
            Err(why) => {
                COUNTS[why].fetch_add(1, Relaxed);
                return call_vanilla();
            }
        };
        // SAFETY: `hiz`, `entries`, and `count <= MAX_ENTITIES` are validated above.
        return match unsafe { scan_water_entities(base, &hiz, entries, count as usize) } {
            EntityScan::AllHidden(tested) => {
                COUNTS[C_ENTITIES].fetch_add(tested, Relaxed);
                COUNTS[C_HIDDEN].fetch_add(1, Relaxed);
                0
            }
            EntityScan::Seen(tested) => {
                COUNTS[C_ENTITIES].fetch_add(tested, Relaxed);
                COUNTS[C_SEEN].fetch_add(1, Relaxed);
                1
            }
            EntityScan::Invalid(tested) => {
                COUNTS[C_ENTITIES].fetch_add(tested, Relaxed);
                COUNTS[C_OTHER].fetch_add(1, Relaxed);
                1
            }
        };
    }
    let vanilla = call_vanilla();
    if WATER_CALM.is_in_place() && WATER_CALM.works() {
        // SAFETY: `0xF6AFE0` runs after `0x21B6CA0` joined `[0x98F6A00]` (task 74).
        let hint = unsafe { eval_calm(base, vanilla) };
        CALM_HINT.store(hint, Release);
    } else {
        CALM_HINT.store(CALM_OFF, Release);
    }
    vanilla
}

/// Replacement for `call 0x461F0` at `0x4E60273` (coarse 512 m ocean tile test inside `0x4E60200`).
unsafe extern "system" fn coarse_ocean_tile(ctx: *const u8, min: *const Vec4, max: *const Vec4, clip: u32) -> u32 {
    let base = BASE.load(Acquire);
    if base == 0 {
        return 1;
    }
    // SAFETY: the title's own `0x461F0` with its exact arguments.
    let result = unsafe { std::mem::transmute::<usize, OceanTileFn>(base + OCEAN_TILE_CALL.2)(ctx, min, max, clip) };
    if result != 2 || ctx.is_null() || !WATER_HIDDEN.is_in_place() || !WATER_HIDDEN.works() {
        return result;
    }
    // SAFETY: `[ctx + 0x300]` is `ocean_seen` initialized at `0x46B8A` and written in `0x4E60200` on this thread.
    let ocean_seen = unsafe { ctx.add(OCEAN_SEEN_OFF).read_volatile() };
    // SAFETY: `0x4E5F6D0` runs after task 74 (`0x3D83340`) via `[0x93F35D8 + 0x38CC]`.
    let ready = ocean_seen == 0 && unsafe { hiz_ready_ctx(base).is_ok() };
    if should_refine_ocean_tile(result, ocean_seen, ready) {
        COUNTS[C_TILES_REFINED].fetch_add(1, Relaxed);
        1
    } else {
        result
    }
}

/// For the log: how often over-8 water lists were hidden behind static buildings and how many coarse ocean tiles were refined.
pub(crate) fn line() -> Option<String> {
    let counts = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    told(&counts)
}

fn told(c: &[u64; 15]) -> Option<String> {
    (c[C_FRAMES] > 0 || c[C_TILES_REFINED] > 0).then(|| {
        format!(
            "hidden water: in {} frames, {} over-8 lists ({} hidden, {} seen; held: {} mirror, {} cut, {} cutscene, {} mode, {} rays, {} close, {} aiming, {} hiz, {} other; {} entities tested), {} coarse ocean tiles refined",
            c[C_FRAMES],
            c[C_OVER8],
            c[C_HIDDEN],
            c[C_SEEN],
            c[C_MIRROR],
            c[C_CUT],
            c[C_CUTSCENE],
            c[C_MODE],
            c[C_RAYS],
            c[C_CLOSE],
            c[C_AIMING],
            c[C_HIZ],
            c[C_OTHER],
            c[C_ENTITIES],
            c[C_TILES_REFINED],
        )
    })
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let want_hidden = WATER_HIDDEN.wanted();
    // (`water_rest::install` runs before us in `engine::install` and logs `WATER_CALM.is_not` if phase-17 setup failed.)
    let want_calm = WATER_CALM.wanted() && super::water_rest::calm_sim_ready();
    if !want_hidden && !want_calm {
        return;
    }
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    let check = |table: &[(usize, &[u8])], named: &[(usize, usize, usize)]| -> Result<(), String> {
        if let Some((rva, _)) = table.iter().find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
            return Err(format!("+{rva:#x} is not the code expected"));
        }
        if let Some((place, at, after)) = named.iter().find(|&&(place, at, after)| leads(at, code(at, 4).try_into().unwrap_or_default(), after) != place) {
            return Err(format!("the code at +{at:#x} does not name +{place:#x}"));
        }
        Ok(())
    };
    // SAFETY: by contract.
    if let Err(e) = check(&CODE, &NAMED_AT).and_then(|()| unsafe { view_guards::verify(base) }) {
        if want_hidden {
            WATER_HIDDEN.is_not(&e);
        }
        if want_calm {
            WATER_CALM.is_not(&e);
        }
        return;
    }
    let calm_ok = want_calm
        && match check(&CALM_CODE, &CALM_NAMED_AT) {
            Ok(()) => true,
            Err(e) => {
                WATER_CALM.is_not(&e);
                false
            }
        };
    if !want_hidden && !calm_ok {
        return;
    }
    BASE.store(base, Release);
    // SAFETY: by contract; bytes are verified above and signatures match.
    if let Err(e) = unsafe { xiaohu_native_loader::call_site(base + WATER_LIST_CALL.0, &WATER_LIST_CALL.1, water_list_visible as *const () as usize) } {
        let why = format!("+{:#x}: {e}", WATER_LIST_CALL.0);
        if want_hidden {
            WATER_HIDDEN.is_not(&why);
        }
        if calm_ok {
            WATER_CALM.is_not(&why);
        }
        return;
    }
    if calm_ok {
        WATER_CALM.is_there("water simulation runs 30 times a second when visible water is hidden behind static buildings; the log's line \"calm water:\" counts it");
    }
    // Only `WATER_HIDDEN` refines coarse 512 m ocean tiles; `WATER_CALM` leaves `0x4E60200` and all water draws untouched.
    if want_hidden {
        // SAFETY: by contract; bytes are verified above and signatures match.
        match unsafe { xiaohu_native_loader::call_site(base + OCEAN_TILE_CALL.0, &OCEAN_TILE_CALL.1, coarse_ocean_tile as *const () as usize) } {
            Ok(()) => WATER_HIDDEN.is_there("water behind static buildings counts as not in the picture via the CPU occluder buffer; the log's line \"hidden water:\" counts it"),
            Err(e) => WATER_HIDDEN.is_not(&format!("+{:#x}: {e}", OCEAN_TILE_CALL.0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn water_aabb_padding_is_asymmetric_and_rejects_invalid_bounds() {
        let mut aabb = Aabb { min: Vec4([10.0, 20.0, 0.0, 9.0]), max: Vec4([30.0, 40.0, 1.0, 9.0]) };
        assert!(pad_water_aabb(&mut aabb));
        assert_eq!(aabb.min.0, [9.5, 19.5, -0.25, 0.0]);
        assert_eq!(aabb.max.0, [30.5, 40.5, 2.0, 0.0]);

        let mut inverted = Aabb { min: Vec4([f32::MAX; 4]), max: Vec4([-f32::MAX; 4]) };
        assert!(!pad_water_aabb(&mut inverted), "uninitialized/inverted bounds must count as seen");

        let mut nan_box = Aabb { min: Vec4([f32::NAN, 0.0, 0.0, 0.0]), max: Vec4([1.0; 4]) };
        assert!(!pad_water_aabb(&mut nan_box), "NaN bounds must count as seen");

        let mut inf_box = Aabb { min: Vec4([0.0; 4]), max: Vec4([f32::INFINITY, 1.0, 1.0, 0.0]) };
        assert!(!pad_water_aabb(&mut inf_box), "infinite bounds must count as seen");
    }

    #[test]
    fn hiz_hidden_and_ocean_refinement_rules_are_conservative() {
        assert!(is_hidden([0.0, 1.0, 1.0, 1.0]));
        assert!(is_hidden([1.0, -0.01, 1.0, 1.0]));
        assert!(!is_hidden([0.001, 1.0, 2.0, 3.0]));
        assert!(!is_hidden([f32::NAN; 4]), "NaN must be treated as visible");

        // Refine only when coarse tile returned 2, no ocean quad has been seen yet, and guards are active.
        assert!(should_refine_ocean_tile(2, 0, true));
        assert!(!should_refine_ocean_tile(2, 1, true), "already seen ocean stays on vanilla fast path");
        assert!(!should_refine_ocean_tile(2, 0, false), "guarded/off stays on vanilla path");
        assert!(!should_refine_ocean_tile(1, 0, true));
        assert!(!should_refine_ocean_tile(0, 0, true));
    }

    #[test]
    fn call_displacements_layout_and_log_line_match() {
        assert_eq!(leads(WATER_LIST_CALL.0 + 1, WATER_LIST_CALL.1[1..].try_into().unwrap(), 0), WATER_LIST_CALL.2);
        assert_eq!(leads(OCEAN_TILE_CALL.0 + 1, OCEAN_TILE_CALL.1[1..].try_into().unwrap(), 0), OCEAN_TILE_CALL.2);
        assert_eq!(align_of::<Vec4>(), 16);
        assert_eq!(size_of::<Aabb>(), 32);
        assert_eq!(align_of::<Frustum>(), 16);
        assert_eq!(size_of::<Frustum>(), 96);
        assert!(told(&[0; 15]).is_none());
        let line = told(&[120, 120, 111, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 14, 1500]).unwrap();
        assert!(line.starts_with("hidden water: in 120 frames, 120 over-8 lists (111 hidden, 1 seen; held: 1 mirror, 1 cut, 1 cutscene, 0 mode, 1 rays, 1 close, 1 aiming, 1 hiz, 1 other; 1500 entities tested)"), "{line}");
        assert!(line.contains("14 coarse ocean tiles refined"), "{line}");
    }

    #[test]
    fn calm_anchors_side_and_one_shot_handoff_match() {
        let disp = |piece: usize, at: usize| CALM_CODE[piece].1[at..at + 4].try_into().unwrap();
        assert_eq!(leads(CALM_NAMED_AT[0].1, disp(0, 2), CALM_NAMED_AT[0].2), WATER_SIDE_IDX);
        assert_eq!(leads(CALM_NAMED_AT[1].1, disp(0, 15), CALM_NAMED_AT[1].2), WATER_SIDE_FLIP);
        assert_eq!(leads(CALM_NAMED_AT[2].1, disp(1, 1), CALM_NAMED_AT[2].2), WATER_SIDE_FN);
        assert_eq!(leads(CALM_NAMED_AT[3].1, disp(1, 7), CALM_NAMED_AT[3].2), LOCAL_WATER_SEEN);
        assert_eq!(leads(CALM_NAMED_AT[4].1, disp(2, 3), CALM_NAMED_AT[4].2), OCEAN_SLOTS);
        assert_eq!(leads(CALM_NAMED_AT[5].1, disp(3, 3), CALM_NAMED_AT[5].2), NEAR_WATER_SEEN);
        assert_eq!(u32::from_le_bytes(CALM_CODE[2].1[10..14].try_into().unwrap()) as usize, OCEAN_SLOT_STRIDE);
        assert_eq!(u32::from_le_bytes(CALM_CODE[2].1[18..22].try_into().unwrap()) as usize, OCEAN_COUNT_OFF);

        assert_eq!(water_side_of(0, 0), Some(0));
        assert_eq!(water_side_of(1, 0), Some(1));
        assert_eq!(water_side_of(0, 1), Some(1));
        assert_eq!(water_side_of(1, 1), Some(0));
        assert_eq!(water_side_of(2, 0), None);
        assert_eq!(water_side_of(2, 1), None);

        // `take_calm()` consumes a stored hint once and resets to `CALM_INDOOR`, so an indoor frame never inherits stale `CALM_OK`.
        CALM_HINT.store(CALM_OK, Release);
        assert_eq!(take_calm(), CALM_OK);
        assert_eq!(take_calm(), CALM_INDOOR);
    }
}
