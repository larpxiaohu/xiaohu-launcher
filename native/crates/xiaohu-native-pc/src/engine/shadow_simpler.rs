// SPDX-License-Identifier: GPL-3.0-or-later
//! Simpler models inside the sun's and lamps' shadow maps while keeping full detail in the main picture (`XIAOHU_NATIVE_SHADOW_SIMPLER=1`; off by itself).
//!
//! Restoring full near-car detail (`car_detail_distance` 100%, `vehicle_hd_count` 2) keeps cars crisp in the main G-buffer, but also feeds finer
//! geometry into the sun's cascade shadow maps (`cascade shadows`, phases 22..=26) and paraboloid lamp shadow maps (phase 21; opt out with
//! `XIAOHU_NATIVE_SHADOW_SIMPLER_LAMPS=0`). This part hooks the retail scalar LOD selector (`+0xB0760`) and scales [`super::car_detail`]'s distance
//! ONLY when the calling recording thread is inside a target shadow phase ([`super::order::phase`]):
//! - Main G-buffer, depth prepass, reflections, and update threads (`phase()` outside 21..=26) pass through completely untouched.
//! - Inside target shadow phases, intermediate LOD ends `0..last` are multiplied by `SHARE` (`XIAOHU_NATIVE_SHADOW_SIMPLER_SHARE`, `0.25..=0.9`,
//!   default `0.5`), floored by `NEAR` metres (`XIAOHU_NATIVE_SHADOW_SIMPLER_NEAR`, `0.0..=20.0`, default `4.0`) so the player's own immediate
//!   shadow stays sharp, while `ends[last]` is never touched so nothing disappears from shadows.
//! - The title's `rmcLodGroup` in memory is never mutated: the selector receives a 16-byte aligned 0x80-byte stack copy with the scaled ends.
//! - Cutscenes pass through untouched, Photo Mode holds the part off (`PHOTO_PARTS`), and `XIAOHU_NATIVE_PC_PARTS=shadow_simpler` toggles it live.
//! - Left unhooked beside `MODELS_BY_PIXELS` or `XIAOHU_NATIVE_LOD_GRADIENT`, which detour `+0xB0760`.

use std::mem::MaybeUninit;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

use super::order;
use super::parts::{MODELS_BY_PIXELS, SHADOW_SIMPLER};

const SHARE_SWITCH: &str = "XIAOHU_NATIVE_SHADOW_SIMPLER_SHARE";
const NEAR_SWITCH: &str = "XIAOHU_NATIVE_SHADOW_SIMPLER_NEAR";
const LAMPS_SWITCH: &str = "XIAOHU_NATIVE_SHADOW_SIMPLER_LAMPS";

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

/// Render-thread per-frame scale slot read by `+0xB0760` (`models_by_pixels.rs`).
const FRAME_SCALE_RENDER: usize = 0x0A15_E1A8;

/// Title `rmcLodGroup` layout (`models_by_pixels.rs`).
const MODEL_SIZE: usize = 0x80;
const OFF_LEVELS: usize = 0x50;
const OFF_ENDS: usize = 0x70;

/// Far sun cascade shadow phases (`cascade shadows 2..3` 25..=26, beyond ~11 m; leaving near cascades 0..1 whole) and paraboloid lamp shadows (21).
const PARABOLOID_PHASE: u32 = 21;
const SUN_FIRST_PHASE: u32 = 25;
const SUN_LAST_PHASE: u32 = 26;

const SHARE_DEFAULT: f32 = 0.5;
const SHARE_MIN: f32 = 0.25;
const SHARE_MAX: f32 = 0.9;
const NEAR_DEFAULT: f32 = 12.0;
const NEAR_MIN: f32 = 0.0;
const NEAR_MAX: f32 = 20.0;
const MIN_BAND_SHARE: f32 = 0.35;

/// Count diagnostic atomics on 1 in `LOOKS` frames so hot selector threads do not contend on shared cache lines.
const LOOKS: u32 = 16;

type Ptr = *const u8;
type Scalar = unsafe extern "win64" fn(*mut u32, *mut i32, Ptr, u32, u32, u32, f32, u32, u8, f32);

/// 16-byte aligned stack copy of the title's 0x80-byte LOD group so aligned SSE/AVX loads inside `+0xB0760` stay safe.
#[repr(C, align(16))]
struct ModelCopy([u8; MODEL_SIZE]);

struct Counts {
    now: AtomicBool,
    frames: AtomicU32,
    sun_calls: AtomicU64,
    lamp_calls: AtomicU64,
    other_calls: AtomicU64,
    simpler: AtomicU64,
    car_shadow: AtomicU64,
    car_scaled: AtomicU64,
    car_other: AtomicU64,
}

impl Counts {
    const fn new() -> Self {
        Self {
            now: AtomicBool::new(true),
            frames: AtomicU32::new(0),
            sun_calls: AtomicU64::new(0),
            lamp_calls: AtomicU64::new(0),
            other_calls: AtomicU64::new(0),
            simpler: AtomicU64::new(0),
            car_shadow: AtomicU64::new(0),
            car_scaled: AtomicU64::new(0),
            car_other: AtomicU64::new(0),
        }
    }
}

struct Report {
    frames: u32,
    share: f32,
    near_floor: f32,
    lamps: bool,
    active: bool,
    sun_calls: u64,
    lamp_calls: u64,
    other_calls: u64,
    simpler: u64,
    car_shadow: u64,
    car_scaled: u64,
    car_other: u64,
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static SCALAR_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SHARE: AtomicU32 = AtomicU32::new(SHARE_DEFAULT.to_bits());
static NEAR_FLOOR: AtomicU32 = AtomicU32::new(NEAR_DEFAULT.to_bits());
static INCLUDE_LAMPS: AtomicBool = AtomicBool::new(true);
static CUTSCENE: AtomicBool = AtomicBool::new(false);
static LOOKED: AtomicU32 = AtomicU32::new(0);
static COUNTS: Counts = Counts::new();

fn parse_clamped(raw: Option<&str>, default: f32, min: f32, max: f32) -> f32 {
    let Some(raw) = raw else { return default };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return default;
    }
    match trimmed.parse::<f32>() {
        Ok(v) if v.is_finite() => v.clamp(min, max),
        _ => default,
    }
}

fn parse_lamps(raw: Option<&str>) -> bool {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => false,
        _ => true,
    }
}

#[inline]
fn is_shadow_phase(phase: Option<u32>, include_lamps: bool) -> bool {
    match phase {
        Some(p) if (SUN_FIRST_PHASE..=SUN_LAST_PHASE).contains(&p) => true,
        Some(PARABOLOID_PHASE) => include_lamps,
        _ => false,
    }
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

#[inline]
unsafe fn read_f32_global(base: usize, rva: usize) -> f32 {
    // SAFETY: mapped, 4-byte-aligned global float in the retail image.
    f32::from_bits(unsafe { AtomicU32::from_ptr((base + rva) as *mut u32) }.load(Relaxed))
}

/// Scales intermediate LOD end distances `0..last` for shadow passes, preserving `near_floor`, minimum band width, and stock `orig[last..]`.
fn shadow_ends(orig: [f32; 4], last: usize, share: f32, near_floor: f32) -> Option<[f32; 4]> {
    if last == 0 || !share.is_finite() || share <= 0.0 || share >= 1.0 || !near_floor.is_finite() || near_floor < 0.0 {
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
    let mut out = orig;
    for i in 0..last {
        out[i] = (orig[i] * share).max(near_floor).min(orig[i]);
    }
    for i in 1..last {
        let min_end = (out[i - 1] + (orig[i] - orig[i - 1]) * MIN_BAND_SHARE).max(out[i - 1].next_up());
        if out[i] < min_end {
            out[i] = min_end.min(orig[i]);
        }
    }
    (out[last - 1] < out[last]).then_some(out)
}

/// Replicates `+0xB0760`'s distance comparison (`threshold_scale * end[i] > distance`) for diagnostic counting.
#[inline]
fn pick_level(ends: &[f32; 4], last: usize, threshold_scale: f32, distance: f32) -> usize {
    for (i, &end) in ends[..last].iter().enumerate() {
        if threshold_scale * end > distance {
            return i;
        }
    }
    last
}

/// Called from [`super::car_detail::distance`] after applying the player's share: scales car detail distance ONLY inside target shadow phases.
pub(super) extern "win64" fn scale_car_distance(distance: f32) -> f32 {
    if !SHADOW_SIMPLER.is_in_place() {
        return distance;
    }
    let phase = order::phase();
    let lamps = INCLUDE_LAMPS.load(Relaxed);
    let count = COUNTS.now.load(Relaxed);
    if !is_shadow_phase(phase, lamps) {
        if count {
            COUNTS.car_other.fetch_add(1, Relaxed);
        }
        return distance;
    }
    if count {
        COUNTS.car_shadow.fetch_add(1, Relaxed);
    }
    if SHADOW_SIMPLER.works() && !CUTSCENE.load(Relaxed) {
        if count {
            COUNTS.car_scaled.fetch_add(1, Relaxed);
        }
        distance * f32::from_bits(SHARE.load(Relaxed))
    } else {
        distance
    }
}

/// Core selector wrapper, factored out for unit tests.
///
/// # Safety
/// `original` and its arguments must satisfy the title's scalar selector ABI (`+0xB0760`).
#[allow(clippy::too_many_arguments)]
unsafe fn select_with(
    original: Scalar,
    counts: &Counts,
    phase: Option<u32>,
    include_lamps: bool,
    active: bool,
    share: f32,
    near_floor: f32,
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
    if !is_shadow_phase(phase, include_lamps) {
        if frame_scale.is_some() {
            counts.other_calls.fetch_add(1, Relaxed);
        }
        // SAFETY: forwarding the original arguments unchanged outside shadow phases.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    }
    if frame_scale.is_some() {
        if phase == Some(PARABOLOID_PHASE) {
            counts.lamp_calls.fetch_add(1, Relaxed);
        } else {
            counts.sun_calls.fetch_add(1, Relaxed);
        }
    }
    if !active || last == 0 {
        // SAFETY: forwarding unchanged when held off, in a cutscene, or single-level.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    }
    let bits = flags.wrapping_shr(shift) & 7;
    if (4..=6).contains(&bits) || (bits == 7 && lock != 0) || !plausible(mesh) {
        // SAFETY: fixed-LOD or locked calls do not consult distance thresholds.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    }
    // SAFETY: `mesh` is a plausible live LOD group; level 1 pointer is at `+0x58`.
    if unsafe { field::<usize>(mesh, OFF_LEVELS + 8) } == 0 {
        // SAFETY: single-level models never consult `ends`.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    }
    let last_idx = (last as usize).min(3);
    // SAFETY: `mesh` is a readable 0x80-byte LOD group with four f32 ends at `+0x70`.
    let orig_ends = unsafe { field::<[f32; 4]>(mesh, OFF_ENDS) };
    let Some(new_ends) = shadow_ends(orig_ends, last_idx, share, near_floor) else {
        // SAFETY: forwarding unchanged when ends are invalid or non-monotonic.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    };
    if new_ends == orig_ends {
        // SAFETY: nothing changed; pass the title's own model through.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, k) };
        return;
    }
    let mut copy = MaybeUninit::<ModelCopy>::uninit();
    // SAFETY: `mesh` is a readable 0x80-byte LOD group; `copy` is 16-byte aligned on the stack.
    unsafe {
        std::ptr::copy_nonoverlapping(mesh, copy.as_mut_ptr().cast::<u8>(), MODEL_SIZE);
        let copy = copy.assume_init_mut();
        copy.0.as_mut_ptr().add(OFF_ENDS).cast::<[f32; 4]>().write_unaligned(new_ends);
        original(index, fade, copy.0.as_ptr(), flags, shift, last, distance, forced, lock, k);
    }
    let Some(frame_scale) = frame_scale else {
        return;
    };
    let threshold = k * frame_scale;
    if threshold.is_finite() && threshold > 0.0 && distance.is_finite() {
        let min_lvl = if bits == 7 { (forced as usize).min(last_idx) } else { 0 };
        let stock_lvl = pick_level(&orig_ends, last_idx, threshold, distance).max(min_lvl);
        let our_lvl = pick_level(&new_ends, last_idx, threshold, distance).max(min_lvl);
        if our_lvl > stock_lvl {
            counts.simpler.fetch_add(1, Relaxed);
        }
    }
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
    // SAFETY: `SCALAR_ORIGINAL` was stored by `detour` before hooking `+0xB0760`.
    let original: Scalar = unsafe { std::mem::transmute(SCALAR_ORIGINAL.load(Acquire)) };
    let phase = order::phase();
    let lamps = INCLUDE_LAMPS.load(Relaxed);
    let active = SHADOW_SIMPLER.works() && !CUTSCENE.load(Relaxed);
    let share = f32::from_bits(SHARE.load(Relaxed));
    let near_floor = f32::from_bits(NEAR_FLOOR.load(Relaxed));
    let base = BASE.load(Acquire);
    let frame_scale = if base != 0 && COUNTS.now.load(Relaxed) {
        // SAFETY: aligned render-thread frame scale float in mapped retail image.
        Some(unsafe { read_f32_global(base, FRAME_SCALE_RENDER) })
    } else {
        None
    };
    // SAFETY: forwarding verified retail selector call.
    unsafe {
        select_with(original, &COUNTS, phase, lamps, active, share, near_floor, frame_scale, index, fade, mesh, flags, shift, last, distance, forced, lock, k);
    }
}

/// Called once a frame from `render::frames::ends` so hot recording threads never touch locks.
pub(crate) fn frame() {
    if !SHADOW_SIMPLER.is_in_place() {
        return;
    }
    let cutscene = crate::script_watch::cutscene_plays() || super::is_looked_at_closely() || super::is_aiming();
    CUTSCENE.store(cutscene, Relaxed);
    let looks = LOOKED.fetch_add(1, Relaxed).is_multiple_of(LOOKS);
    COUNTS.now.store(looks, Relaxed);
    if looks && SHADOW_SIMPLER.works() && !cutscene {
        COUNTS.frames.fetch_add(1, Relaxed);
    }
}

fn format_line(r: &Report) -> Option<String> {
    let shadow_calls = r.sun_calls + r.lamp_calls;
    if shadow_calls == 0 && r.other_calls == 0 && r.car_shadow == 0 && r.car_other == 0 {
        return None;
    }
    let pct = if shadow_calls > 0 { r.simpler as f64 * 100.0 / shadow_calls as f64 } else { 0.0 };
    let mode = if r.active { "shadow_simpler: active" } else { "held off just now" };
    let scope = if r.lamps { "sun+lamps" } else { "sun" };
    Some(format!(
        "simpler shadows ({scope}, share {:.0} %, near {:.1} m; {} counted frames, 1 in {LOOKS}): selector [sun={} lamp={} other={}], \
         {} simpler ({pct:.1} %); car_detail [shadow={} scaled={} other={}] ({mode})",
        r.share * 100.0,
        r.near_floor,
        r.frames,
        r.sun_calls,
        r.lamp_calls,
        r.other_calls,
        r.simpler,
        r.car_shadow,
        r.car_scaled,
        r.car_other,
    ))
}

/// Periodic summary line for `render::hooks::others_lines`.
pub(crate) fn line() -> Option<String> {
    if !SHADOW_SIMPLER.is_in_place() {
        return None;
    }
    format_line(&Report {
        frames: COUNTS.frames.swap(0, Relaxed),
        share: f32::from_bits(SHARE.load(Relaxed)),
        near_floor: f32::from_bits(NEAR_FLOOR.load(Relaxed)),
        lamps: INCLUDE_LAMPS.load(Relaxed),
        active: SHADOW_SIMPLER.works(),
        sun_calls: COUNTS.sun_calls.swap(0, Relaxed),
        lamp_calls: COUNTS.lamp_calls.swap(0, Relaxed),
        other_calls: COUNTS.other_calls.swap(0, Relaxed),
        simpler: COUNTS.simpler.swap(0, Relaxed),
        car_shadow: COUNTS.car_shadow.swap(0, Relaxed),
        car_scaled: COUNTS.car_scaled.swap(0, Relaxed),
        car_other: COUNTS.car_other.swap(0, Relaxed),
    })
}

/// # Safety
/// Verified retail image mapped at `base` with no title threads running yet.
pub(super) unsafe fn install(base: usize) {
    if !SHADOW_SIMPLER.wanted() {
        return;
    }
    if MODELS_BY_PIXELS.is_in_place() || super::far_detail::softer("XIAOHU_NATIVE_LOD_GRADIENT") {
        SHADOW_SIMPLER.is_not("models_by_pixels or LOD gradient already hooks the scalar selector");
        return;
    }
    // SAFETY: verifying all 44 entry bytes of `+0xB0760` in the idle retail image.
    let matches_scalar = unsafe { std::slice::from_raw_parts((base + SCALAR) as *const u8, SCALAR_ENTRY.len()) == SCALAR_ENTRY };
    if !matches_scalar {
        SHADOW_SIMPLER.is_not(&format!("+{SCALAR:#x} is not the code expected"));
        return;
    }
    let share = parse_clamped(std::env::var(SHARE_SWITCH).ok().as_deref(), SHARE_DEFAULT, SHARE_MIN, SHARE_MAX);
    let near_floor = parse_clamped(std::env::var(NEAR_SWITCH).ok().as_deref(), NEAR_DEFAULT, NEAR_MIN, NEAR_MAX);
    let lamps = parse_lamps(std::env::var(LAMPS_SWITCH).ok().as_deref());
    BASE.store(base, Release);
    SHARE.store(share.to_bits(), Release);
    NEAR_FLOOR.store(near_floor.to_bits(), Release);
    INCLUDE_LAMPS.store(lamps, Release);
    let _ = crate::script_watch::cutscene_plays();
    // SAFETY: first 6 bytes of `+0xB0760` are three whole pushes with nothing RIP-relative, just verified above.
    let placed = unsafe { xiaohu_native_loader::detour(base + SCALAR, &SCALAR_ENTRY[..SCALAR_MOVE], &[], selector as *const () as usize, &SCALAR_ORIGINAL) };
    if let Err(why) = placed {
        SHADOW_SIMPLER.is_not(&format!("+{SCALAR:#x}: {why}"));
        return;
    }
    SHADOW_SIMPLER.is_there(&format!(
        "models use simpler levels at {:.0} % distance (near floor {near_floor:.1} m) in {} shadow maps, keeping full detail in the main picture",
        share * 100.0,
        if lamps { "sun and lamp" } else { "sun" }
    ));
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    thread_local! {
        static SEEN_ENDS: RefCell<Vec<[f32; 4]>> = const { RefCell::new(Vec::new()) };
    }

    unsafe extern "win64" fn fake_scalar(
        index: *mut u32,
        fade: *mut i32,
        mesh: Ptr,
        _flags: u32,
        _shift: u32,
        last: u32,
        distance: f32,
        _forced: u32,
        _lock: u8,
        k: f32,
    ) {
        // SAFETY: test passes a valid 0x80-byte buffer.
        let ends = unsafe { field::<[f32; 4]>(mesh, OFF_ENDS) };
        SEEN_ENDS.with_borrow_mut(|v| v.push(ends));
        let picked = pick_level(&ends, (last as usize).min(3), k, distance) as u32;
        // SAFETY: test passes valid output pointers.
        unsafe {
            index.write(picked);
            fade.write(-1);
        }
    }

    #[test]
    fn shadow_ends_scales_intermediates_respects_floor_and_never_moves_last() {
        let orig = [28.0, 60.0, 120.0, 250.0];
        let out = shadow_ends(orig, 3, 0.5, 4.0).unwrap();
        assert_eq!(out, [14.0, 30.0, 60.0, 250.0]);

        // Near floor holds level 0 while preserving minimum band width for level 1 and leaving last untouched.
        let small = [3.0, 8.0, 20.0, 0.0];
        let small_out = shadow_ends(small, 2, 0.5, 4.0).unwrap();
        assert_eq!(small_out[0], 3.0);
        assert!((small_out[1] - 4.75).abs() < 1e-5, "got {}", small_out[1]);
        assert_eq!(small_out[2], 20.0);

        assert_eq!(shadow_ends(orig, 0, 0.5, 4.0), None);
        assert_eq!(shadow_ends(orig, 3, 1.0, 4.0), None);
        assert_eq!(shadow_ends([10.0, 10.0, 20.0, 30.0], 2, 0.5, 4.0), None);
        assert_eq!([None, Some(""), Some("1"), Some("0"), Some("off")].map(parse_lamps), [true, true, true, false, false]);
    }

    #[test]
    fn phase_gate_leaves_main_picture_untouched_and_simplifies_sun_and_lamp_maps() {
        assert!(!is_shadow_phase(None, true));
        assert!(!is_shadow_phase(Some(67), true));
        assert!(!is_shadow_phase(Some(21), false));
        assert!(is_shadow_phase(Some(21), true));
        for p in 22..=24 {
            assert!(!is_shadow_phase(Some(p), true), "near cascade phase {p} must stay full");
        }
        for p in 25..=26 {
            assert!(is_shadow_phase(Some(p), false), "phase {p}");
        }

        let mut model = ModelCopy([0u8; MODEL_SIZE]);
        let orig_ends = [28.0f32, 60.0, 120.0, 250.0];
        // SAFETY: writing inside our local 0x80-byte test model.
        unsafe {
            model.0.as_mut_ptr().add(OFF_LEVELS + 8).cast::<usize>().write_unaligned(0x1000);
            model.0.as_mut_ptr().add(OFF_ENDS).cast::<[f32; 4]>().write_unaligned(orig_ends);
        }
        let counts = Counts::new();
        let (mut idx, mut fade) = (0u32, 0i32);
        SEEN_ENDS.with_borrow_mut(Vec::clear);

        // Main G-buffer phase (67) at 20 m: untouched, stays LOD 0.
        unsafe {
            select_with(fake_scalar, &counts, Some(67), true, true, 0.5, 4.0, Some(1.0), &mut idx, &mut fade, model.0.as_ptr(), 0, 0, 3, 20.0, 0, 0, 1.0);
        }
        assert_eq!(idx, 0);

        // Sun cascade 2 (phase 25) and lamp paraboloid (phase 21) at 20 m: step to LOD 1 without mutating `model`.
        for phase in [25u32, 21] {
            unsafe {
                select_with(fake_scalar, &counts, Some(phase), true, true, 0.5, 4.0, Some(1.0), &mut idx, &mut fade, model.0.as_ptr(), 0, 0, 3, 20.0, 0, 0, 1.0);
            }
            assert_eq!(idx, 1, "phase {phase}");
        }
        let after_ends = unsafe { field::<[f32; 4]>(model.0.as_ptr(), OFF_ENDS) };
        assert_eq!(after_ends, orig_ends, "title model must never be mutated");
        assert_eq!(counts.other_calls.load(Relaxed), 1);
        assert_eq!(counts.sun_calls.load(Relaxed), 1);
        assert_eq!(counts.lamp_calls.load(Relaxed), 1);
        assert_eq!(counts.simpler.load(Relaxed), 2);

        let line = format_line(&Report {
            frames: 19,
            share: 0.5,
            near_floor: 4.0,
            lamps: true,
            active: true,
            sun_calls: 100,
            lamp_calls: 20,
            other_calls: 400,
            simpler: 42,
            car_shadow: 20,
            car_scaled: 20,
            car_other: 80,
        })
        .unwrap();
        assert!(line.contains("42 simpler (35.0 %)") && line.contains("sun+lamps") && line.contains("shadow_simpler: active"), "{line}");
    }
}
