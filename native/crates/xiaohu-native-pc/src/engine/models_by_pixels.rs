// SPDX-License-Identifier: GPL-3.0-or-later
//! Pixel-area model LOD transitions for retail 1.0.2.1 (`XIAOHU_NATIVE_MODELS_BY_PIXELS=1`; off by itself).
//!
//! The title steps each model to its next simpler level at fixed metres tuned for a console's picture. At lower drawn
//! line counts, dense models keep their fine level long after their triangles have shrunk below a drawn pixel. Here each
//! level below the last stays only while its mean visible triangle is larger than `AREA` drawn pixels
//! (`XIAOHU_NATIVE_MODELS_BY_PIXELS_AREA`, `0.25..=4.0`, default `1.0`), never earlier than where the next level's mean
//! triangle reaches 16 drawn pixels, never nearer than `3 * radius + 2` metres, never below 0.35 of the title's own end,
//! and never later than the title's own end.
//!
//! Each model's sphere (`+0x20`, `+0x2C`) is checked against its bounding box (`+0x30`, `+0x40`) before use; models
//! failing that check are left as they are and counted separately in the log. Each level keeps at least 0.35 of its
//! authored band width so no intermediate level collapses into a pop. The title's models are never written to: the
//! scalar selector (`+0xB0760`) gets a 0x80-byte stack copy with the new ends, and the three GPU-group distance
//! callbacks (`+0x646D1E8`, `+0x646D858`, `+0x646DEB8`) scale their outputs by the same ratios and re-clamp positive
//! fade widths to half of each new step. Cutscenes pass the title's model straight through and ramp back in over 128
//! frames once play resumes; turns held off via [`super::parts::MODELS_BY_PIXELS`] switch immediately. Left unhooked
//! beside `MODEL_DETAIL`, `NEAR_BUILDINGS`, `FAR_DETAIL`, `LOD_GRADIENT`, `TREE_REACH`, `TREE_DISTANCE`, or
//! `TREE_CHANGE`.

use std::mem::MaybeUninit;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

use super::parts::MODELS_BY_PIXELS;
use super::tree_quality::{DRAW, DRAW_ALT};

const AREA_SWITCH: &str = "XIAOHU_NATIVE_MODELS_BY_PIXELS_AREA";
const MAX_PX_SWITCH: &str = "XIAOHU_NATIVE_MODELS_BY_PIXELS_MAX_PX";

/// Switches that hook the same selector or group slots and ask for farther or blended detail.
const CONFLICTS: [&str; 7] = [
    "XIAOHU_NATIVE_MODEL_DETAIL",
    "XIAOHU_NATIVE_NEAR_BUILDINGS",
    "XIAOHU_NATIVE_FAR_DETAIL",
    "XIAOHU_NATIVE_LOD_GRADIENT",
    "XIAOHU_NATIVE_TREE_REACH",
    "XIAOHU_NATIVE_TREE_DISTANCE",
    "XIAOHU_NATIVE_TREE_CHANGE",
];

/// Retail scalar LOD selector (`+0xB0760`), full entry bytes checked at startup; first 6 bytes are three whole pushes.
const SCALAR: usize = 0x000B_0760;
const SCALAR_MOVE: usize = 6;
#[rustfmt::skip]
const SCALAR_ENTRY: [u8; 44] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
    0x48, 0x83, 0xEC, 0x50,
    0xC5, 0xF8, 0x29, 0x7C, 0x24, 0x40,
    0xC5, 0xF8, 0x29, 0x74, 0x24, 0x30,
    0xC5, 0xFA, 0x10, 0xB4, 0x24, 0xD8, 0x00, 0x00, 0x00,
    0xC5, 0xFA, 0x10, 0x9C, 0x24, 0xC0, 0x00, 0x00, 0x00,
];

/// The three GPU-group drawable vtable slots filling `[f32; 4]` LOD distances.
const SLOTS: [usize; 3] = [0x0646_D1E8, 0x0646_D858, 0x0646_DEB8];

/// World draw-distance scale (`draw_distance` row) and per-frame selector scale (update slot `+0xA8` / render slot `+0x128`).
const WORLD_SCALE: usize = 0x0A15_E200;
const FRAME_SCALE_UPDATE: usize = 0x0A15_E128;
const FRAME_SCALE_RENDER: usize = 0x0A15_E1A8;
/// Thread flags in the title's TLS block (`+0x12D8`); `+0xB0760` picks `FRAME_SCALE_RENDER` when `flags & 0x26 != 0`.
const THREAD_FLAGS: usize = 0x12D8;
const RENDER_THREAD_MASK: u32 = 0x26;

/// Title model (`rmcLodGroup`) and sub-object offsets.
const MODEL_SIZE: usize = 0x80;
const OFF_CENTER: usize = 0x20;
const OFF_RADIUS: usize = 0x2C;
const OFF_BOX_MIN: usize = 0x30;
const OFF_BOX_MAX: usize = 0x40;
const OFF_LEVELS: usize = 0x50;
const OFF_ENDS: usize = 0x70;
const OFF_LEVEL_MESHES: usize = 0x00;
const OFF_LEVEL_COUNT: usize = 0x08;
const OFF_MESH_PARTS: usize = 0x08;
const OFF_MESH_PART_COUNT: usize = 0x36;
const OFF_PART_INDEX: usize = 0x40;
const OFF_INDEX_TRIS: usize = 0x0A;
const TRI_MASK: u32 = 0x007F_FFFF;
const OFF_OBJ_MESH: usize = 8;

/// Sanity bounds for walking a model's level hierarchy.
const MAX_MESHES: usize = 64;
const MAX_PARTS: usize = 64;

/// Rule constants: target mean triangle area, next-level coarseness guard, minimum share of stock end, reference half-FOV.
const AREA_DEFAULT: f32 = 1.0;
const AREA_MIN: f32 = 0.25;
const AREA_MAX: f32 = 4.0;
const MAX_PX_MIN: f32 = 16.0;
const MAX_PX_MAX: f32 = 240.0;
const NEXT_AREA: f32 = 16.0;
const MIN_SHARE: f32 = 0.35;
const HALF_FOV_DEG: f32 = 25.0;

/// How often (in frames) `frame()` polls `settings::output()` and `upscaler::drawn_part()` (both take locks).
const LOOKS: u32 = 16;
/// Per-frame ramp step after a cutscene ends (128 frames, exact in binary f32, ~2 s at 60 fps) so models never pop all at once.
const BLEND_STEP: f32 = 1.0 / 128.0;

const CACHE_LEN: usize = 16_384;
const RATIO_ONE: u16 = u16::MAX;

type Ptr = *const u8;
type Scalar = unsafe extern "win64" fn(*mut u32, *mut i32, Ptr, u32, u32, u32, f32, u32, u8, f32);
type Draw = unsafe extern "win64" fn(Ptr, *mut [f32; 4], *mut f32) -> u32;

/// 16-byte aligned stack copy of the title's 0x80-byte LOD group so aligned SSE/AVX loads inside the original stay safe.
#[repr(C, align(16))]
struct ModelCopy([u8; MODEL_SIZE]);

/// Per-frame parameters governing the rule, easing blend, and cache epoch.
#[derive(Clone, Copy, Debug)]
struct View {
    lines: u32,
    out_lines: u32,
    world_scale: f32,
    area: f32,
    max_px: f32,
    blend: f32,
    epoch: u32,
}

/// Lock-free, fixed-size cache of packed 16-bit tag + three 16-bit ratios, plus parallel tagged triangle deltas for logging.
struct Cache<const N: usize> {
    ratios: [AtomicU64; N],
    tris: [AtomicU64; N],
}

impl<const N: usize> Cache<N> {
    const fn new() -> Self {
        assert!(N > 0 && N.is_power_of_two());
        Self { ratios: [const { AtomicU64::new(0) }; N], tris: [const { AtomicU64::new(0) }; N] }
    }

    #[inline]
    fn key(&self, mesh: usize, levels: [usize; 4], ends: [f32; 4], radius: f32, last: usize, epoch: u32) -> (usize, u16) {
        let mut h = mix(0xD6E8_FEB8_6659_FD93, mesh as u64);
        for level in levels {
            h = mix(h, level as u64);
        }
        h = mix(h, u64::from(ends[0].to_bits()) | (u64::from(ends[1].to_bits()) << 32));
        h = mix(h, u64::from(ends[2].to_bits()) | (u64::from(ends[3].to_bits()) << 32));
        h = mix(h, u64::from(radius.to_bits()) | (u64::from(epoch) << 32));
        h = mix(h, last as u64);
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 27;
        h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
        h ^= h >> 31;
        let slot = (h as usize) & (N - 1);
        let raw_tag = (h >> 48) as u16;
        // Reserve tag 0 for empty zero-initialized slots so an empty slot never matches.
        let tag = if raw_tag == 0 { 1 } else { raw_tag };
        (slot, tag)
    }

    #[inline]
    fn get_ratios(&self, slot: usize, tag: u16) -> Option<[u16; 3]> {
        unpack_word(self.ratios[slot].load(Relaxed), tag)
    }

    #[inline]
    fn put_ratios(&self, slot: usize, tag: u16, ratios: [u16; 3]) {
        self.ratios[slot].store(pack_word(tag, ratios), Relaxed);
    }

    #[inline]
    fn get_tris(&self, slot: usize, tag: u16) -> Option<[u16; 3]> {
        unpack_word(self.tris[slot].load(Relaxed), tag)
    }

    #[inline]
    fn put_tris(&self, slot: usize, tag: u16, deltas: [u16; 3]) {
        self.tris[slot].store(pack_word(tag, deltas), Relaxed);
    }
}

/// Diagnostic counters reported periodically by [`line`].
struct Counts {
    /// Whether this frame is counted: one in [`LOOKS`]. The selector runs thousands of times a frame on many threads, and a number all of them add to is a line of
    /// the processor's memory they take from each other each time.
    now: AtomicBool,
    asked: AtomicU64,
    simpler: AtomicU64,
    tris_saved: AtomicU64,
    total_tris_saved: AtomicU64,
    inspected: AtomicU64,
    odd: AtomicU64,
    bad_bounds: AtomicU64,
    frames: AtomicU32,
}

impl Counts {
    const fn new() -> Self {
        Self {
            now: AtomicBool::new(true),
            asked: AtomicU64::new(0),
            simpler: AtomicU64::new(0),
            tris_saved: AtomicU64::new(0),
            total_tris_saved: AtomicU64::new(0),
            inspected: AtomicU64::new(0),
            odd: AtomicU64::new(0),
            bad_bounds: AtomicU64::new(0),
            frames: AtomicU32::new(0),
        }
    }
}

struct Report {
    frames: u32,
    lines: u32,
    area: f32,
    asked: u64,
    simpler: u64,
    tris_saved: u64,
    total_tris: u64,
    inspected: u64,
    odd: u64,
    bad_bounds: u64,
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static SCALAR_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static DRAWS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static AREA: AtomicU32 = AtomicU32::new(AREA_DEFAULT.to_bits());
static MAX_PX: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static CUTSCENE: AtomicBool = AtomicBool::new(false);
static BLEND: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static LAST_LINES: AtomicU32 = AtomicU32::new(0);
static OUT_LINES: AtomicU32 = AtomicU32::new(0);
static LAST_EPOCH_OUT: AtomicU32 = AtomicU32::new(0);
static LOOKED: AtomicU32 = AtomicU32::new(0);
/// Packed `(epoch: u16, drawn_lines: u16, world_scale: f32)` so hot-path threads read all three atomically.
static SNAPSHOT: AtomicU64 = AtomicU64::new(0);
static CACHE: Cache<CACHE_LEN> = Cache::new();
static COUNTS: Counts = Counts::new();

#[inline]
fn mix(mut state: u64, value: u64) -> u64 {
    state ^= value;
    state = state.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    state ^ (state >> 30)
}

#[inline]
fn pack_word(tag: u16, values: [u16; 3]) -> u64 {
    u64::from(tag) << 48 | u64::from(values[0]) << 32 | u64::from(values[1]) << 16 | u64::from(values[2])
}

#[inline]
fn unpack_word(word: u64, expected_tag: u16) -> Option<[u16; 3]> {
    (expected_tag != 0 && (word >> 48) as u16 == expected_tag).then_some([(word >> 32) as u16, (word >> 16) as u16, word as u16])
}

#[inline]
fn pack_snapshot(epoch: u16, drawn_lines: u16, world_scale: f32) -> u64 {
    u64::from(epoch) << 48 | u64::from(drawn_lines) << 32 | u64::from(world_scale.to_bits())
}

#[inline]
fn unpack_snapshot(word: u64) -> (u32, u32, f32) {
    (((word >> 48) & 0xFFFF) as u32, ((word >> 32) & 0xFFFF) as u32, f32::from_bits(word as u32))
}

/// Advances `epoch` whenever drawn lines, world scale, or target triangle area change.
#[inline]
fn next_epoch(epoch: u16, prev: (u16, u32, u32), now: (u16, u32, u32)) -> u16 {
    if prev == now { epoch } else { epoch.wrapping_add(1) }
}

/// Clamps the title's world draw-distance scale to `0.25..=4.0`, defaulting to `1.0` when non-finite or non-positive.
#[inline]
fn clamp_world_scale(raw: f32) -> f32 {
    if raw.is_finite() && raw > 0.0 { raw.clamp(0.25, 4.0) } else { 1.0 }
}

/// Parses `XIAOHU_NATIVE_MODELS_BY_PIXELS_AREA` (`0.25..=4.0`, default `fallback`).
fn parse_area_with(raw: Option<&str>, fallback: f32) -> f32 {
    let Some(raw) = raw else { return fallback };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return fallback;
    }
    match trimmed.parse::<f32>() {
        Ok(v) if v.is_finite() && v > 0.0 => v.clamp(AREA_MIN, AREA_MAX),
        _ => fallback,
    }
}

#[cfg(test)]
fn parse_area(raw: Option<&str>) -> f32 {
    parse_area_with(raw, AREA_DEFAULT)
}

/// Parses `XIAOHU_NATIVE_MODELS_BY_PIXELS_MAX_PX` (`0`/`off`: unguarded; `16..=240` display px: never shorten while
/// the object's projected diameter exceeds this many display pixels).
fn parse_max_px(raw: Option<&str>, fallback: f32) -> f32 {
    let Some(raw) = raw else { return fallback };
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return fallback;
    }
    if matches!(trimmed.as_str(), "0" | "off" | "none" | "false" | "no") {
        return 0.0;
    }
    match trimmed.parse::<f32>() {
        Ok(v) if v.is_finite() && v > 0.0 => v.clamp(MAX_PX_MIN, MAX_PX_MAX),
        _ => fallback,
    }
}

/// Drawn lines of an output of `output` at `part` of each side (same computation as `car_detail::drawn_lines`).
fn drawn_lines(output: Option<(u32, u32)>, part: f32) -> Option<u32> {
    let (w, h) = output.filter(|&(w, h)| w > 0 && h > 0)?;
    let part = if part.is_finite() && part > 0.0 { part.min(1.0) } else { 1.0 };
    Some(crate::render::upscaler::size_of_part([w, h], f64::from(part))[1])
}

/// Returns the first conflicting switch that is enabled, matching each module's own switch parser.
fn conflicting(get: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    CONFLICTS.into_iter().find(|&name| {
        let Some(raw) = get(name) else { return false };
        let word = raw.trim().to_ascii_lowercase();
        match name {
            "XIAOHU_NATIVE_MODEL_DETAIL" => !super::model_detail::is_off(&raw),
            "XIAOHU_NATIVE_NEAR_BUILDINGS" => word
                .strip_suffix('x')
                .unwrap_or(&word)
                .parse::<f32>()
                .ok()
                .is_some_and(|v| v > 1.0 && v <= 3.0),
            "XIAOHU_NATIVE_TREE_REACH" | "XIAOHU_NATIVE_TREE_DISTANCE" => {
                matches!(word.as_str(), "1" | "on" | "true" | "yes" | "auto" | "1.5" | "1.5x" | "2" | "2x")
            }
            // `FAR_DETAIL`, `LOD_GRADIENT`, and `TREE_CHANGE` all use `xiaohu_native_core::switch::on`, where only
            // empty / `0` / `off` / `false` / `no` are off and any other token parses as on.
            _ => !matches!(word.as_str(), "" | "0" | "off" | "false" | "no"),
        }
    })
}

/// Checks that the sphere at `+0x20`/`+0x2C` agrees with the axis-aligned box at `+0x30`/`+0x40`.
/// If the struct layout ever differs, models fail this check and are counted separately in the log.
fn bounds_fit(center: [f32; 3], radius: f32, min: [f32; 3], max: [f32; 3]) -> bool {
    if !radius.is_finite() || radius <= 0.0 || !center.iter().chain(&min).chain(&max).all(|v| v.is_finite()) {
        return false;
    }
    let mut diag_sq = 0.0f32;
    let mut dist_sq = 0.0f32;
    for a in 0..3 {
        if min[a] > max[a] {
            return false;
        }
        let span = max[a] - min[a];
        let mid = min[a] + 0.5 * span;
        let off = center[a] - mid;
        diag_sq += span * span;
        dist_sq += off * off;
    }
    let half = 0.5 * diag_sq.sqrt();
    let dist = dist_sq.sqrt();
    half.is_finite() && half > 0.0 && dist.is_finite() && radius >= 0.25 * half && radius <= 1.5 * half && dist <= radius
}

/// Computes new unscaled end distances for levels `0..last`, or `None` when anything in the model is odd.
/// Leaves the model alone if `last == 0`; clamps `last` to `3`.
#[cfg(test)]
fn compute_ends(
    radius: f32,
    ends: [f32; 4],
    triangles: [u32; 4],
    last: usize,
    drawn_lines: u32,
    world_scale: f32,
    area: f32,
) -> Option<[f32; 4]> {
    compute_ends_guarded(radius, ends, triangles, last, drawn_lines, world_scale, area, 0, 0.0)
}

/// As [`compute_ends`], plus an optional display-pixel object-height guard (`max_px`): never pulls a transition closer
/// than the distance at which the object's bounding-sphere diameter shrinks to `max_px` output pixels.
#[allow(clippy::too_many_arguments)]
fn compute_ends_guarded(
    radius: f32,
    ends: [f32; 4],
    triangles: [u32; 4],
    last: usize,
    drawn_lines: u32,
    world_scale: f32,
    area: f32,
    out_lines: u32,
    max_px: f32,
) -> Option<[f32; 4]> {
    if last == 0 || drawn_lines == 0 || !radius.is_finite() || radius <= 0.0 || !area.is_finite() || area <= 0.0 {
        return None;
    }
    let last = last.min(3);
    let mut prev_end = 0.0f32;
    for &end in &ends[..=last] {
        if !end.is_finite() || end <= prev_end {
            return None;
        }
        prev_end = end;
    }
    for i in 0..=last {
        if triangles[i] == 0 {
            return None;
        }
        if i < last && triangles[i + 1] >= triangles[i] {
            return None;
        }
    }
    let scale = clamp_world_scale(world_scale);
    let fov_denom = 2.0 * HALF_FOV_DEG.to_radians().tan();
    let p = drawn_lines as f32 / fov_denom;
    let size_floor = if max_px.is_finite() && max_px > 0.0 && out_lines > 0 {
        let p_out = out_lines as f32 / fov_denom;
        2.0 * radius * p_out / max_px
    } else {
        0.0
    };
    let near_floor = (3.0 * radius + 2.0).max(size_floor);
    let mut out = ends;
    for i in 0..last {
        let sharp = radius * p * (std::f32::consts::TAU / (triangles[i] as f32 * area)).sqrt();
        let next_good = radius * p * (std::f32::consts::TAU / (triangles[i + 1] as f32 * NEXT_AREA)).sqrt();
        let metres = sharp.max(next_good).max(near_floor);
        let candidate = (metres / scale).min(ends[i]).max(ends[i] * MIN_SHARE);
        if !candidate.is_finite() || candidate <= 0.0 {
            return None;
        }
        out[i] = candidate;
    }
    // Keep strictly rising order and at least `MIN_SHARE` of each stock band so no intermediate level collapses into a pop.
    for i in 1..last {
        let min_end = (out[i - 1] + (ends[i] - ends[i - 1]) * MIN_SHARE).max(out[i - 1].next_up());
        if out[i] < min_end {
            out[i] = min_end.min(ends[i]);
        }
    }
    (out[last - 1] < out[last]).then_some(out)
}

#[inline]
fn encode_ratio(new_end: f32, orig_end: f32) -> u16 {
    if !new_end.is_finite() || !orig_end.is_finite() || orig_end <= 0.0 || new_end >= orig_end {
        return RATIO_ONE;
    }
    let r = (new_end / orig_end).clamp(0.0, 1.0);
    // Round up so 16-bit quantization never pulls a level below its distance floor and never exceeds 1.0.
    ((r * f32::from(RATIO_ONE)).ceil() as u32).min(u32::from(RATIO_ONE)) as u16
}

#[inline]
fn decode_ratio(code: u16) -> f32 {
    if code == RATIO_ONE { 1.0 } else { f32::from(code) / f32::from(RATIO_ONE) }
}

/// Steps the post-cutscene blend factor (`0.0` during cutscenes, ramping back to `1.0` over 128 frames).
#[inline]
fn eased_blend(now: f32, cutscene: bool) -> f32 {
    if cutscene {
        0.0
    } else {
        let cur = if now.is_finite() { now.clamp(0.0, 1.0) } else { 1.0 };
        (cur + BLEND_STEP).min(1.0)
    }
}

/// Blends a target ratio toward `1.0` (stock) when `blend < 1.0`.
#[inline]
fn blend_ratio(ratio: f32, blend: f32) -> f32 {
    if blend >= 1.0 {
        ratio
    } else if blend <= 0.0 {
        1.0
    } else {
        (1.0 - blend * (1.0 - ratio)).clamp(ratio, 1.0)
    }
}

/// Applies cached ratios to `orig[0..last]`, preserving minimum band widths and leaving `orig[last..]` untouched.
fn apply_ratios(orig: [f32; 4], ratios: [u16; 3], last: usize, blend: f32) -> Option<[f32; 4]> {
    if last == 0 {
        return None;
    }
    let last = last.min(3);
    let mut prev = 0.0f32;
    for &end in &orig[..=last] {
        if !end.is_finite() || end <= prev {
            return None;
        }
        prev = end;
    }
    let b = if blend.is_finite() { blend.clamp(0.0, 1.0) } else { 1.0 };
    if b <= 0.0 {
        return Some(orig);
    }
    let mut out = orig;
    for i in 0..last {
        if ratios[i] < RATIO_ONE {
            let r = blend_ratio(decode_ratio(ratios[i]), b);
            out[i] = (orig[i] * r).min(orig[i]);
        }
    }
    for i in 1..last {
        let min_end = (out[i - 1] + (orig[i] - orig[i - 1]) * MIN_SHARE).max(out[i - 1].next_up());
        if out[i] < min_end {
            out[i] = min_end.min(orig[i]);
        }
    }
    (out[last - 1] < out[last]).then_some(out)
}

/// Limits positive group fade widths to half of each new step (`0.5 * (ends[i] - ends[i-1])`, with `ends[-1] = 0`).
/// Zero or negative fades and entries from `last` onward stay as they are.
fn clamp_fades(ends: &[f32; 4], fades: &mut [f32; 4], last: usize) {
    let last = last.min(3);
    let mut prev = 0.0f32;
    for i in 0..last {
        let step = ends[i] - prev;
        if step.is_finite() && step > 0.0 && fades[i].is_finite() && fades[i] > 0.0 {
            fades[i] = fades[i].min(0.5 * step);
        }
        prev = ends[i];
    }
}

/// Packs a triangle delta into 16 bits (4-bit shift + 12-bit mantissa): exact up to 4,095, within 0.025 % up to 134M.
#[inline]
fn encode_tris(n: u32) -> u16 {
    if n < 4096 {
        return n as u16;
    }
    if n >= (0x0FFF << 15) {
        return u16::MAX;
    }
    let shift = (32 - n.leading_zeros() - 12).min(15);
    let mant = ((n >> shift) & 0x0FFF) as u16;
    ((shift as u16) << 12) | mant
}

#[inline]
fn decode_tris(code: u16) -> u64 {
    let shift = code >> 12;
    u64::from(code & 0x0FFF) << shift
}

#[inline]
fn deltas_between(deltas: [u16; 3], from: usize, to: usize) -> u64 {
    let mut sum = 0u64;
    for i in from..to.min(3) {
        sum += decode_tris(deltas[i]);
    }
    sum
}

/// Cheaply replicates the scalar selector's distance rule (`k * frame_scale * end[i] > distance`) for logging.
#[inline]
fn pick_level(ends: &[f32; 4], last: usize, threshold_scale: f32, distance: f32) -> usize {
    for (i, &end) in ends[..last].iter().enumerate() {
        if threshold_scale * end > distance {
            return i;
        }
    }
    last
}

#[inline]
fn plausible(p: Ptr) -> bool {
    (0x1_0000..0x8000_0000_0000).contains(&(p as usize))
}

#[inline]
unsafe fn field<T: Copy>(p: Ptr, offset: usize) -> T {
    // SAFETY: caller supplies a live title (or test) record with a `T` at `offset`.
    unsafe { p.add(offset).cast::<T>().read_unaligned() }
}

/// Walks one level's mesh and part arrays to count its total triangles, returning `None` on null or out-of-range counts.
///
/// # Safety
/// `level` must be a valid pointer to a title model level structure (or made-up memory with the same layout).
unsafe fn walk_level(level: Ptr) -> Option<u32> {
    if !plausible(level) {
        return None;
    }
    // SAFETY: `level` is a live model level with mesh array pointer at `+0x00` and mesh count at `+0x08`.
    let mesh_count = unsafe { field::<u16>(level, OFF_LEVEL_COUNT) } as usize;
    if mesh_count == 0 || mesh_count > MAX_MESHES {
        return None;
    }
    // SAFETY: as above.
    let meshes = unsafe { field::<Ptr>(level, OFF_LEVEL_MESHES) };
    if !plausible(meshes) {
        return None;
    }
    let mut total = 0u32;
    for m in 0..mesh_count {
        // SAFETY: `m < mesh_count`, reading pointer entry `m` from the level's mesh pointer array.
        let submesh = unsafe { field::<Ptr>(meshes, m * 8) };
        if !plausible(submesh) {
            return None;
        }
        // SAFETY: `submesh` has its part count at `+0x36` and part array pointer at `+0x08`.
        let part_count = unsafe { field::<u16>(submesh, OFF_MESH_PART_COUNT) } as usize;
        if part_count > MAX_PARTS {
            return None;
        }
        if part_count == 0 {
            continue;
        }
        // SAFETY: as above.
        let parts = unsafe { field::<Ptr>(submesh, OFF_MESH_PARTS) };
        if !plausible(parts) {
            return None;
        }
        for p in 0..part_count {
            // SAFETY: `p < part_count`, reading pointer entry `p` from the submesh's part pointer array.
            let part = unsafe { field::<Ptr>(parts, p * 8) };
            if !plausible(part) {
                return None;
            }
            // SAFETY: `part` has an optional index-data pointer at `+0x40`.
            let index_data = unsafe { field::<Ptr>(part, OFF_PART_INDEX) };
            if index_data.is_null() {
                continue;
            }
            if !plausible(index_data) {
                return None;
            }
            // SAFETY: index data holds an unaligned u32 triangle count masked by `0x7F_FFFF` at `+0x0A`.
            let tris = unsafe { field::<u32>(index_data, OFF_INDEX_TRIS) } & TRI_MASK;
            total = total.saturating_add(tris);
        }
    }
    (total > 0).then_some(total)
}

/// Walks every level `0..=last` (all pointers must be non-null) and returns their triangle counts.
///
/// # Safety
/// Every non-null entry of `levels[..=last.min(3)]` must point to a valid title level structure.
unsafe fn walk_model(levels: [usize; 4], last: usize) -> Option<[u32; 4]> {
    if last == 0 {
        return None;
    }
    let last = last.min(3);
    let mut tris = [0u32; 4];
    for i in 0..=last {
        let level = levels[i] as Ptr;
        if level.is_null() {
            return None;
        }
        // SAFETY: by contract.
        tris[i] = unsafe { walk_level(level) }?;
    }
    Some(tris)
}

/// Looks up or computes cached ratios for `mesh`; on miss validates bounds, walks levels, and populates the cache.
///
/// # Safety
/// `mesh` must point to a live 0x80-byte title LOD group whose levels `0..=last` are readable.
unsafe fn lookup_ratios<const N: usize>(cache: &Cache<N>, counts: &Counts, mesh: Ptr, last: usize, view: View) -> ([u16; 3], [f32; 4], usize, u16) {
    // SAFETY: `mesh` is a valid 0x80-byte LOD group (`+0x2C` radius, `+0x50` levels, `+0x70` ends).
    let (radius, levels, orig_ends) = unsafe {
        (
            field::<f32>(mesh, OFF_RADIUS),
            field::<[usize; 4]>(mesh, OFF_LEVELS),
            field::<[f32; 4]>(mesh, OFF_ENDS),
        )
    };
    let (slot, tag) = cache.key(mesh as usize, levels, orig_ends, radius, last, view.epoch);
    if let Some(ratios) = cache.get_ratios(slot, tag) {
        return (ratios, orig_ends, slot, tag);
    }
    counts.inspected.fetch_add(1, Relaxed);
    // SAFETY: `mesh` is a 0x80-byte LOD group with sphere center at `+0x20` and AABB corners at `+0x30` / `+0x40`.
    let (center, box_min, box_max) = unsafe {
        (
            field::<[f32; 3]>(mesh, OFF_CENTER),
            field::<[f32; 3]>(mesh, OFF_BOX_MIN),
            field::<[f32; 3]>(mesh, OFF_BOX_MAX),
        )
    };
    if !bounds_fit(center, radius, box_min, box_max) {
        counts.bad_bounds.fetch_add(1, Relaxed);
        cache.put_ratios(slot, tag, [RATIO_ONE; 3]);
        return ([RATIO_ONE; 3], orig_ends, slot, tag);
    }
    // SAFETY: by contract, non-null level pointers up to `last` are readable title levels.
    let computed = unsafe { walk_model(levels, last) }.and_then(|tris| {
        let new_ends = compute_ends_guarded(radius, orig_ends, tris, last, view.lines, view.world_scale, view.area, view.out_lines, view.max_px)?;
        let mut ratios = [RATIO_ONE; 3];
        let mut deltas = [0u16; 3];
        for i in 0..last {
            ratios[i] = encode_ratio(new_ends[i], orig_ends[i]);
            deltas[i] = encode_tris(tris[i].saturating_sub(tris[i + 1]));
        }
        Some((ratios, deltas))
    });
    match computed {
        Some((ratios, deltas)) => {
            cache.put_tris(slot, tag, deltas);
            cache.put_ratios(slot, tag, ratios);
            (ratios, orig_ends, slot, tag)
        }
        None => {
            counts.odd.fetch_add(1, Relaxed);
            cache.put_ratios(slot, tag, [RATIO_ONE; 3]);
            ([RATIO_ONE; 3], orig_ends, slot, tag)
        }
    }
}

/// Picks the per-frame scale slot matching `+0xB0760`: render-thread callers (`TLS+0x12D8 & 0x26 != 0`) read `+0xA15E1A8`.
#[inline]
fn frame_scale_rva(thread_flags: Option<u32>) -> usize {
    if thread_flags.is_some_and(|flags| flags & RENDER_THREAD_MASK != 0) {
        FRAME_SCALE_RENDER
    } else {
        FRAME_SCALE_UPDATE
    }
}

/// Reads this thread's title TLS flags at `+0x12D8`, or `None` on threads without a title TLS block.
#[inline]
fn current_thread_flags() -> Option<u32> {
    let block = super::thread_block();
    // SAFETY: `block` is the calling thread's own title TLS block (`+0x12D8` holds thread flags, matching `ray_gather::place`).
    plausible(block as Ptr).then(|| unsafe { crate::title::get::<u32>(block + THREAD_FLAGS) })
}

/// Core selector wrapper, factored out so unit tests can run it against a stand-in original.
/// `frame_scale` is `Some(scale)` on the 1-in-16 counted frame and `None` on uncounted frames.
///
/// # Safety
/// `original` and its arguments must satisfy the title's scalar selector ABI (`+0xB0760`).
#[allow(clippy::too_many_arguments)]
unsafe fn select_with<const N: usize>(
    original: Scalar,
    cache: &Cache<N>,
    counts: &Counts,
    active: bool,
    view: View,
    frame_scale: Option<f32>,
    index: *mut u32,
    fade: *mut i32,
    mesh: Ptr,
    flags: u32,
    shift: u32,
    last: u32,
    distance: f32,
    forced: u32,
    lock: u8,
    k: f32,
) {
    if !active || view.lines == 0 || !view.blend.is_finite() || view.blend <= 0.0 || last == 0 {
        // SAFETY: forwarding the original arguments unchanged.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    }
    // x86 `shr` masks the shift count by 31; fixed-LOD (`4..=6`) never dereferences `mesh`, and locked `bits == 7` ignores `ends`.
    let bits = flags.wrapping_shr(shift) & 7;
    if (4..=6).contains(&bits) || (bits == 7 && lock != 0) || !plausible(mesh) {
        // SAFETY: forwarding unchanged without touching `mesh` on fixed-LOD or locked calls.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    }
    // SAFETY: `mesh` is a plausible live LOD group and stock `+0xB0825` exits immediately when level 1 (`+0x58`) is null.
    if unsafe { field::<usize>(mesh, OFF_LEVELS + 8) } == 0 {
        // SAFETY: forwarding unchanged; single-level models never consult `ends`.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    }
    if frame_scale.is_some() {
        counts.asked.fetch_add(1, Relaxed);
    }
    let last_idx = (last as usize).min(3);
    // SAFETY: `mesh` is a live title LOD group passed to the selector.
    let (ratios, orig_ends, slot, tag) = unsafe { lookup_ratios(cache, counts, mesh, last_idx, view) };
    if ratios[..last_idx].iter().all(|&r| r == RATIO_ONE) {
        // SAFETY: nothing to change; hand over the title's model itself.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    }
    let Some(new_ends) = apply_ratios(orig_ends, ratios, last_idx, view.blend) else {
        // SAFETY: forwarding the original arguments unchanged.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    };
    if new_ends == orig_ends {
        // SAFETY: nothing changed after rounding or blending; hand over the title's model itself.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    }
    let mut copy = MaybeUninit::<ModelCopy>::uninit();
    // SAFETY: `mesh` is a readable 0x80-byte LOD group; `copy` is our 16-byte aligned stack copy. The original only reads `+0x50..+0x7F` of `mesh`.
    unsafe {
        std::ptr::copy_nonoverlapping(mesh, copy.as_mut_ptr().cast::<u8>(), MODEL_SIZE);
        let copy = copy.assume_init_mut();
        copy.0.as_mut_ptr().add(OFF_ENDS).cast::<[f32; 4]>().write_unaligned(new_ends);
        original(index, fade, copy.0.as_ptr(), flags, shift, last, distance, forced, lock, k);
    }
    let Some(frame_scale) = frame_scale else {
        return;
    };
    // Both `bits < 4` (ignores `forced`/`lock`) and `bits == 7 && lock == 0` (clamps by `forced.min(last_idx)`) run the distance loop.
    let threshold = k * frame_scale;
    if threshold.is_finite() && threshold > 0.0 && distance.is_finite() {
        let min_lvl = if bits == 7 { (forced as usize).min(last_idx) } else { 0 };
        let stock_lvl = pick_level(&orig_ends, last_idx, threshold, distance).max(min_lvl);
        let our_lvl = pick_level(&new_ends, last_idx, threshold, distance).max(min_lvl);
        if our_lvl > stock_lvl {
            counts.simpler.fetch_add(1, Relaxed);
            if let Some(deltas) = cache.get_tris(slot, tag) {
                counts.tris_saved.fetch_add(deltas_between(deltas, stock_lvl, our_lvl), Relaxed);
            }
        }
    }
}

/// Reads an aligned global `f32` from the mapped retail image.
///
/// # Safety
/// `base + rva` must point to a mapped, 4-byte-aligned float in the retail image.
#[inline]
unsafe fn read_f32_global(base: usize, rva: usize) -> f32 {
    // SAFETY: by contract.
    f32::from_bits(unsafe { AtomicU32::from_ptr((base + rva) as *mut u32) }.load(Relaxed))
}

#[allow(clippy::too_many_arguments)]
unsafe extern "win64" fn selector(
    index: *mut u32,
    fade: *mut i32,
    mesh: Ptr,
    flags: u32,
    shift: u32,
    last: u32,
    distance: f32,
    forced: u32,
    lock: u8,
    k: f32,
) {
    // SAFETY: `SCALAR_ORIGINAL` was published by `detour` before hooking `+0xB0760`.
    let original: Scalar = unsafe { std::mem::transmute(SCALAR_ORIGINAL.load(Acquire)) };
    let active = MODELS_BY_PIXELS.works() && !CUTSCENE.load(Relaxed);
    let (epoch, lines, world_scale) = unpack_snapshot(SNAPSHOT.load(Relaxed));
    let blend = f32::from_bits(BLEND.load(Relaxed));
    let view = View { lines, out_lines: OUT_LINES.load(Relaxed), world_scale, area: f32::from_bits(AREA.load(Relaxed)), max_px: f32::from_bits(MAX_PX.load(Relaxed)), blend, epoch };
    let base = BASE.load(Acquire);
    let frame_scale = if active && lines > 0 && blend > 0.0 && base != 0 && COUNTS.now.load(Relaxed) {
        // SAFETY: verified aligned update/render frame scale float in mapped retail image.
        Some(unsafe { read_f32_global(base, frame_scale_rva(current_thread_flags())) })
    } else {
        None
    };
    // SAFETY: forwarding verified retail selector call.
    unsafe {
        select_with(original, &CACHE, &COUNTS, active, view, frame_scale, index, fade, mesh, flags, shift, last, distance, forced, lock, k);
    }
}

unsafe extern "win64" fn distances<const SLOT: usize>(obj: Ptr, out: *mut [f32; 4], fades: *mut f32) -> u32 {
    let original_addr = DRAWS[SLOT].load(Acquire);
    if original_addr == 0 {
        return 0;
    }
    // SAFETY: verified drawable callback stored before replacing vtable slot.
    let original: Draw = unsafe { std::mem::transmute(original_addr) };
    // SAFETY: forwarding original group-distance callback arguments.
    let last = unsafe { original(obj, out, fades) };
    if !(1..=3).contains(&last) || !MODELS_BY_PIXELS.works() || CUTSCENE.load(Relaxed) || !plausible(obj) || out.is_null() {
        return last;
    }
    let blend = f32::from_bits(BLEND.load(Relaxed));
    if !blend.is_finite() || blend <= 0.0 {
        return last;
    }
    let (epoch, lines, world_scale) = unpack_snapshot(SNAPSHOT.load(Relaxed));
    if lines == 0 {
        return last;
    }
    // SAFETY: drawable object holds its model pointer at `+0x08`.
    let mesh = unsafe { field::<Ptr>(obj, OFF_OBJ_MESH) };
    if !plausible(mesh) {
        return last;
    }
    // SAFETY: `mesh` is a plausible live LOD group; level 1 pointer is at `+0x58`.
    if unsafe { field::<usize>(mesh, OFF_LEVELS + 8) } == 0 {
        return last;
    }
    let last_idx = last as usize;
    let view = View { lines, out_lines: OUT_LINES.load(Relaxed), world_scale, area: f32::from_bits(AREA.load(Relaxed)), max_px: f32::from_bits(MAX_PX.load(Relaxed)), blend, epoch };
    // SAFETY: `mesh` is the drawable's live LOD group.
    let (ratios, _, _, _) = unsafe { lookup_ratios(&CACHE, &COUNTS, mesh, last_idx, view) };
    if ratios[..last_idx].iter().all(|&r| r == RATIO_ONE) {
        return last;
    }
    // SAFETY: original `Draw` filled four floats at `out`.
    let orig = unsafe { out.read_unaligned() };
    if let Some(scaled) = apply_ratios(orig, ratios, last_idx, blend)
        && scaled != orig
    {
        // SAFETY: writing scaled distances back into the caller's `[f32; 4]` buffer.
        unsafe { out.write_unaligned(scaled) };
        if !fades.is_null() {
            // SAFETY: original `Draw` filled four fade widths at `fades`.
            let mut widths = unsafe { fades.cast::<[f32; 4]>().read_unaligned() };
            clamp_fades(&scaled, &mut widths, last_idx);
            // SAFETY: writing re-clamped fade widths back into `fades`.
            unsafe { fades.cast::<[f32; 4]>().write_unaligned(widths) };
        }
    }
    last
}

/// Called once a frame from `render::frames::ends` so hot-path threads never touch settings or upscaler locks.
pub(crate) fn frame() {
    if !MODELS_BY_PIXELS.is_in_place() {
        return;
    }
    let cutscene = crate::script_watch::cutscene_plays();
    CUTSCENE.store(cutscene, Relaxed);
    let blend = eased_blend(f32::from_bits(BLEND.load(Relaxed)), cutscene);
    BLEND.store(blend.to_bits(), Relaxed);
    let looks = LOOKED.fetch_add(1, Relaxed).is_multiple_of(LOOKS);
    COUNTS.now.store(looks, Relaxed);
    if looks || LAST_LINES.load(Relaxed) == 0 {
        let out = crate::settings::output();
        if let Some((_, h)) = out.filter(|&(w, h)| w > 0 && h > 0) {
            OUT_LINES.store(h, Relaxed);
        }
        if let Some(lines) = drawn_lines(out, crate::render::upscaler::drawn_part()) {
            LAST_LINES.store(lines, Relaxed);
        }
    }
    let lines = LAST_LINES.load(Relaxed).min(u32::from(u16::MAX)) as u16;
    let out_lines = OUT_LINES.load(Relaxed);
    let base = BASE.load(Acquire);
    // SAFETY: verified aligned world draw-distance scale float in mapped retail image.
    let world_scale = if base != 0 { clamp_world_scale(unsafe { read_f32_global(base, WORLD_SCALE) }) } else { 1.0 };
    let area_bits = AREA.load(Relaxed);
    let prev = SNAPSHOT.load(Relaxed);
    let (prev_epoch, prev_lines, prev_scale) = unpack_snapshot(prev);
    let out_changed = LAST_EPOCH_OUT.swap(out_lines, Relaxed) != out_lines;
    let mut next = next_epoch(prev_epoch as u16, (prev_lines as u16, prev_scale.to_bits(), area_bits), (lines, world_scale.to_bits(), area_bits));
    if out_changed && next == prev_epoch as u16 {
        next = next.wrapping_add(1);
    }
    if next != prev_epoch as u16 {
        SNAPSHOT.store(pack_snapshot(next, lines, world_scale), Relaxed);
    }
    if looks && MODELS_BY_PIXELS.works() && !cutscene && lines > 0 && blend > 0.0 {
        COUNTS.frames.fetch_add(1, Relaxed);
    }
}

fn format_line(r: &Report) -> Option<String> {
    if r.asked == 0 && r.inspected == 0 {
        return None;
    }
    let pct = if r.asked > 0 { r.simpler as f64 * 100.0 / r.asked as f64 } else { 0.0 };
    let per_frame = r.tris_saved as f64 / f64::from(r.frames.max(1));
    Some(format!(
        "models by pixels: in {} frames that were counted, one in 16 ({} drawn lines, area {:.2} px): {} level picks, {} simpler ({pct:.1} %), \
         {} triangles left out ({per_frame:.0}/frame, {} since start); {} models looked through ({} odd, left as they are; whose size does not fit their box: {})",
        r.frames, r.lines, r.area, r.asked, r.simpler, r.tris_saved, r.total_tris, r.inspected, r.odd, r.bad_bounds
    ))
}

/// Periodic log line reported by `render::hooks::others_lines`.
pub(crate) fn line() -> Option<String> {
    if !MODELS_BY_PIXELS.is_in_place() {
        return None;
    }
    let tris_saved = COUNTS.tris_saved.swap(0, Relaxed);
    let total_tris = COUNTS.total_tris_saved.fetch_add(tris_saved, Relaxed).saturating_add(tris_saved);
    let (_, lines, _) = unpack_snapshot(SNAPSHOT.load(Relaxed));
    format_line(&Report {
        frames: COUNTS.frames.swap(0, Relaxed),
        lines,
        area: f32::from_bits(AREA.load(Relaxed)),
        asked: COUNTS.asked.swap(0, Relaxed),
        simpler: COUNTS.simpler.swap(0, Relaxed),
        tris_saved,
        total_tris,
        inspected: COUNTS.inspected.swap(0, Relaxed),
        odd: COUNTS.odd.swap(0, Relaxed),
        bad_bounds: COUNTS.bad_bounds.swap(0, Relaxed),
    })
}

unsafe fn restore_groups(base: usize, old: [usize; 3], count: usize) {
    let wrappers: [Draw; 3] = [distances::<0>, distances::<1>, distances::<2>];
    for j in (0..count).rev() {
        // SAFETY: restoring a vtable slot we just patched while the image is still idle.
        let _ = unsafe { xiaohu_native_loader::patch(base + SLOTS[j], &(wrappers[j] as usize).to_le_bytes(), &old[j].to_le_bytes()) };
    }
}

unsafe fn install_groups(base: usize) -> Result<[usize; 3], String> {
    let wrappers: [Draw; 3] = [distances::<0>, distances::<1>, distances::<2>];
    // SAFETY: reading the three drawable vtable slots while the retail image is idle.
    let old = SLOTS.map(|rva| unsafe { ((base + rva) as *const usize).read() });
    if old != [base + DRAW, base + DRAW, base + DRAW_ALT] {
        return Err("group model distance slots are not the code expected".to_owned());
    }
    for (i, &addr) in old.iter().enumerate() {
        DRAWS[i].store(addr, Release);
    }
    for (i, rva) in SLOTS.into_iter().enumerate() {
        let new = (wrappers[i] as usize).to_le_bytes();
        // SAFETY: verified idle image; restoring any already-patched slots on failure.
        if let Err(why) = unsafe { super::change(base, rva, &old[i].to_le_bytes(), &new, "group model distances") } {
            // SAFETY: undoing slots `0..i` we just patched above.
            unsafe { restore_groups(base, old, i) };
            return Err(why);
        }
    }
    Ok(old)
}

/// # Safety
/// Verified retail image for [`crate::title::BUILD`] mapped at `base`, settings loaded, and no title thread running yet.
pub(super) unsafe fn install(base: usize) {
    if !MODELS_BY_PIXELS.wanted() {
        return;
    }
    if let Some(other) = conflicting(|name| std::env::var(name).ok()) {
        MODELS_BY_PIXELS.is_not(&format!("{other} is on"));
        return;
    }
    // SAFETY: checking all 44 entry bytes of the scalar selector in the mapped idle retail image.
    let matches_scalar = unsafe { std::slice::from_raw_parts((base + SCALAR) as *const u8, SCALAR_ENTRY.len()) == SCALAR_ENTRY };
    if !matches_scalar {
        MODELS_BY_PIXELS.is_not(&format!("+{SCALAR:#x} is not the code expected"));
        return;
    }
    let tiny = crate::settings::optimised::tiny_plan();
    let area = parse_area_with(std::env::var(AREA_SWITCH).ok().as_deref(), tiny.map_or(AREA_DEFAULT, |p| p.pixel_area));
    let max_px = parse_max_px(std::env::var(MAX_PX_SWITCH).ok().as_deref(), tiny.map_or(0.0, |p| p.max_px));
    let out = crate::settings::output();
    let out_lines = out.map_or(0, |(_, h)| h);
    let lines = drawn_lines(out, crate::render::upscaler::drawn_part()).unwrap_or(0);
    // SAFETY: reading aligned world draw-distance scale in mapped idle retail image.
    let world_scale = clamp_world_scale(unsafe { read_f32_global(base, WORLD_SCALE) });
    BASE.store(base, Release);
    AREA.store(area.to_bits(), Release);
    MAX_PX.store(max_px.to_bits(), Release);
    OUT_LINES.store(out_lines, Relaxed);
    LAST_EPOCH_OUT.store(out_lines, Relaxed);
    LAST_LINES.store(lines, Relaxed);
    SNAPSHOT.store(pack_snapshot(1, lines.min(u32::from(u16::MAX)) as u16, world_scale), Release);
    let _ = crate::script_watch::cutscene_plays();
    // SAFETY: caller guarantees verified idle image.
    let old_slots = match unsafe { install_groups(base) } {
        Ok(old) => old,
        Err(why) => {
            MODELS_BY_PIXELS.is_not(&why);
            return;
        }
    };
    // SAFETY: first 6 bytes of `+0xB0760` are three whole pushes with nothing RIP-relative, just compared above.
    let placed = unsafe { xiaohu_native_loader::detour(base + SCALAR, &SCALAR_ENTRY[..SCALAR_MOVE], &[], selector as *const () as usize, &SCALAR_ORIGINAL) };
    if let Err(why) = placed {
        // SAFETY: detour failed while idle; roll back all three group slots so nothing remains half-hooked.
        unsafe { restore_groups(base, old_slots, SLOTS.len()) };
        MODELS_BY_PIXELS.is_not(&format!("+{SCALAR:#x}: {why}"));
        return;
    }
    if max_px > 0.0 {
        MODELS_BY_PIXELS.is_there(&format!(
            "models under {max_px:.0} display px take their next level sooner once triangles shrink below {area:.2} drawn px ({MAX_PX_SWITCH})"
        ));
    } else {
        MODELS_BY_PIXELS.is_there(&format!("models take their next level sooner once triangles shrink below {area:.2} drawn px"));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn dense_prop_simplifies_sooner_and_fewer_lines_pull_it_nearer() {
        let ends = [100.0, 200.0, 0.0, 0.0];
        let tris = [2000, 400, 0, 0];
        let at_832 = compute_ends(1.0, ends, tris, 1, 832, 1.0, 1.0).unwrap();
        assert!((at_832[0] - 50.0).abs() < 0.1, "expected ~50 m at 832 lines, got {}", at_832[0]);
        assert_eq!(at_832[1], 200.0);

        let at_626 = compute_ends(1.0, ends, tris, 1, 626, 1.0, 1.0).unwrap();
        assert!(at_626[0] < at_832[0] && (at_626[0] - 37.62).abs() < 0.1, "got {}", at_626[0]);
        assert_eq!(at_626[1], 200.0);

        // World scale divides the unscaled end so `world_scale * end_new` hits the same metres.
        let half_world = compute_ends(1.0, [120.0, 240.0, 0.0, 0.0], tris, 1, 832, 0.5, 1.0).unwrap();
        assert!((half_world[0] * 0.5 - 50.0).abs() < 0.1, "got {}", half_world[0]);
        assert_eq!(compute_ends(1.0, ends, tris, 1, 832, f32::NAN, 1.0).unwrap(), at_832);
        assert_eq!(clamp_world_scale(0.05), 0.25);
        assert_eq!(clamp_world_scale(10.0), 4.0);
        assert_eq!(clamp_world_scale(f32::NAN), 1.0);
        assert_eq!(clamp_world_scale(0.0), 1.0);
    }

    #[test]
    fn size_guard_keeps_near_and_middle_trees_and_buildings_at_full_distance() {
        // 10 m tall palm/tree (radius 5 m, 35k -> 6k tris, console LOD0 ends at 75 m):
        // without size guard at 1440p DLSS Q (960 drawn lines) and area 1.5 it would drop to ~56 m;
        // with max_px = 48 display px its floor is ~322 m (1440p) / ~483 m (4K), so it stays at 75 m.
        let palm_ends = [75.0, 150.0, 0.0, 0.0];
        let palm_tris = [35_000, 6_000, 0, 0];
        let unguarded = compute_ends_guarded(5.0, palm_ends, palm_tris, 1, 960, 1.0, 1.5, 1440, 0.0).unwrap();
        assert!(unguarded[0] < 60.0, "expected unguarded drop, got {}", unguarded[0]);
        assert_eq!(compute_ends_guarded(5.0, palm_ends, palm_tris, 1, 960, 1.0, 1.5, 1440, 48.0), Some(palm_ends));
        assert_eq!(compute_ends_guarded(5.0, palm_ends, palm_tris, 1, 1440, 1.0, 1.5, 2160, 48.0), Some(palm_ends));

        // 18 m building facade (radius 9 m, 80k -> 15k tris, console LOD0 ends at 90 m): untouched at 1440p and 4K.
        let front_ends = [90.0, 180.0, 0.0, 0.0];
        let front_tris = [80_000, 15_000, 0, 0];
        assert_eq!(compute_ends_guarded(9.0, front_ends, front_tris, 1, 960, 1.0, 1.5, 1440, 48.0), Some(front_ends));
        assert_eq!(compute_ends_guarded(9.0, front_ends, front_tris, 1, 1440, 1.0, 1.5, 2160, 48.0), Some(front_ends));

        // 0.8 m street prop (radius 0.4 m, 3k -> 400 tris, console LOD0 ends at 70 m):
        // simplifies smoothly once under 48 display px (~25.7 m at 1440p, ~38.6 m at 4K).
        let prop_ends = [70.0, 140.0, 0.0, 0.0];
        let prop_tris = [3_000, 400, 0, 0];
        let p1440 = compute_ends_guarded(0.4, prop_ends, prop_tris, 1, 960, 1.0, 1.5, 1440, 48.0).unwrap();
        let p4k = compute_ends_guarded(0.4, prop_ends, prop_tris, 1, 1440, 1.0, 1.5, 2160, 48.0).unwrap();
        assert!((p1440[0] - 25.73).abs() < 0.2, "expected ~25.7 m at 1440p, got {}", p1440[0]);
        assert!((p4k[0] - 38.60).abs() < 0.2, "expected ~38.6 m at 4K, got {}", p4k[0]);
        assert_eq!(p1440[1], 140.0);
        assert_eq!(p4k[1], 140.0);
    }

    #[test]
    fn plain_model_stays_unchanged() {
        let ends = [100.0, 200.0, 0.0, 0.0];
        let tris = [200, 50, 0, 0];
        assert_eq!(compute_ends(1.0, ends, tris, 1, 832, 1.0, 1.0), Some(ends));
    }

    #[test]
    fn floors_and_strict_rising_order_are_kept() {
        // Next-level coarseness guard (NEXT_AREA = 16 px) holds level 0 well past sharp = 50 m.
        let coarse_next = compute_ends(1.0, [120.0, 240.0, 0.0, 0.0], [2000, 40, 0, 0], 1, 832, 1.0, 1.0).unwrap();
        assert!((coarse_next[0] - 88.39).abs() < 0.2, "got {}", coarse_next[0]);

        // Near floor: 3 * radius + 2 = 32 m.
        let near = compute_ends(10.0, [60.0, 120.0, 0.0, 0.0], [500_000, 100_000, 0, 0], 1, 832, 1.0, 1.0).unwrap();
        assert_eq!(near[0], 32.0);

        // 0.35 share floor: 0.35 * 100 = 35 m.
        let share = compute_ends(1.0, [100.0, 200.0, 0.0, 0.0], [20_000, 4_000, 0, 0], 1, 832, 1.0, 1.0).unwrap();
        assert_eq!(share[0], 35.0);

        // Two levels both hitting the same near floor keep at least `MIN_SHARE` of stock's band width (no 1-ULP pop).
        let ordered = compute_ends(10.0, [60.0, 80.0, 200.0, 0.0], [800_000, 600_000, 200_000, 0], 2, 832, 1.0, 1.0).unwrap();
        assert_eq!(ordered[0], 32.0);
        assert!((ordered[1] - 39.0).abs() < 1e-4, "expected ~39.0, got {}", ordered[1]);
        assert!(ordered[0] < ordered[1] && ordered[1] < ordered[2]);
        assert!(ordered[1] <= 80.0 && ordered[2] == 200.0);

        // `last > 3` is clamped to 3; level 3 stays untouched.
        let clamped = compute_ends(1.0, [100.0, 200.0, 300.0, 400.0], [4000, 1000, 300, 50], 5, 832, 1.0, 1.0).unwrap();
        assert!(clamped[0] < clamped[1] && clamped[1] < clamped[2] && clamped[2] < clamped[3]);
        assert_eq!(clamped[3], 400.0);

        // Group outputs scaled by cached ratios keep at least `MIN_SHARE` of each step, a real fade width, and untouched `last`.
        let ratios = [encode_ratio(ordered[0], 60.0), encode_ratio(ordered[1], 80.0), RATIO_ONE];
        let scaled = apply_ratios([90.0, 120.0, 300.0, 0.0], ratios, 2, 1.0).unwrap();
        assert!(scaled[0] < scaled[1] && scaled[1] < scaled[2] && scaled[2] == 300.0);
        assert!((scaled[0] - 48.0).abs() < 0.05, "got {}", scaled[0]);
        assert!(scaled[1] - scaled[0] >= (120.0 - 90.0) * MIN_SHARE - 1e-3, "got {:?}", scaled);
        let mut fades = [10.0, 10.0, 20.0, -1.0];
        clamp_fades(&scaled, &mut fades, 2);
        assert!(fades[1] >= 5.2, "level 1 fade must not collapse, got {}", fades[1]);
    }

    #[test]
    fn bounds_check_tests_every_condition() {
        // Cube [-1, 1]^3 has diagonal 2*sqrt(3), so half = sqrt(3) (~1.732) and box middle = [0, 0, 0].
        let min = [-1.0f32; 3];
        let max = [1.0f32; 3];
        let half = 3.0f32.sqrt();
        assert!(bounds_fit([0.0; 3], half, min, max));

        // Non-finite radius, center, min, or max.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(!bounds_fit([0.0; 3], bad, min, max));
            assert!(!bounds_fit([bad, 0.0, 0.0], half, min, max));
            assert!(!bounds_fit([0.0; 3], half, [bad, -1.0, -1.0], max));
            assert!(!bounds_fit([0.0; 3], half, min, [1.0, bad, 1.0]));
        }

        // Inverted box (`min > max`) on any axis.
        assert!(!bounds_fit([0.0; 3], half, [2.0, -1.0, -1.0], max));
        assert!(!bounds_fit([0.0; 3], half, [-1.0, 2.0, -1.0], max));
        assert!(!bounds_fit([0.0; 3], half, [-1.0, -1.0, 2.0], max));

        // Zero-size box (`half == 0`).
        assert!(!bounds_fit([0.0; 3], 1.0, [0.0; 3], [0.0; 3]));

        // Radius ratio bounds: `0.25 * half <= radius <= 1.5 * half`.
        assert!(!bounds_fit([0.0; 3], 0.0, min, max));
        assert!(!bounds_fit([0.0; 3], -half, min, max));
        assert!(!bounds_fit([0.0; 3], 0.24 * half, min, max));
        assert!(bounds_fit([0.0; 3], 0.25 * half, min, max));
        assert!(bounds_fit([0.0; 3], 1.5 * half, min, max));
        assert!(!bounds_fit([0.0; 3], 1.51 * half, min, max));

        // Center distance from box middle must be `<= radius`.
        assert!(bounds_fit([half * 0.99, 0.0, 0.0], half, min, max));
        assert!(!bounds_fit([half * 1.01, 0.0, 0.0], half, min, max));
    }

    #[test]
    fn group_fades_are_clamped_to_half_the_new_step() {
        let ends = [20.0, 30.0, 100.0, 250.0];
        // Level 0 step = 20 (max fade 10), level 1 step = 10 (max fade 5), level 2 == last (untouched).
        let mut fades = [15.0, 8.0, 20.0, -1.0];
        clamp_fades(&ends, &mut fades, 2);
        assert_eq!(fades, [10.0, 5.0, 20.0, -1.0]);

        // Smaller positive fades, zero, and negative fades stay unchanged.
        let mut keep = [3.0, 0.0, -1.0, 40.0];
        clamp_fades(&ends, &mut keep, 3);
        assert_eq!(keep, [3.0, 0.0, -1.0, 40.0]);

        // `last > 3` clamps to 3 (level 2 step = 70 -> max fade 35; level 3 untouched).
        let mut wide = [12.0, 6.0, 50.0, 99.0];
        clamp_fades(&ends, &mut wide, 5);
        assert_eq!(wide, [10.0, 5.0, 35.0, 99.0]);
    }

    #[test]
    fn every_odd_case_leaves_the_model_unchanged() {
        let ok_ends = [50.0, 100.0, 200.0, 0.0];
        let ok_tris = [2000, 500, 100, 0];
        for bad_r in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -2.0] {
            assert_eq!(compute_ends(bad_r, ok_ends, ok_tris, 2, 832, 1.0, 1.0), None);
        }
        for bad_end in [f32::NAN, f32::INFINITY, 0.0, -10.0] {
            assert_eq!(compute_ends(1.0, [bad_end, 100.0, 200.0, 0.0], ok_tris, 2, 832, 1.0, 1.0), None);
            assert_eq!(compute_ends(1.0, [50.0, bad_end, 200.0, 0.0], ok_tris, 2, 832, 1.0, 1.0), None);
        }
        assert_eq!(compute_ends(1.0, [50.0, 50.0, 200.0, 0.0], ok_tris, 2, 832, 1.0, 1.0), None);
        assert_eq!(compute_ends(1.0, [80.0, 50.0, 200.0, 0.0], ok_tris, 2, 832, 1.0, 1.0), None);
        assert_eq!(compute_ends(1.0, ok_ends, [0, 500, 100, 0], 2, 832, 1.0, 1.0), None);
        assert_eq!(compute_ends(1.0, ok_ends, [2000, 0, 100, 0], 2, 832, 1.0, 1.0), None);
        assert_eq!(compute_ends(1.0, ok_ends, [500, 500, 100, 0], 2, 832, 1.0, 1.0), None);
        assert_eq!(compute_ends(1.0, ok_ends, [500, 900, 100, 0], 2, 832, 1.0, 1.0), None);
        assert_eq!(compute_ends(1.0, ok_ends, ok_tris, 0, 832, 1.0, 1.0), None);
        assert_eq!(compute_ends(1.0, ok_ends, ok_tris, 2, 0, 1.0, 1.0), None);
    }

    /// Helpers building synthetic memory laid out at the exact title offsets.
    struct FakePart {
        index_buf: Option<[u8; 0x10]>,
        part_bytes: [u8; 0x48],
    }

    impl FakePart {
        fn with_tris(tris: Option<u32>, high_bits: u32) -> Box<Self> {
            let mut f = Box::new(Self { index_buf: tris.map(|_| [0u8; 0x10]), part_bytes: [0u8; 0x48] });
            if let Some(tris) = tris {
                let raw = (tris & TRI_MASK) | (high_bits & !TRI_MASK);
                let buf = f.index_buf.as_mut().unwrap();
                buf[OFF_INDEX_TRIS..OFF_INDEX_TRIS + 4].copy_from_slice(&raw.to_le_bytes());
                let idx_ptr = buf.as_ptr() as usize;
                f.part_bytes[OFF_PART_INDEX..OFF_PART_INDEX + 8].copy_from_slice(&idx_ptr.to_le_bytes());
            }
            f
        }

        fn ptr(&self) -> Ptr {
            self.part_bytes.as_ptr()
        }
    }

    struct FakeSubmesh {
        _parts: Vec<Box<FakePart>>,
        part_ptrs: Vec<Ptr>,
        bytes: [u8; 0x40],
    }

    impl FakeSubmesh {
        fn new(parts: Vec<Box<FakePart>>, count_override: Option<u16>) -> Box<Self> {
            let part_ptrs: Vec<Ptr> = parts.iter().map(|p| p.ptr()).collect();
            let count = count_override.unwrap_or(part_ptrs.len() as u16);
            let mut f = Box::new(Self { _parts: parts, part_ptrs, bytes: [0u8; 0x40] });
            let arr_ptr = f.part_ptrs.as_ptr() as usize;
            f.bytes[OFF_MESH_PARTS..OFF_MESH_PARTS + 8].copy_from_slice(&arr_ptr.to_le_bytes());
            f.bytes[OFF_MESH_PART_COUNT..OFF_MESH_PART_COUNT + 2].copy_from_slice(&count.to_le_bytes());
            f
        }

        fn ptr(&self) -> Ptr {
            self.bytes.as_ptr()
        }
    }

    struct FakeLevel {
        _meshes: Vec<Box<FakeSubmesh>>,
        mesh_ptrs: Vec<Ptr>,
        bytes: [u8; 0x10],
    }

    impl FakeLevel {
        fn new(meshes: Vec<Box<FakeSubmesh>>, count_override: Option<u16>) -> Box<Self> {
            let mesh_ptrs: Vec<Ptr> = meshes.iter().map(|m| m.ptr()).collect();
            let count = count_override.unwrap_or(mesh_ptrs.len() as u16);
            let mut f = Box::new(Self { _meshes: meshes, mesh_ptrs, bytes: [0u8; 0x10] });
            let arr_ptr = f.mesh_ptrs.as_ptr() as usize;
            f.bytes[OFF_LEVEL_MESHES..OFF_LEVEL_MESHES + 8].copy_from_slice(&arr_ptr.to_le_bytes());
            f.bytes[OFF_LEVEL_COUNT..OFF_LEVEL_COUNT + 2].copy_from_slice(&count.to_le_bytes());
            f
        }

        fn ptr(&self) -> usize {
            self.bytes.as_ptr() as usize
        }
    }

    fn single_level(tris: u32) -> Box<FakeLevel> {
        FakeLevel::new(vec![FakeSubmesh::new(vec![FakePart::with_tris(Some(tris), 0xA500_0000)], None)], None)
    }

    fn write_vec3(buf: &mut [u8; MODEL_SIZE], offset: usize, v: [f32; 3]) {
        for (i, c) in v.into_iter().enumerate() {
            buf[offset + 4 * i..offset + 4 * (i + 1)].copy_from_slice(&c.to_le_bytes());
        }
    }

    fn make_model(radius: f32, levels: [usize; 4], ends: [f32; 4]) -> ModelCopy {
        let mut model = ModelCopy([0x5Au8; MODEL_SIZE]);
        let half_side = radius / 3.0f32.sqrt();
        write_vec3(&mut model.0, OFF_CENTER, [0.0; 3]);
        model.0[OFF_RADIUS..OFF_RADIUS + 4].copy_from_slice(&radius.to_le_bytes());
        write_vec3(&mut model.0, OFF_BOX_MIN, [-half_side; 3]);
        write_vec3(&mut model.0, OFF_BOX_MAX, [half_side; 3]);
        for (i, ptr) in levels.into_iter().enumerate() {
            model.0[OFF_LEVELS + 8 * i..OFF_LEVELS + 8 * (i + 1)].copy_from_slice(&ptr.to_le_bytes());
        }
        for (i, end) in ends.into_iter().enumerate() {
            model.0[OFF_ENDS + 4 * i..OFF_ENDS + 4 * (i + 1)].copy_from_slice(&end.to_le_bytes());
        }
        model
    }

    #[test]
    fn walk_reads_made_up_model_memory_and_rejects_null_and_too_many() {
        // Two submeshes, one with a null index-data part and upper flag bits set at +0x0A.
        let lvl0 = FakeLevel::new(
            vec![
                FakeSubmesh::new(vec![FakePart::with_tris(Some(1200), 0xFF80_0000), FakePart::with_tris(None, 0)], None),
                FakeSubmesh::new(vec![FakePart::with_tris(Some(800), 0x8000_0000)], None),
            ],
            None,
        );
        let lvl1 = single_level(400);
        let lvl2 = single_level(100);
        let lvl3 = single_level(20);
        // SAFETY: synthetic memory laid out at exact title offsets lives for the whole test.
        assert_eq!(unsafe { walk_model([lvl0.ptr(), lvl1.ptr(), 0, 0], 1) }, Some([2000, 400, 0, 0]));
        // `last > 3` clamps to 3 and requires all four levels `0..=3`.
        // SAFETY: as above.
        assert_eq!(unsafe { walk_model([lvl0.ptr(), lvl1.ptr(), lvl2.ptr(), lvl3.ptr()], 5) }, Some([2000, 400, 100, 20]));

        // Any missing level from `0..=last` (including `last` itself) is rejected, as is `last == 0`.
        // SAFETY: as above.
        assert_eq!(unsafe { walk_model([0, lvl1.ptr(), 0, 0], 1) }, None);
        // SAFETY: as above.
        assert_eq!(unsafe { walk_model([lvl0.ptr(), 0, 0, 0], 1) }, None);
        // SAFETY: as above.
        assert_eq!(unsafe { walk_model([lvl0.ptr(), lvl1.ptr(), lvl2.ptr(), 0], 3) }, None);
        // SAFETY: as above.
        assert_eq!(unsafe { walk_model([lvl0.ptr(), lvl1.ptr(), 0, 0], 0) }, None);

        // All-null index data yields 0 triangles -> rejected.
        let empty = FakeLevel::new(vec![FakeSubmesh::new(vec![FakePart::with_tris(None, 0)], None)], None);
        // SAFETY: as above.
        assert_eq!(unsafe { walk_level(empty.ptr() as Ptr) }, None);

        // 64 meshes / 64 parts are accepted; 65 are rejected.
        let parts_64: Vec<_> = (0..64).map(|_| FakePart::with_tris(Some(10), 0)).collect();
        let ok_parts = FakeLevel::new(vec![FakeSubmesh::new(parts_64, None)], None);
        // SAFETY: as above.
        assert_eq!(unsafe { walk_level(ok_parts.ptr() as Ptr) }, Some(640));

        let too_many_parts = FakeLevel::new(vec![FakeSubmesh::new(vec![FakePart::with_tris(Some(10), 0)], Some(65))], None);
        // SAFETY: as above.
        assert_eq!(unsafe { walk_level(too_many_parts.ptr() as Ptr) }, None);

        let meshes_64: Vec<_> = (0..64).map(|_| FakeSubmesh::new(vec![FakePart::with_tris(Some(5), 0)], None)).collect();
        let ok_meshes = FakeLevel::new(meshes_64, None);
        // SAFETY: as above.
        assert_eq!(unsafe { walk_level(ok_meshes.ptr() as Ptr) }, Some(320));

        let too_many_meshes = FakeLevel::new(vec![FakeSubmesh::new(vec![FakePart::with_tris(Some(5), 0)], None)], Some(65));
        // SAFETY: as above.
        assert_eq!(unsafe { walk_level(too_many_meshes.ptr() as Ptr) }, None);
    }

    #[test]
    fn cache_packs_ratios_and_epoch_invalidates_old_entries() {
        let packed = pack_word(0xBEEF, [1, 32768, RATIO_ONE]);
        assert_eq!(unpack_word(packed, 0xBEEF), Some([1, 32768, RATIO_ONE]));
        assert_eq!(unpack_word(packed, 0xCAFE), None);
        assert_eq!(unpack_word(0, 0), None);
        assert_eq!(unpack_word(0, 1), None);

        // Triangle delta encoding is exact up to 4095 and close for large meshes.
        for n in [0, 1, 1600, 4095, 4096, 100_000] {
            assert_eq!(decode_tris(encode_tris(n)), u64::from(n), "{n}");
        }
        assert!(decode_tris(encode_tris(u32::MAX)) > 100_000_000);

        let cache = Cache::<64>::new();
        let levels = [0x10_0000, 0x20_0000, 0, 0];
        let ends = [100.0, 200.0, 0.0, 0.0];
        let (slot1, tag1) = cache.key(0x50_0000, levels, ends, 1.0, 1, 1);
        assert_eq!(cache.get_ratios(slot1, tag1), None);
        cache.put_ratios(slot1, tag1, [32768, RATIO_ONE, RATIO_ONE]);
        assert_eq!(cache.get_ratios(slot1, tag1), Some([32768, RATIO_ONE, RATIO_ONE]));

        // Advancing epoch turns the cached entry into a miss.
        let mut misses = 0;
        for epoch in 2..=10 {
            let (slot_e, tag_e) = cache.key(0x50_0000, levels, ends, 1.0, 1, epoch);
            if cache.get_ratios(slot_e, tag_e).is_none() {
                misses += 1;
            }
        }
        assert_eq!(misses, 9);

        // Any change in drawn lines, world scale, or area bumps the epoch.
        let base = (832u16, 1.0f32.to_bits(), 1.0f32.to_bits());
        assert_eq!(next_epoch(1, base, base), 1);
        assert_eq!(next_epoch(1, base, (626, base.1, base.2)), 2);
        assert_eq!(next_epoch(1, base, (base.0, 0.7f32.to_bits(), base.2)), 2);
        assert_eq!(next_epoch(1, base, (base.0, base.1, 2.0f32.to_bits())), 2);
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Recorded {
        mesh_ptr: usize,
        mesh_bytes: [u8; MODEL_SIZE],
        flags: u32,
        shift: u32,
        last: u32,
        distance: f32,
        forced: u32,
        lock: u8,
        k: f32,
    }

    thread_local! {
        static RECORDED: RefCell<Option<Recorded>> = const { RefCell::new(None) };
    }

    #[allow(clippy::too_many_arguments)]
    unsafe extern "win64" fn stand_in_selector(
        index: *mut u32,
        fade: *mut i32,
        mesh: Ptr,
        flags: u32,
        shift: u32,
        last: u32,
        distance: f32,
        forced: u32,
        lock: u8,
        k: f32,
    ) {
        let mut bytes = [0u8; MODEL_SIZE];
        // SAFETY: test passes a valid 0x80-byte model/stack copy, or an unmapped pointer on fixed-LOD calls (which stock never reads).
        unsafe {
            if plausible(mesh) {
                std::ptr::copy_nonoverlapping(mesh, bytes.as_mut_ptr(), MODEL_SIZE);
            }
            index.write(1);
            fade.write(-1);
        }
        RECORDED.with(|slot| {
            *slot.borrow_mut() = Some(Recorded { mesh_ptr: mesh as usize, mesh_bytes: bytes, flags, shift, last, distance, forced, lock, k });
        });
    }

    #[test]
    fn selector_hands_copy_with_new_ends_without_writing_title_model() {
        let lvl0 = single_level(2000);
        let lvl1 = single_level(400);
        let model = make_model(1.0, [lvl0.ptr(), lvl1.ptr(), 0, 0], [100.0, 200.0, 0.0, 0.0]);
        let snapshot_before = model.0;
        let cache = Cache::<64>::new();
        let counts = Counts::new();
        let view = View { lines: 832, out_lines: 0, world_scale: 1.0, area: 1.0, max_px: 0.0, blend: 1.0, epoch: 1 };
        let (mut index, mut fade) = (0u32, 0i32);

        // Active on a dense prop at 70 m: stock chooses level 0 (< 100 m), ours chooses level 1 (> ~50 m).
        // SAFETY: all pointers live on the stack/heap for this call; `stand_in_selector` matches `Scalar`.
        unsafe {
            select_with(stand_in_selector, &cache, &counts, true, view, Some(1.0), &mut index, &mut fade, model.0.as_ptr(), 7, 0, 1, 70.0, 0, 0, 1.0);
        }
        assert_eq!(model.0, snapshot_before, "title model must never be written");
        let got = RECORDED.with(|slot| slot.borrow_mut().take()).unwrap();
        assert_ne!(got.mesh_ptr, model.0.as_ptr() as usize, "must hand a stack copy, not the title's model");
        assert_eq!(&got.mesh_bytes[..OFF_ENDS], &snapshot_before[..OFF_ENDS]);
        let passed_ends: [f32; 4] = std::array::from_fn(|i| f32::from_le_bytes(got.mesh_bytes[OFF_ENDS + 4 * i..OFF_ENDS + 4 * (i + 1)].try_into().unwrap()));
        assert!((passed_ends[0] - 50.0).abs() < 0.1, "got {}", passed_ends[0]);
        assert_eq!(passed_ends[1], 200.0);
        assert_eq!((got.flags, got.shift, got.last, got.distance, got.forced, got.lock, got.k), (7, 0, 1, 70.0, 0, 0, 1.0));
        assert_eq!(counts.asked.load(Relaxed), 1);
        assert_eq!(counts.inspected.load(Relaxed), 1);
        assert_eq!(counts.simpler.load(Relaxed), 1);
        assert_eq!(counts.tris_saved.load(Relaxed), 1600);
        assert_eq!(counts.bad_bounds.load(Relaxed), 0);

        // Held off (or cutscene): original gets the title's model pointer directly.
        // SAFETY: as above.
        unsafe {
            select_with(stand_in_selector, &cache, &counts, false, view, Some(1.0), &mut index, &mut fade, model.0.as_ptr(), 7, 0, 1, 70.0, 0, 0, 1.0);
        }
        let held = RECORDED.with(|slot| slot.borrow_mut().take()).unwrap();
        assert_eq!(held.mesh_ptr, model.0.as_ptr() as usize);
        assert_eq!(model.0, snapshot_before);

        // Plain model with nothing to change: original also gets the title's model pointer directly.
        let plain0 = single_level(200);
        let plain1 = single_level(50);
        let plain = make_model(1.0, [plain0.ptr(), plain1.ptr(), 0, 0], [100.0, 200.0, 0.0, 0.0]);
        // SAFETY: as above.
        unsafe {
            select_with(stand_in_selector, &cache, &counts, true, view, Some(1.0), &mut index, &mut fade, plain.0.as_ptr(), 7, 0, 1, 70.0, 0, 0, 1.0);
        }
        let unchanged = RECORDED.with(|slot| slot.borrow_mut().take()).unwrap();
        assert_eq!(unchanged.mesh_ptr, plain.0.as_ptr() as usize);

        // Model whose radius does not fit its box is left untouched and counted in `bad_bounds`.
        let mut bad_box = make_model(1.0, [lvl0.ptr(), lvl1.ptr(), 0, 0], [100.0, 200.0, 0.0, 0.0]);
        write_vec3(&mut bad_box.0, OFF_BOX_MAX, [100.0; 3]);
        // SAFETY: as above.
        unsafe {
            select_with(stand_in_selector, &cache, &counts, true, view, Some(1.0), &mut index, &mut fade, bad_box.0.as_ptr(), 7, 0, 1, 70.0, 0, 0, 1.0);
        }
        let rejected = RECORDED.with(|slot| slot.borrow_mut().take()).unwrap();
        assert_eq!(rejected.mesh_ptr, bad_box.0.as_ptr() as usize);
        assert_eq!(counts.bad_bounds.load(Relaxed), 1);
        assert_eq!(counts.odd.load(Relaxed), 0);
    }

    #[test]
    fn fixed_locked_single_level_and_accounting_match_selector() {
        let lvl0 = single_level(2000);
        let lvl1 = single_level(400);
        let lvl2 = single_level(100);
        let model = make_model(1.0, [lvl0.ptr(), lvl1.ptr(), lvl2.ptr(), 0], [100.0, 200.0, 400.0, 0.0]);
        let cache = Cache::<64>::new();
        let counts = Counts::new();
        let view = View { lines: 832, out_lines: 0, world_scale: 1.0, area: 1.0, max_px: 0.0, blend: 1.0, epoch: 1 };
        let (mut index, mut fade) = (0u32, 0i32);

        // Fixed-LOD (`bits` in `4..=6`, including wrapped `shift == 32`) forwards without touching `mesh` or counters.
        for (flags, shift, ptr) in [(4, 0, std::ptr::null()), (5, 0, 0x1234 as Ptr), (6, 32, model.0.as_ptr())] {
            // SAFETY: fixed-LOD early-out forwards directly to `stand_in_selector`, which skips reading non-plausible pointers.
            unsafe {
                select_with(stand_in_selector, &cache, &counts, true, view, Some(1.0), &mut index, &mut fade, ptr, flags, shift, 2, 70.0, 0, 0, 1.0);
            }
            let got = RECORDED.with(|slot| slot.borrow_mut().take()).unwrap();
            assert_eq!(got.mesh_ptr, ptr as usize);
        }
        // Locked `bits == 7 && lock != 0` forwards without copying or bumping counters.
        // SAFETY: valid model on stack.
        unsafe {
            select_with(stand_in_selector, &cache, &counts, true, view, Some(1.0), &mut index, &mut fade, model.0.as_ptr(), 7, 0, 2, 70.0, 1, 1, 1.0);
        }
        assert_eq!(RECORDED.with(|slot| slot.borrow_mut().take()).unwrap().mesh_ptr, model.0.as_ptr() as usize);
        // Single-level model (`[mesh+0x58] == 0`) forwards before `asked` / `inspected` / `odd`.
        let one_lvl = make_model(1.0, [lvl0.ptr(), 0, 0, 0], [100.0, 200.0, 0.0, 0.0]);
        // SAFETY: valid model on stack.
        unsafe {
            select_with(stand_in_selector, &cache, &counts, true, view, Some(1.0), &mut index, &mut fade, one_lvl.0.as_ptr(), 7, 0, 1, 70.0, 0, 0, 1.0);
        }
        assert_eq!(RECORDED.with(|slot| slot.borrow_mut().take()).unwrap().mesh_ptr, one_lvl.0.as_ptr() as usize);
        assert_eq!((counts.asked.load(Relaxed), counts.inspected.load(Relaxed), counts.odd.load(Relaxed)), (0, 0, 0));

        // `bits < 4` runs the distance loop and ignores `forced`/`lock`, so simplifications are counted.
        // SAFETY: valid model on stack.
        unsafe {
            select_with(stand_in_selector, &cache, &counts, true, view, Some(1.0), &mut index, &mut fade, model.0.as_ptr(), 2, 0, 2, 70.0, 2, 1, 1.0);
        }
        assert_ne!(RECORDED.with(|slot| slot.borrow_mut().take()).unwrap().mesh_ptr, model.0.as_ptr() as usize);
        assert_eq!((counts.asked.load(Relaxed), counts.simpler.load(Relaxed), counts.tris_saved.load(Relaxed)), (1, 1, 1600));

        // `bits == 7, lock == 0` with `forced > last_idx` clamps `min_lvl` to `last_idx` (no false simplification).
        // SAFETY: valid model on stack.
        unsafe {
            select_with(stand_in_selector, &cache, &counts, true, view, Some(1.0), &mut index, &mut fade, model.0.as_ptr(), 7, 0, 1, 70.0, 3, 0, 1.0);
        }
        assert_eq!((counts.asked.load(Relaxed), counts.simpler.load(Relaxed), counts.tris_saved.load(Relaxed)), (2, 1, 1600));

        // Uncounted frame (`frame_scale = None`) still hands the stack copy without updating counters.
        // SAFETY: valid model on stack.
        unsafe {
            select_with(stand_in_selector, &cache, &counts, true, view, None, &mut index, &mut fade, model.0.as_ptr(), 7, 0, 2, 70.0, 0, 0, 1.0);
        }
        assert_ne!(RECORDED.with(|slot| slot.borrow_mut().take()).unwrap().mesh_ptr, model.0.as_ptr() as usize);
        assert_eq!((counts.asked.load(Relaxed), counts.simpler.load(Relaxed), counts.tris_saved.load(Relaxed)), (2, 1, 1600));

        // Render-thread flags (`TLS+0x12D8 & 0x26 != 0`) select `FRAME_SCALE_RENDER`.
        assert_eq!(frame_scale_rva(None), FRAME_SCALE_UPDATE);
        assert_eq!(frame_scale_rva(Some(0)), FRAME_SCALE_UPDATE);
        assert_eq!(frame_scale_rva(Some(0x01)), FRAME_SCALE_UPDATE);
        for render_bit in [0x02, 0x04, 0x20, 0x26] {
            assert_eq!(frame_scale_rva(Some(render_bit)), FRAME_SCALE_RENDER, "{render_bit:#x}");
        }
    }

    #[test]
    fn post_cutscene_blend_ramps_smoothly_without_pops() {
        let orig = [60.0, 80.0, 200.0, 0.0];
        let target = compute_ends(10.0, orig, [800_000, 600_000, 200_000, 0], 2, 832, 1.0, 1.0).unwrap();
        let ratios = [encode_ratio(target[0], orig[0]), encode_ratio(target[1], orig[1]), RATIO_ONE];

        let mut blend = eased_blend(1.0, true);
        assert_eq!(blend, 0.0);
        let mut prev = apply_ratios(orig, ratios, 2, blend).unwrap();
        assert_eq!(prev, orig);

        let mut frames = 0;
        while blend < 1.0 {
            blend = eased_blend(blend, false);
            frames += 1;
            let cur = apply_ratios(orig, ratios, 2, blend).unwrap();
            assert!(cur[0] <= prev[0] && cur[1] <= prev[1] && cur[2] == orig[2], "must move monotonically");
            assert!(cur[1] - cur[0] >= (orig[1] - orig[0]) * MIN_SHARE - 1e-3, "band must stay wide: {cur:?}");
            prev = cur;
            assert!(frames <= 128);
        }
        assert_eq!(frames, 128);
        assert_eq!(prev, apply_ratios(orig, ratios, 2, 1.0).unwrap());
    }

    #[test]
    fn conflicts_area_and_log_line() {
        assert_eq!(parse_area(None), 1.0);
        assert_eq!(parse_area(Some(" 0.5 ")), 0.5);
        assert_eq!(parse_area(Some("0.1")), 0.25);
        assert_eq!(parse_area(Some("8")), 4.0);
        assert_eq!(parse_max_px(None, 48.0), 48.0);
        assert_eq!(parse_max_px(Some("0"), 48.0), 0.0);
        assert_eq!(parse_max_px(Some("off"), 48.0), 0.0);
        assert_eq!(parse_max_px(Some("8"), 0.0), 16.0);
        assert_eq!(parse_max_px(Some("999"), 0.0), 240.0);
        assert_eq!(parse_max_px(Some("64"), 0.0), 64.0);
        for bad in ["", "0", "-1", "nan", "abc"] {
            assert_eq!(parse_area(Some(bad)), 1.0, "{bad}");
        }
        assert_eq!(conflicting(|_| None), None);
        assert_eq!(conflicting(|_| Some("0".to_owned())), None);
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_MODEL_DETAIL").then(|| "1.5".to_owned())), Some("XIAOHU_NATIVE_MODEL_DETAIL"));
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_MODEL_DETAIL").then(|| "stock".to_owned())), None);
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_NEAR_BUILDINGS").then(|| "2".to_owned())), Some("XIAOHU_NATIVE_NEAR_BUILDINGS"));
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_NEAR_BUILDINGS").then(|| "1".to_owned())), None);
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_FAR_DETAIL").then(|| "1".to_owned())), Some("XIAOHU_NATIVE_FAR_DETAIL"));
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_FAR_DETAIL").then(|| "stock".to_owned())), Some("XIAOHU_NATIVE_FAR_DETAIL"));
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_LOD_GRADIENT").then(|| "on".to_owned())), Some("XIAOHU_NATIVE_LOD_GRADIENT"));
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_LOD_GRADIENT").then(|| "2".to_owned())), Some("XIAOHU_NATIVE_LOD_GRADIENT"));
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_LOD_GRADIENT").then(|| "off".to_owned())), None);
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_TREE_REACH").then(|| "1.5".to_owned())), Some("XIAOHU_NATIVE_TREE_REACH"));
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_TREE_REACH").then(|| "stock".to_owned())), None);
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_TREE_DISTANCE").then(|| "auto".to_owned())), Some("XIAOHU_NATIVE_TREE_DISTANCE"));
        assert_eq!(conflicting(|n| (n == "XIAOHU_NATIVE_TREE_CHANGE").then(|| "1".to_owned())), Some("XIAOHU_NATIVE_TREE_CHANGE"));

        let empty = Report { frames: 60, lines: 832, area: 1.0, asked: 0, simpler: 0, tris_saved: 0, total_tris: 0, inspected: 0, odd: 0, bad_bounds: 0 };
        assert_eq!(format_line(&empty), None);
        let full = Report {
            frames: 60,
            lines: 832,
            area: 1.0,
            asked: 1000,
            simpler: 250,
            tris_saved: 120_000,
            total_tris: 360_000,
            inspected: 80,
            odd: 3,
            bad_bounds: 4,
        };
        let line = format_line(&full).unwrap();
        assert!(line.contains("1000 level picks, 250 simpler (25.0 %)"), "{line}");
        assert!(line.contains("120000 triangles left out (2000/frame, 360000 since start)"), "{line}");
        assert!(line.contains("80 models looked through (3 odd, left as they are; whose size does not fit their box: 4)"), "{line}");
    }
}
