// SPDX-License-Identifier: GPL-3.0-or-later
//! Moves trees to the title's own simpler LOD levels sooner while driving fast (`XIAOHU_NATIVE_TREES_AT_SPEED=1`; off by itself).
//!
//! Reads the shared smoothed camera speed from V04's speed measure (`crate::render::samplers::camera_speed_mps()`), which
//! subtracts third-person orbit motion, resets on cuts/pauses/teleports, and clears to `0.0` in Photo Mode, cutscenes,
//! aiming and narrow scopes.
//!
//! Above `ENGAGE_MPS` (`12.0 m/s`, ~43 km/h) this engages with hysteresis (off below `DISENGAGE_MPS`, `8.0 m/s`, ~29 km/h)
//! and smoothly eases a `smoothstep` ramp over `RAMP_IN_S` (`1.2 s`) / `RAMP_OUT_S` (`0.8 s`) so nothing snaps in one frame:
//! - Only the 403 retail primary trees (`tree_keys::TREES`, verified via the title's imposter table at `+0x5290F80` and cached
//!   in a lock-free table keyed by handle + map table generation) are touched; buildings, roads, cars, props and signs pass
//!   through untouched.
//! - Intermediate LOD ends `0..last` glide toward `SHARE` (`XIAOHU_NATIVE_TREES_AT_SPEED_SHARE`, `0.35..=0.90`, default `0.55`),
//!   floored at `NEAR` metres (`XIAOHU_NATIVE_TREES_AT_SPEED_NEAR`, `0.0..=40.0`, default `14.0`) so roadside trees beside the
//!   car stay at full LOD0, while every intermediate band keeps at least `MIN_BAND_SHARE` (`0.35`) of its authored width so no
//!   level collapses into a pop.
//! - `ends[last]` (the handoff to flat imposters) is never reduced and `BOUNDS` (`+0x6DFE0`) is never touched, so trees never
//!   disappear early or open an imposter gap.
//! - Covers both GPU-batched trees (chaining onto the three drawable distance vtable slots `+0x646D1E8`, `+0x646D858`,
//!   `+0x646DEB8` and re-clamping positive fade widths to half of each new step) and standalone trees (the three `call +0xB0760`
//!   sites `+0x51C8C`, `+0x8FF2C`, `+0x5093F4A` with a 16-byte aligned 0x80-byte stack copy so title memory is never mutated).
//! - Photo Mode (`PHOTO_PARTS`), cutscenes, close inspection, aiming, pauses and `XIAOHU_NATIVE_PC_PARTS` off-turns restore full
//!   stock distances immediately; no GPU shader or pipeline is created.

use std::mem::MaybeUninit;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Mutex, PoisonError};

use super::parts::{MODELS_BY_PIXELS, SHADOW_SIMPLER, TREES_AT_SPEED};
use super::probe_rest::PAUSE_US;
use super::tree_keys;
use super::tree_quality::{DRAW, DRAW_ALT};

const SHARE_SWITCH: &str = "XIAOHU_NATIVE_TREES_AT_SPEED_SHARE";
const NEAR_SWITCH: &str = "XIAOHU_NATIVE_TREES_AT_SPEED_NEAR";

/// Switches that hook the same drawable distance vtable slots or scalar selector.
const CONFLICTS: [&str; 7] = [
    "XIAOHU_NATIVE_MODEL_DETAIL",
    "XIAOHU_NATIVE_NEAR_BUILDINGS",
    "XIAOHU_NATIVE_FAR_DETAIL",
    "XIAOHU_NATIVE_LOD_GRADIENT",
    "XIAOHU_NATIVE_TREE_REACH",
    "XIAOHU_NATIVE_TREE_DISTANCE",
    "XIAOHU_NATIVE_TREE_CHANGE",
];

/// Retail imposter table lookup and globals (`tree_quality.rs`).
const LOOKUP: usize = 0x0529_0f80;
const COUNT: usize = 0x0767_65a4;
const ROWS: usize = 0x0767_65a8;
const GROUPS: usize = 0x0767_65b0;
const MAP: usize = 0x0767_65b8;
const ROW_SIZE: usize = 0xe0;
const MODEL_MASK: u32 = 0x3f_ffff;
const OFF_ROW_KEY: usize = 0x10;
const HAS_IMPOSTER: usize = 0x24;
const OFF_ROW_ID: usize = 0x2a;

/// Retail scalar LOD selector (`+0xB0760`) and the three verified call sites that pass `1.0f32` as the 10th arg.
const SCALAR: usize = 0x000b_0760;
const CALL_ORDINARY: usize = 0x0005_1c8c;
const CALL_SHARED: usize = 0x0008_ff2c;
const CALL_RESELECT: usize = 0x0509_3f4a;
const UNIT_ARG: [u8; 8] = [0xc7, 0x44, 0x24, 0x48, 0, 0, 0x80, 0x3f];

/// The three GPU-group drawable vtable slots filling `[f32; 4]` LOD distances and their adjacent vtable slots.
const SLOTS: [usize; 3] = [0x0646_d1e8, 0x0646_d858, 0x0646_deb8];
const NEIGHBORS: &[(usize, usize)] = &[(0x0646_d1e0, 0x04e6_56e0), (0x0646_d850, 0x04e6_56e0), (0x0646_deb0, 0x04ed_f480)];

/// Per-frame selector scale slots read by `+0xB0760` (`models_by_pixels.rs`).
const FRAME_SCALE_UPDATE: usize = 0x0a15_e128;
const FRAME_SCALE_RENDER: usize = 0x0a15_e1a8;
const THREAD_FLAGS: usize = 0x12d8;
const RENDER_THREAD_MASK: u32 = 0x26;

/// Title `rmcLodGroup` and drawable object layout (`tree_quality.rs`, `models_by_pixels.rs`).
const MODEL_SIZE: usize = 0x80;
const OFF_LEVELS: usize = 0x50;
const OFF_ENDS: usize = 0x70;
const OFF_OBJ_MESH: usize = 0x08;
const OFF_OBJ_HANDLE: usize = 0x100;
const OFF_OBJ_LAST: usize = 0x127;

/// Speed hysteresis (m/s): engage above 12 m/s (~43 km/h), disengage below 8 m/s (~29 km/h).
const ENGAGE_MPS: f32 = 12.0;
const DISENGAGE_MPS: f32 = 8.0;
/// Soft ramp durations (seconds) into and out of fast driving, plus faster ease-out on a sudden stop.
const RAMP_IN_S: f32 = 1.20;
const RAMP_OUT_S: f32 = 0.80;
const CRASH_STOP_MPS: f32 = 1.5;
const CRASH_RAMP_OUT_S: f32 = 0.25;

/// Target share of stock intermediate LOD distances at full speed (`factor = 1.0`), and roadside near floor (metres).
const SHARE_DEFAULT: f32 = 0.55;
const SHARE_MIN: f32 = 0.35;
const SHARE_MAX: f32 = 0.90;
const NEAR_DEFAULT: f32 = 14.0;
const NEAR_MIN: f32 = 0.0;
const NEAR_MAX: f32 = 40.0;
const MIN_BAND_SHARE: f32 = 0.35;

/// Count hot-path diagnostic atomics on 1 in `LOOKS` frames so worker threads do not contend on shared cache lines.
const LOOKS: u32 = 16;
const CACHE_LEN: usize = 4096;

#[rustfmt::skip]
const BASE_GUARDS: &[(usize, &[u8])] = &[
    (LOOKUP, &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x8b, 0x05, 0x24, 0x56, 0x3e, 0x02]),
    (DRAW, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0xc5, 0xf8, 0x57, 0xc0]),
    (DRAW_ALT, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28]),
];

/// Guards for the standalone scalar call sites. Checks `SCALAR + 14` so detours at `SCALAR`'s entry (`shadow_simpler` / `models_by_pixels`) still compose.
#[rustfmt::skip]
const CALL_GUARDS: &[(usize, &[u8])] = &[
    (SCALAR + 14, &[
        0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x40,
        0xc5, 0xf8, 0x29, 0x74, 0x24, 0x30,
        0xc5, 0xfa, 0x10, 0xb4, 0x24, 0xd8, 0x00, 0x00, 0x00,
        0xc5, 0xfa, 0x10, 0x9c, 0x24, 0xc0, 0x00, 0x00, 0x00,
    ]),
    (0x0005_1be1, &[0x48, 0x89, 0xcb]),
    (0x0008_fe5e, &[0x48, 0x89, 0xcf]),
    (0x0509_3273, &[0x49, 0x89, 0xce]),
    (0x0005_1c76, &UNIT_ARG),
    (0x0008_ff16, &UNIT_ARG),
    (0x0509_3f36, &UNIT_ARG),
];

type Ptr = *const u8;
type Lookup = unsafe extern "win64" fn(u32) -> u32;
type Scalar = unsafe extern "win64" fn(*mut u32, *mut i32, Ptr, u32, u32, u32, f32, u32, u8, f32);
type Draw = unsafe extern "win64" fn(Ptr, *mut [f32; 4], *mut f32) -> u32;

/// 16-byte aligned stack copy of the title's 0x80-byte LOD group so aligned SSE/AVX loads inside `+0xB0760` stay safe.
#[repr(C, align(16))]
struct ModelCopy([u8; MODEL_SIZE]);

#[derive(Clone, Copy, Debug)]
struct Snapshot {
    factor: f32,
    speed: f32,
    blocked: bool,
}

struct Tracker {
    last_us: Option<u64>,
    engaged: bool,
    factor: f32,
}

impl Tracker {
    const fn new() -> Self {
        Self { last_us: None, engaged: false, factor: 0.0 }
    }

    fn reset(&mut self) {
        self.engaged = false;
        self.factor = 0.0;
    }

    fn step(&mut self, now_us: u64, speed_mps: f32, blocked: bool) -> Snapshot {
        let prev_us = self.last_us.replace(now_us);
        if blocked || !speed_mps.is_finite() {
            self.reset();
            return Snapshot { factor: 0.0, speed: 0.0, blocked };
        }
        let Some(before_us) = prev_us else {
            self.reset();
            return Snapshot { factor: 0.0, speed: speed_mps.max(0.0), blocked: false };
        };
        let dt_us = now_us.saturating_sub(before_us);
        if dt_us == 0 || dt_us >= PAUSE_US {
            self.reset();
            return Snapshot { factor: 0.0, speed: 0.0, blocked: false };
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
        Snapshot { factor: self.factor, speed, blocked: false }
    }
}

/// Lock-free cache mapping `(handle, table_gen)` -> `is_tree` without false positives on hash collisions.
/// Word layout: `[handle: 32][gen30: 30][state: 2]`, where `state` is `0 = empty`, `1 = not_tree`, `2 = is_tree`.
struct TreeCache<const N: usize> {
    slots: [AtomicU64; N],
}

impl<const N: usize> TreeCache<N> {
    const fn new() -> Self {
        assert!(N > 0 && N.is_power_of_two());
        Self { slots: [const { AtomicU64::new(0) }; N] }
    }

    #[inline]
    fn gen_tag(rows: usize, count: u32) -> u64 {
        (mix(rows as u64, u64::from(count)) >> 34) & 0x3fff_ffff
    }

    #[inline]
    fn slot_and_key(handle: u32, gen30: u64) -> (usize, u64) {
        let slot = (mix(u64::from(handle), gen30) as usize) & (N - 1);
        let key = (u64::from(handle) << 32) | (gen30 << 2);
        (slot, key)
    }

    #[inline]
    fn get(&self, handle: u32, gen30: u64) -> Option<bool> {
        let (slot, key) = Self::slot_and_key(handle, gen30);
        let word = self.slots[slot].load(Relaxed);
        let state = word & 3;
        (state != 0 && (word & !3) == key).then_some(state == 2)
    }

    #[inline]
    fn put(&self, handle: u32, gen30: u64, tree: bool) {
        let (slot, key) = Self::slot_and_key(handle, gen30);
        self.slots[slot].store(key | if tree { 2 } else { 1 }, Relaxed);
    }
}

struct Counts {
    now: AtomicBool,
    frames_total: AtomicU64,
    frames_active: AtomicU64,
    frames_ramping: AtomicU64,
    total_frames: AtomicU64,
    total_active: AtomicU64,
    counted_frames: AtomicU32,
    peak_cm_s: AtomicU32,
    last_cm_s: AtomicU32,
    group_trees: AtomicU64,
    group_scaled: AtomicU64,
    scalar_trees: AtomicU64,
    scalar_simpler: AtomicU64,
}

impl Counts {
    const fn new() -> Self {
        Self {
            now: AtomicBool::new(true),
            frames_total: AtomicU64::new(0),
            frames_active: AtomicU64::new(0),
            frames_ramping: AtomicU64::new(0),
            total_frames: AtomicU64::new(0),
            total_active: AtomicU64::new(0),
            counted_frames: AtomicU32::new(0),
            peak_cm_s: AtomicU32::new(0),
            last_cm_s: AtomicU32::new(0),
            group_trees: AtomicU64::new(0),
            group_scaled: AtomicU64::new(0),
            scalar_trees: AtomicU64::new(0),
            scalar_simpler: AtomicU64::new(0),
        }
    }
}

struct Report {
    state: &'static str,
    factor: f32,
    eff_share: f32,
    near_floor: f32,
    speed_mps: f32,
    peak_mps: f32,
    frames_total: u64,
    frames_active: u64,
    frames_ramping: u64,
    total_frames: u64,
    total_active: u64,
    counted_frames: u32,
    group_trees: u64,
    group_scaled: u64,
    scalar_trees: u64,
    scalar_simpler: u64,
    scalar_hooked: bool,
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static DRAWS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static SCALAR_HOOKED: AtomicBool = AtomicBool::new(false);
static SHARE: AtomicU32 = AtomicU32::new(SHARE_DEFAULT.to_bits());
static NEAR_FLOOR: AtomicU32 = AtomicU32::new(NEAR_DEFAULT.to_bits());
static FACTOR: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static EFF_SHARE: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static LOOKED: AtomicU32 = AtomicU32::new(0);
static TRACKER: Mutex<Tracker> = Mutex::new(Tracker::new());
static TREE_CACHE: TreeCache<CACHE_LEN> = TreeCache::new();
static COUNTS: Counts = Counts::new();

#[inline]
fn mix(mut state: u64, value: u64) -> u64 {
    state ^= value;
    state = state.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    state ^= state >> 30;
    state = state.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    state ^ (state >> 27)
}

#[inline]
fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn effective_share(target_share: f32, factor: f32) -> f32 {
    if !factor.is_finite() || factor <= 0.0 || !target_share.is_finite() || target_share >= 1.0 {
        return 1.0;
    }
    (1.0 - (1.0 - target_share) * smoothstep(factor)).clamp(SHARE_MIN, 1.0)
}

fn parse_clamped(raw: Option<&str>, default: f32, min: f32, max: f32) -> f32 {
    raw.and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map_or(default, |v| v.clamp(min, max))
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
fn matches(base: usize, at: usize, expected: &[u8]) -> bool {
    // SAFETY: mapped idle retail image checked at startup.
    unsafe { std::slice::from_raw_parts((base + at) as *const u8, expected.len()) == expected }
}

fn read_bytes(addr: usize, out: &mut [u8]) {
    // SAFETY: startup readback inside verified mapped image.
    unsafe { std::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), out.len()) };
}

fn call_bytes(at: usize, target: usize) -> [u8; 5] {
    let mut bytes = [0xe8; 5];
    bytes[1..].copy_from_slice(&(target as i32 - at as i32 - 5).to_le_bytes());
    bytes
}

/// Computes scaled intermediate tree LOD distances `0..last`, leaving `ends[last]` (imposter handoff) untouched,
/// enforcing `near_floor` metres for roadside trees, and keeping at least `MIN_BAND_SHARE` of each authored band.
fn tree_ends(orig: [f32; 4], last: usize, eff_share: f32, near_floor: f32) -> Option<[f32; 4]> {
    if !(1..=3).contains(&last) || !eff_share.is_finite() || eff_share <= 0.0 || eff_share >= 1.0 || !near_floor.is_finite() || near_floor < 0.0 {
        return None;
    }
    let mut prev = 0.0;
    for &end in &orig[..=last] {
        if !end.is_finite() || end <= prev {
            return None;
        }
        prev = end;
    }
    let mut out = orig;
    for i in 0..last {
        out[i] = (orig[i] * eff_share).max(near_floor).min(orig[i]);
    }
    for i in 1..last {
        let min_end = (out[i - 1] + (orig[i] - orig[i - 1]) * MIN_BAND_SHARE).max(out[i - 1].next_up());
        if out[i] < min_end {
            out[i] = min_end.min(orig[i]);
        }
    }
    (out[last - 1] < out[last]).then_some(out)
}

/// Re-clamps positive fade widths for scaled intermediate levels to at most half of each new step so fade bands never overlap.
fn clamp_fades(ends: &[f32; 4], fades: &mut [f32; 4], last: usize) {
    let mut prev = 0.0;
    for i in 0..last.min(3) {
        let step = ends[i] - prev;
        if step.is_finite() && step > 0.0 && fades[i].is_finite() && fades[i] > 0.0 {
            fades[i] = fades[i].min(0.5 * step);
        }
        prev = ends[i];
    }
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

/// Picks the per-frame scale slot matching `+0xB0760`: render-thread callers (`TLS+0x12D8 & 0x26 != 0`) read `+0xA15E1A8`.
#[inline]
fn frame_scale_rva(thread_flags: Option<u32>) -> usize {
    if thread_flags.is_some_and(|flags| flags & RENDER_THREAD_MASK != 0) {
        FRAME_SCALE_RENDER
    } else {
        FRAME_SCALE_UPDATE
    }
}

#[inline]
fn current_thread_flags() -> Option<u32> {
    let block = super::thread_block();
    // SAFETY: `block` is the calling thread's own title TLS block (`+0x12D8` holds thread flags).
    plausible(block as Ptr).then(|| unsafe { crate::title::get::<u32>(block + THREAD_FLAGS) })
}

#[inline]
unsafe fn read_f32_global(base: usize, rva: usize) -> f32 {
    // SAFETY: `base + rva` points to a mapped, 4-byte-aligned float in the retail image.
    f32::from_bits(unsafe { AtomicU32::from_ptr((base + rva) as *mut u32) }.load(Relaxed))
}

/// Returns whether `(obj, mesh, last)` is one of the 403 retail primary trees with every LOD mesh `0..=last` present.
///
/// # Safety
/// `base` is the verified mapped retail image; `obj` and `mesh` are live title pointers validated by `plausible`.
#[inline]
unsafe fn is_tree<const N: usize>(base: usize, cache: &TreeCache<N>, obj: Ptr, mesh: Ptr, last: usize) -> bool {
    if base == 0 || !(1..=3).contains(&last) || !plausible(obj) || !plausible(mesh) {
        return false;
    }
    // SAFETY: verified retail drawable (`+0x08` mesh, `+0x100` model handle, `+0x127` last LOD) and `rmcLodGroup` (`+0x50` levels).
    unsafe {
        if field::<Ptr>(obj, OFF_OBJ_MESH) != mesh || usize::from(field::<u8>(obj, OFF_OBJ_LAST) & 3) != last {
            return false;
        }
        if (0..4).any(|i| (field::<usize>(mesh, OFF_LEVELS + i * 8) != 0) != (i <= last)) {
            return false;
        }
        let handle = field::<u32>(obj, OFF_OBJ_HANDLE);
        if handle & MODEL_MASK == MODEL_MASK {
            return false;
        }
        let count = ((base + COUNT) as *const u32).read_volatile();
        let rows = ((base + ROWS) as *const Ptr).read_volatile();
        if rows.is_null() || !(1..=65535).contains(&count) {
            return false;
        }
        let gen30 = TreeCache::<N>::gen_tag(rows as usize, count);
        if let Some(hit) = cache.get(handle, gen30) {
            return hit;
        }
        let groups = ((base + GROUPS) as *const u32).read_volatile();
        if !groups.is_power_of_two() || ((base + MAP) as *const Ptr).read_volatile().is_null() {
            return false;
        }
        let lookup: Lookup = std::mem::transmute(base + LOOKUP);
        let id = lookup(handle);
        let matched = if id < count {
            let row = rows.add(id as usize * ROW_SIZE);
            field::<u32>(row, 0) == handle
                && field::<u8>(row, HAS_IMPOSTER) != 0
                && field::<u16>(row, OFF_ROW_ID) == id as u16
                && tree_keys::TREES.binary_search(&field::<u64>(row, OFF_ROW_KEY)).is_ok()
        } else {
            false
        };
        cache.put(handle, gen30, matched);
        matched
    }
}

/// Core GPU-batched tree distance wrapper, factored out for unit tests.
///
/// # Safety
/// `original`, `obj`, `out`, and `fades` must satisfy the title's drawable distance callback ABI.
#[allow(clippy::too_many_arguments)]
unsafe fn distances_with(
    original: Draw,
    counts: &Counts,
    active: bool,
    eff_share: f32,
    near_floor: f32,
    count_now: bool,
    tree_check: impl FnOnce(Ptr, usize) -> bool,
    obj: Ptr,
    out: *mut [f32; 4],
    fades: *mut f32,
) -> u32 {
    // SAFETY: forwarding the original drawable distance callback arguments.
    let last = unsafe { original(obj, out, fades) };
    if !(1..=3).contains(&last) || !active || !eff_share.is_finite() || eff_share >= 1.0 || !plausible(obj) || out.is_null() {
        return last;
    }
    let last_idx = last as usize;
    if !tree_check(obj, last_idx) {
        return last;
    }
    if count_now {
        counts.group_trees.fetch_add(1, Relaxed);
    }
    // SAFETY: original `Draw` filled four floats at `out`.
    let orig = unsafe { out.read_unaligned() };
    if let Some(scaled) = tree_ends(orig, last_idx, eff_share, near_floor)
        && scaled != orig
    {
        // SAFETY: writing scaled intermediate distances back into caller's `[f32; 4]`.
        unsafe { out.write_unaligned(scaled) };
        if !fades.is_null() {
            // SAFETY: original `Draw` filled four fade widths at `fades`.
            let mut widths = unsafe { fades.cast::<[f32; 4]>().read_unaligned() };
            clamp_fades(&scaled, &mut widths, last_idx);
            // SAFETY: writing re-clamped fade widths back into `fades`.
            unsafe { fades.cast::<[f32; 4]>().write_unaligned(widths) };
        }
        if count_now {
            counts.group_scaled.fetch_add(1, Relaxed);
        }
    }
    last
}

unsafe extern "win64" fn distances<const SLOT: usize>(obj: Ptr, out: *mut [f32; 4], fades: *mut f32) -> u32 {
    let original_addr = DRAWS[SLOT].load(Acquire);
    if original_addr == 0 {
        return 0;
    }
    // SAFETY: verified drawable callback stored before replacing vtable slot.
    let original: Draw = unsafe { std::mem::transmute(original_addr) };
    let base = BASE.load(Acquire);
    let active = TREES_AT_SPEED.works();
    let eff_share = f32::from_bits(EFF_SHARE.load(Relaxed));
    let near_floor = f32::from_bits(NEAR_FLOOR.load(Relaxed));
    let count_now = COUNTS.now.load(Relaxed);
    // SAFETY: forwarding verified retail drawable distance callback.
    unsafe {
        distances_with(
            original,
            &COUNTS,
            active,
            eff_share,
            near_floor,
            count_now,
            |obj, last| unsafe { is_tree(base, &TREE_CACHE, obj, field::<Ptr>(obj, OFF_OBJ_MESH), last) },
            obj,
            out,
            fades,
        )
    }
}

/// Core standalone tree scalar-selector wrapper, factored out for unit tests.
///
/// # Safety
/// `original` and its arguments must satisfy the title's scalar selector ABI (`+0xB0760`).
#[allow(clippy::too_many_arguments)]
unsafe fn select_with(
    original: Scalar,
    counts: &Counts,
    active: bool,
    eff_share: f32,
    near_floor: f32,
    frame_scale: Option<f32>,
    tree_check: impl FnOnce(Ptr, Ptr, usize) -> bool,
    index: *mut u32,
    fade: *mut i32,
    mesh: Ptr,
    flags: u32,
    shift: u32,
    last: u32,
    distance: f32,
    forced: u32,
    lock: u8,
    obj: Ptr,
) {
    if !active || !eff_share.is_finite() || eff_share >= 1.0 || !(1..=3).contains(&last) {
        // SAFETY: forwarding original arguments unchanged with stock unit scale (`1.0`).
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, 1.0) };
        return;
    }
    let bits = flags.wrapping_shr(shift) & 7;
    if (4..=6).contains(&bits) || (bits == 7 && lock != 0) || !plausible(obj) || !plausible(mesh) {
        // SAFETY: fixed-LOD or locked calls do not consult distance thresholds.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, 1.0) };
        return;
    }
    let last_idx = last as usize;
    if !tree_check(obj, mesh, last_idx) {
        // SAFETY: non-tree drawables pass through untouched.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, 1.0) };
        return;
    }
    if frame_scale.is_some() {
        counts.scalar_trees.fetch_add(1, Relaxed);
    }
    // SAFETY: `mesh` is a readable 0x80-byte LOD group with four f32 ends at `+0x70`.
    let orig_ends = unsafe { field::<[f32; 4]>(mesh, OFF_ENDS) };
    let Some(new_ends) = tree_ends(orig_ends, last_idx, eff_share, near_floor) else {
        // SAFETY: forwarding unchanged when ends are invalid or non-monotonic.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, 1.0) };
        return;
    };
    if new_ends == orig_ends {
        // SAFETY: nothing changed; pass title's own model through.
        unsafe { original(index, fade, mesh, flags, shift, last, distance, forced, lock, 1.0) };
        return;
    }
    let mut copy = MaybeUninit::<ModelCopy>::uninit();
    // SAFETY: `mesh` is a readable 0x80-byte LOD group; `copy` is 16-byte aligned on the stack.
    unsafe {
        std::ptr::copy_nonoverlapping(mesh, copy.as_mut_ptr().cast::<u8>(), MODEL_SIZE);
        let copy = copy.assume_init_mut();
        copy.0.as_mut_ptr().add(OFF_ENDS).cast::<[f32; 4]>().write_unaligned(new_ends);
        original(index, fade, copy.0.as_ptr(), flags, shift, last, distance, forced, lock, 1.0);
    }
    let Some(frame_scale) = frame_scale else {
        return;
    };
    if frame_scale.is_finite() && frame_scale > 0.0 && distance.is_finite() {
        let min_lvl = if bits == 7 { (forced as usize).min(last_idx) } else { 0 };
        let stock_lvl = pick_level(&orig_ends, last_idx, frame_scale, distance).max(min_lvl);
        let our_lvl = pick_level(&new_ends, last_idx, frame_scale, distance).max(min_lvl);
        if our_lvl > stock_lvl {
            counts.scalar_simpler.fetch_add(1, Relaxed);
        }
    }
}

#[unsafe(naked)]
unsafe extern "win64" fn ordinary() {
    core::arch::naked_asm!("mov [rsp + 0x50], rbx", "jmp {}", sym scalar)
}

#[unsafe(naked)]
unsafe extern "win64" fn shared() {
    core::arch::naked_asm!("mov [rsp + 0x50], rdi", "jmp {}", sym scalar)
}

#[unsafe(naked)]
unsafe extern "win64" fn reselect() {
    core::arch::naked_asm!("mov [rsp + 0x50], r14", "jmp {}", sym scalar)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "win64" fn scalar(
    index: *mut u32,
    fade: *mut i32,
    mesh: Ptr,
    flags: u32,
    shift: u32,
    last: u32,
    distance: f32,
    forced: u32,
    lock: u8,
    obj: Ptr,
) {
    let base = BASE.load(Acquire);
    // SAFETY: `base + SCALAR` is the verified retail scalar LOD selector (including any entry detour on `+0xB0760`).
    let original: Scalar = unsafe { std::mem::transmute(base + SCALAR) };
    let active = TREES_AT_SPEED.works();
    let eff_share = f32::from_bits(EFF_SHARE.load(Relaxed));
    let near_floor = f32::from_bits(NEAR_FLOOR.load(Relaxed));
    let frame_scale = if active && eff_share < 1.0 && base != 0 && COUNTS.now.load(Relaxed) {
        // SAFETY: verified aligned update/render frame scale float in mapped retail image.
        Some(unsafe { read_f32_global(base, frame_scale_rva(current_thread_flags())) })
    } else {
        None
    };
    // SAFETY: forwarding verified retail selector call.
    unsafe {
        select_with(
            original,
            &COUNTS,
            active,
            eff_share,
            near_floor,
            frame_scale,
            |obj, mesh, last| unsafe { is_tree(base, &TREE_CACHE, obj, mesh, last) },
            index,
            fade,
            mesh,
            flags,
            shift,
            last,
            distance,
            forced,
            lock,
            obj,
        );
    }
}

/// Called once a frame from `render::frames::ends` so hot worker threads never touch locks or camera queries.
pub(crate) fn frame() {
    if !TREES_AT_SPEED.is_in_place() {
        return;
    }
    let blocked = !TREES_AT_SPEED.works()
        || crate::script_watch::cutscene_plays()
        || super::is_looked_at_closely()
        || super::is_aiming();
    let speed = crate::render::samplers::camera_speed_mps();
    let snap = TRACKER.lock().unwrap_or_else(PoisonError::into_inner).step(super::beats::now_us(), speed, blocked);
    let target_share = f32::from_bits(SHARE.load(Relaxed));
    let eff = if snap.blocked { 1.0 } else { effective_share(target_share, snap.factor) };
    FACTOR.store(snap.factor.to_bits(), Relaxed);
    EFF_SHARE.store(eff.to_bits(), Relaxed);

    let looks = LOOKED.fetch_add(1, Relaxed).is_multiple_of(LOOKS);
    COUNTS.now.store(looks, Relaxed);
    COUNTS.frames_total.fetch_add(1, Relaxed);
    COUNTS.total_frames.fetch_add(1, Relaxed);
    let cm_s = (snap.speed * 100.0).round().clamp(0.0, 99_999.0) as u32;
    COUNTS.last_cm_s.store(cm_s, Relaxed);
    COUNTS.peak_cm_s.fetch_max(cm_s, Relaxed);
    if !snap.blocked && snap.factor > 0.0 {
        COUNTS.frames_active.fetch_add(1, Relaxed);
        COUNTS.total_active.fetch_add(1, Relaxed);
        if snap.factor < 1.0 {
            COUNTS.frames_ramping.fetch_add(1, Relaxed);
        }
        if looks {
            COUNTS.counted_frames.fetch_add(1, Relaxed);
        }
    }
}

fn format_line(r: &Report) -> Option<String> {
    if r.frames_total == 0 {
        return None;
    }
    let group_pct = if r.group_trees > 0 { r.group_scaled as f64 * 100.0 / r.group_trees as f64 } else { 0.0 };
    let scalar_part = if r.scalar_hooked {
        let scalar_pct = if r.scalar_trees > 0 { r.scalar_simpler as f64 * 100.0 / r.scalar_trees as f64 } else { 0.0 };
        format!(", standalone {}/{} simpler ({scalar_pct:.1} %)", r.scalar_simpler, r.scalar_trees)
    } else {
        String::new()
    };
    Some(format!(
        "trees at speed: {} (factor {:.2}, share {:.2}, near {:.1} m, speed {:.1} m/s, peak {:.1} m/s); {}/{} frames active ({} ramping; {}/{} since start); \
         in {} counted frames (1 in {LOOKS}): batched {}/{} scaled ({group_pct:.1} %){scalar_part}",
        r.state,
        r.factor,
        r.eff_share,
        r.near_floor,
        r.speed_mps,
        r.peak_mps,
        r.frames_active,
        r.frames_total,
        r.frames_ramping,
        r.total_active,
        r.total_frames,
        r.counted_frames,
        r.group_scaled,
        r.group_trees,
    ))
}

/// Periodic log line reported by `render::hooks::others_lines`.
pub(crate) fn line() -> Option<String> {
    if !TREES_AT_SPEED.is_in_place() {
        return None;
    }
    let factor = f32::from_bits(FACTOR.load(Relaxed));
    let eff_share = f32::from_bits(EFF_SHARE.load(Relaxed));
    let state = if !TREES_AT_SPEED.works() {
        "held"
    } else if factor >= 1.0 {
        "active"
    } else if factor > 0.0 {
        "ramping"
    } else {
        "idle"
    };
    format_line(&Report {
        state,
        factor,
        eff_share,
        near_floor: f32::from_bits(NEAR_FLOOR.load(Relaxed)),
        speed_mps: COUNTS.last_cm_s.load(Relaxed) as f32 * 0.01,
        peak_mps: COUNTS.peak_cm_s.swap(0, Relaxed) as f32 * 0.01,
        frames_total: COUNTS.frames_total.swap(0, Relaxed),
        frames_active: COUNTS.frames_active.swap(0, Relaxed),
        frames_ramping: COUNTS.frames_ramping.swap(0, Relaxed),
        total_frames: COUNTS.total_frames.load(Relaxed),
        total_active: COUNTS.total_active.load(Relaxed),
        counted_frames: COUNTS.counted_frames.swap(0, Relaxed),
        group_trees: COUNTS.group_trees.swap(0, Relaxed),
        group_scaled: COUNTS.group_scaled.swap(0, Relaxed),
        scalar_trees: COUNTS.scalar_trees.swap(0, Relaxed),
        scalar_simpler: COUNTS.scalar_simpler.swap(0, Relaxed),
        scalar_hooked: SCALAR_HOOKED.load(Relaxed),
    })
}

unsafe fn restore_groups(base: usize, old: [usize; 3], count: usize) {
    let wrappers: [Draw; 3] = [distances::<0>, distances::<1>, distances::<2>];
    for j in (0..count).rev() {
        // SAFETY: restoring a vtable slot we just patched while the image is still idle.
        let _ = unsafe { xiaohu_native_loader::patch(base + SLOTS[j], &(wrappers[j] as usize).to_le_bytes(), &old[j].to_le_bytes()) };
    }
}

/// Attempts to hook the three standalone `call +0xB0760` sites (leaves them untouched if another tree hook already patched them).
///
/// # Safety
/// Retail image mapped at `base` and still idle.
unsafe fn install_scalar_calls(base: usize) -> bool {
    if CALL_GUARDS.iter().any(|&(at, expected)| !matches(base, at, expected)) {
        return false;
    }
    let calls: [(usize, [u8; 5], usize); 3] = [
        (CALL_ORDINARY, call_bytes(CALL_ORDINARY, SCALAR), ordinary as *const () as usize),
        (CALL_SHARED, call_bytes(CALL_SHARED, SCALAR), shared as *const () as usize),
        (CALL_RESELECT, call_bytes(CALL_RESELECT, SCALAR), reselect as *const () as usize),
    ];
    if calls.iter().any(|&(at, ref old, _)| !matches(base, at, old)) {
        return false;
    }
    for (i, &(at, old, hook)) in calls.iter().enumerate() {
        // SAFETY: call site bytes were verified above while the image is idle.
        if let Err(why) = unsafe { xiaohu_native_loader::call_site(base + at, &old, hook) } {
            tracing::warn!("the engine: trees_at_speed: scalar call site +{at:#x} skipped ({why}); restoring earlier sites");
            for &(prev_at, prev_old, _) in calls[..i].iter().rev() {
                let mut live = [0u8; 5];
                read_bytes(base + prev_at, &mut live);
                // SAFETY: rolling back partial call-site edits while the image is idle.
                let _ = unsafe { xiaohu_native_loader::patch(base + prev_at, &live, &prev_old) };
            }
            return false;
        }
    }
    true
}

/// Installs the tree-LOD speed hooks when `XIAOHU_NATIVE_TREES_AT_SPEED=1` or `trees_at_speed` takes turns.
///
/// # Safety
/// Retail image mapped at `base`, settings loaded, and no title code running yet.
pub(super) unsafe fn install(base: usize) {
    if !TREES_AT_SPEED.wanted() {
        return;
    }
    if MODELS_BY_PIXELS.is_in_place() || SHADOW_SIMPLER.is_in_place() {
        TREES_AT_SPEED.is_not("models_by_pixels or shadow_simpler already hooks the LOD selector");
        return;
    }
    if let Some(other) = CONFLICTS.into_iter().find(|&name| {
        std::env::var(name).ok().is_some_and(|raw| {
            !matches!(raw.trim().to_ascii_lowercase().as_str(), "" | "0" | "off" | "false" | "no" | "stock" | "game")
        })
    }) {
        TREES_AT_SPEED.is_not(&format!("{other} is on"));
        return;
    }
    if let Some(&(at, _)) = BASE_GUARDS.iter().find(|&&(at, expected)| !matches(base, at, expected)) {
        TREES_AT_SPEED.is_not(&format!("unexpected bytes at +{at:#x}"));
        return;
    }
    if let Some(&(at, _)) = NEIGHBORS.iter().find(|&&(at, target)| !matches(base, at, &(base + target).to_le_bytes())) {
        TREES_AT_SPEED.is_not(&format!("unexpected drawable vtable neighbor at +{at:#x}"));
        return;
    }
    let mut old = [0usize; 3];
    for (i, &slot) in SLOTS.iter().enumerate() {
        // SAFETY: verified drawable vtable slot inside mapped idle retail image.
        let cur = unsafe { ((base + slot) as *const usize).read_unaligned() };
        if cur == 0 {
            TREES_AT_SPEED.is_not(&format!("null drawable vtable slot at +{slot:#x}"));
            return;
        }
        old[i] = cur;
    }
    if old != [base + DRAW, base + DRAW, base + DRAW_ALT] {
        TREES_AT_SPEED.is_not("drawable vtable slots are already hooked or not stock");
        return;
    }

    let share = parse_clamped(std::env::var(SHARE_SWITCH).ok().as_deref(), SHARE_DEFAULT, SHARE_MIN, SHARE_MAX);
    let near = parse_clamped(std::env::var(NEAR_SWITCH).ok().as_deref(), NEAR_DEFAULT, NEAR_MIN, NEAR_MAX);
    SHARE.store(share.to_bits(), Relaxed);
    NEAR_FLOOR.store(near.to_bits(), Relaxed);
    FACTOR.store(0.0f32.to_bits(), Relaxed);
    EFF_SHARE.store(1.0f32.to_bits(), Relaxed);
    BASE.store(base, Release);

    let wrappers: [Draw; 3] = [distances::<0>, distances::<1>, distances::<2>];
    for i in 0..3 {
        DRAWS[i].store(old[i], Release);
        // SAFETY: verified drawable vtable slot in idle retail image; chains onto `DRAWS[i]`.
        if let Err(why) = unsafe { xiaohu_native_loader::patch(base + SLOTS[i], &old[i].to_le_bytes(), &(wrappers[i] as usize).to_le_bytes()) } {
            // SAFETY: restoring any earlier vtable slots while the image is still idle.
            unsafe { restore_groups(base, old, i) };
            for slot in &DRAWS {
                slot.store(0, Release);
            }
            BASE.store(0, Release);
            TREES_AT_SPEED.is_not(&format!("drawable vtable slot +{:#x}: {why}", SLOTS[i]));
            return;
        }
    }

    // SAFETY: image is still idle; chains onto `base + SCALAR` if the three standalone sites are stock.
    let scalar_ok = unsafe { install_scalar_calls(base) };
    SCALAR_HOOKED.store(scalar_ok, Release);

    let scope = if scalar_ok { "batched + standalone trees" } else { "batched trees (standalone call sites already hooked)" };
    TREES_AT_SPEED.is_there(&format!(
        "{scope} step to simpler LOD levels sooner above {ENGAGE_MPS:.0} m/s (back below {DISENGAGE_MPS:.0} m/s; target share {share:.2}, near floor {near:.1} m, \
         imposter handoff unchanged; {SHARE_SWITCH}, {NEAR_SWITCH})"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn tracker_hysteresis_ramps_softly_and_resets_on_blocks_and_pauses() {
        let mut t = Tracker::new();
        // (In steps of 50 ms: a longer gap is a pause.)
        let go = |t: &mut Tracker, from: u64, to: u64, speed: f32| (from / 50_000 + 1..=to / 50_000).map(|n| t.step(n * 50_000, speed, false)).last().unwrap();
        // First sample seeds timestamp without engaging.
        let s0 = t.step(1_000_000, 25.0, false);
        assert_eq!(s0.factor, 0.0);
        assert!(!t.engaged);

        // Below 12 m/s stays idle.
        let s1 = t.step(1_100_000, 11.9, false);
        assert_eq!(s1.factor, 0.0);
        assert!(!t.engaged);

        // Crossing 12 m/s engages and eases in over RAMP_IN_S (1.2 s), never jumping in one frame.
        let s2 = go(&mut t, 1_100_000, 1_400_000, 12.5);
        assert!(t.engaged);
        assert!((s2.factor - 0.25).abs() < 1e-4, "factor={}", s2.factor);

        // Hysteresis: dropping to 9 m/s stays engaged and keeps ramping.
        let s3 = go(&mut t, 1_400_000, 2_000_000, 9.0);
        assert!(t.engaged);
        assert!((s3.factor - 0.75).abs() < 1e-4, "factor={}", s3.factor);

        // Reaches 1.0 smoothly.
        let s4 = go(&mut t, 2_000_000, 2_400_000, 20.0);
        assert!(t.engaged);
        assert!(s4.factor > 0.999, "factor={}", s4.factor);

        // Dropping to <= 8 m/s disengages and eases out over RAMP_OUT_S (0.8 s).
        let s5 = go(&mut t, 2_400_000, 2_600_000, 7.5);
        assert!(!t.engaged);
        assert!((s5.factor - 0.75).abs() < 1e-4, "factor={}", s5.factor);

        // Sudden stop (< 1.5 m/s) uses faster ease-out without snapping in one frame.
        let s6 = go(&mut t, 2_600_000, 2_700_000, 0.5);
        assert!(!t.engaged);
        assert!((s6.factor - 0.35).abs() < 1e-4, "factor={}", s6.factor);

        // Guard (Photo Mode, cutscene, aiming, close-look, held off) resets immediately.
        let s7 = t.step(2_750_000, 25.0, true);
        assert_eq!(s7.factor, 0.0);
        assert!(!t.engaged);
        assert!(s7.blocked);

        // Pause gap (>= PAUSE_US) resets immediately.
        let _ = t.step(3_000_000, 25.0, false);
        let _ = t.step(3_300_000, 25.0, false);
        let s8 = t.step(3_300_000 + PAUSE_US, 25.0, false);
        assert_eq!(s8.factor, 0.0);
        assert!(!t.engaged);

        // NaN speed resets safely.
        let _ = t.step(4_000_000, 25.0, false);
        let _ = t.step(4_300_000, 25.0, false);
        let s9 = t.step(4_400_000, f32::NAN, false);
        assert_eq!(s9.factor, 0.0);
    }

    #[test]
    fn effective_share_smoothsteps_monotonically() {
        assert_eq!(effective_share(0.55, 0.0), 1.0);
        assert!((effective_share(0.55, 0.5) - 0.775).abs() < 1e-5);
        assert!((effective_share(0.55, 1.0) - 0.55).abs() < 1e-5);
        let mut prev = 1.0f32;
        for i in 1..=20 {
            let cur = effective_share(0.55, i as f32 / 20.0);
            assert!(cur <= prev, "step {i}: {cur} > {prev}");
            prev = cur;
        }
        assert_eq!(effective_share(0.55, f32::NAN), 1.0);
    }

    #[test]
    fn tree_ends_scales_intermediates_preserves_imposter_and_roadside_floor() {
        let orig = [20.0, 50.0, 120.0, 0.0];
        let scaled = tree_ends(orig, 2, 0.55, 14.0).unwrap();
        // Level 0: 20 * 0.55 = 11 -> floored at 14.0 m so roadside trees stay LOD0.
        assert!((scaled[0] - 14.0).abs() < 1e-5);
        // Level 1: 50 * 0.55 = 27.5 (> 14.0 + 30 * 0.35 = 24.5).
        assert!((scaled[1] - 27.5).abs() < 1e-5);
        // Level 2 (`last`): imposter handoff is untouched.
        assert_eq!(scaled[2], 120.0);
        assert_eq!(scaled[3], 0.0);

        // Tight band keeps MIN_BAND_SHARE so intermediate level cannot collapse.
        let tight = [16.0, 20.0, 90.0, 0.0];
        let tight_scaled = tree_ends(tight, 2, 0.55, 14.0).unwrap();
        assert!((tight_scaled[0] - 14.0).abs() < 1e-5);
        assert!((tight_scaled[1] - (14.0 + 4.0 * MIN_BAND_SHARE)).abs() < 1e-5);
        assert_eq!(tight_scaled[2], 90.0);

        // Invalid, single-level, non-monotonic, or unit share returns None.
        assert_eq!(tree_ends(orig, 0, 0.55, 14.0), None);
        assert_eq!(tree_ends(orig, 4, 0.55, 14.0), None);
        assert_eq!(tree_ends(orig, 2, 1.0, 14.0), None);
        assert_eq!(tree_ends([30.0, 20.0, 100.0, 0.0], 2, 0.55, 14.0), None);
        assert_eq!(tree_ends([f32::NAN, 50.0, 120.0, 0.0], 2, 0.55, 14.0), None);
    }

    #[test]
    fn clamp_fades_keeps_widths_within_half_step() {
        let ends = [14.0, 27.5, 120.0, 0.0];
        let mut fades = [10.0, 12.0, 8.0, 0.0];
        clamp_fades(&ends, &mut fades, 2);
        assert!((fades[0] - 7.0).abs() < 1e-5);
        assert!((fades[1] - 6.75).abs() < 1e-5);
        // `last` fade is untouched.
        assert_eq!(fades[2], 8.0);
    }

    #[test]
    fn tree_cache_tracks_handles_and_invalidates_on_generation_change() {
        let cache = TreeCache::<64>::new();
        let g1 = TreeCache::<64>::gen_tag(0x1000_0000, 512);
        let g2 = TreeCache::<64>::gen_tag(0x2000_0000, 512);
        assert_eq!(cache.get(0x1234, g1), None);
        cache.put(0x1234, g1, true);
        cache.put(0x5678, g1, false);
        assert_eq!(cache.get(0x1234, g1), Some(true));
        assert_eq!(cache.get(0x5678, g1), Some(false));
        // Map reload changes generation -> old entries miss cleanly.
        assert_eq!(cache.get(0x1234, g2), None);
    }

    #[test]
    fn distances_and_scalar_wrappers_scale_trees_and_leave_others_untouched() {
        thread_local! {
            static LAST_ENDS: Cell<[f32; 4]> = const { Cell::new([0.0; 4]) };
            static LAST_K: Cell<f32> = const { Cell::new(0.0) };
        }
        unsafe extern "win64" fn fake_draw(_obj: Ptr, out: *mut [f32; 4], fades: *mut f32) -> u32 {
            // SAFETY: test-owned buffers.
            unsafe {
                out.write_unaligned([24.0, 60.0, 140.0, 0.0]);
                fades.cast::<[f32; 4]>().write_unaligned([10.0, 20.0, 10.0, 0.0]);
            }
            2
        }
        unsafe extern "win64" fn fake_scalar(
            index: *mut u32,
            _fade: *mut i32,
            mesh: Ptr,
            _flags: u32,
            _shift: u32,
            last: u32,
            distance: f32,
            _forced: u32,
            _lock: u8,
            k: f32,
        ) {
            // SAFETY: test-owned ModelCopy and index pointer.
            unsafe {
                let ends = field::<[f32; 4]>(mesh, OFF_ENDS);
                LAST_ENDS.set(ends);
                LAST_K.set(k);
                index.write(pick_level(&ends, last as usize, k, distance) as u32);
            }
        }

        let counts = Counts::new();
        let fake_obj = [0u8; 0x130];
        let mut out = [0.0f32; 4];
        let mut fades = [0.0f32; 4];

        // Non-tree passes through `distances_with` untouched.
        // SAFETY: stack buffers match Draw ABI.
        let last = unsafe {
            distances_with(fake_draw, &counts, true, 0.55, 14.0, true, |_, _| false, fake_obj.as_ptr(), &mut out, fades.as_mut_ptr())
        };
        assert_eq!(last, 2);
        assert_eq!(out, [24.0, 60.0, 140.0, 0.0]);
        assert_eq!(counts.group_trees.load(Relaxed), 0);

        // Tree gets scaled intermediates + clamped fades while imposter end (140 m) stays stock.
        // SAFETY: stack buffers match Draw ABI.
        let last = unsafe {
            distances_with(fake_draw, &counts, true, 0.55, 14.0, true, |_, _| true, fake_obj.as_ptr(), &mut out, fades.as_mut_ptr())
        };
        assert_eq!(last, 2);
        assert!((out[0] - 14.0).abs() < 1e-5);
        assert!((out[1] - 33.0).abs() < 1e-5);
        assert_eq!(out[2], 140.0);
        assert!((fades[0] - 7.0).abs() < 1e-5);
        assert!((fades[1] - 9.5).abs() < 1e-5);
        assert_eq!(fades[2], 10.0);
        assert_eq!(counts.group_trees.load(Relaxed), 1);
        assert_eq!(counts.group_scaled.load(Relaxed), 1);

        // Standalone tree uses stack copy without mutating original ModelCopy and picks simpler level at 20 m.
        let mut model = ModelCopy([0u8; MODEL_SIZE]);
        // SAFETY: writing ends into test-owned 0x80-byte ModelCopy.
        unsafe { model.0.as_mut_ptr().add(OFF_ENDS).cast::<[f32; 4]>().write_unaligned([24.0, 60.0, 140.0, 0.0]) };
        let mut picked = 99u32;
        let mut fade_out = 0i32;
        // SAFETY: stack buffers match Scalar ABI.
        unsafe {
            select_with(
                fake_scalar,
                &counts,
                true,
                0.55,
                14.0,
                Some(1.0),
                |_, _, _| true,
                &mut picked,
                &mut fade_out,
                model.0.as_ptr(),
                0,
                0,
                2,
                20.0,
                0,
                0,
                fake_obj.as_ptr(),
            );
        }
        assert_eq!(picked, 1);
        assert_eq!(LAST_K.get(), 1.0);
        assert!((LAST_ENDS.get()[0] - 14.0).abs() < 1e-5);
        assert_eq!(LAST_ENDS.get()[2], 140.0);
        // Original model memory must remain untouched.
        let orig_after = unsafe { field::<[f32; 4]>(model.0.as_ptr(), OFF_ENDS) };
        assert_eq!(orig_after, [24.0, 60.0, 140.0, 0.0]);
        assert_eq!(counts.scalar_trees.load(Relaxed), 1);
        assert_eq!(counts.scalar_simpler.load(Relaxed), 1);
    }

    #[test]
    fn parses_env_values_and_formats_log_line() {
        assert_eq!(parse_clamped(None, SHARE_DEFAULT, SHARE_MIN, SHARE_MAX), SHARE_DEFAULT);
        assert_eq!(parse_clamped(Some("0.1"), SHARE_DEFAULT, SHARE_MIN, SHARE_MAX), SHARE_MIN);
        assert_eq!(parse_clamped(Some("2.0"), SHARE_DEFAULT, SHARE_MIN, SHARE_MAX), SHARE_MAX);
        assert_eq!(parse_clamped(Some("nan"), NEAR_DEFAULT, NEAR_MIN, NEAR_MAX), NEAR_DEFAULT);
        assert_eq!(parse_clamped(Some("18.5"), NEAR_DEFAULT, NEAR_MIN, NEAR_MAX), 18.5);

        let empty = Report {
            state: "idle",
            factor: 0.0,
            eff_share: 1.0,
            near_floor: 14.0,
            speed_mps: 0.0,
            peak_mps: 0.0,
            frames_total: 0,
            frames_active: 0,
            frames_ramping: 0,
            total_frames: 0,
            total_active: 0,
            counted_frames: 0,
            group_trees: 0,
            group_scaled: 0,
            scalar_trees: 0,
            scalar_simpler: 0,
            scalar_hooked: true,
        };
        assert_eq!(format_line(&empty), None);

        let active = Report {
            state: "active",
            factor: 1.0,
            eff_share: 0.55,
            near_floor: 14.0,
            speed_mps: 25.0,
            peak_mps: 27.3,
            frames_total: 120,
            frames_active: 96,
            frames_ramping: 12,
            total_frames: 240,
            total_active: 150,
            counted_frames: 6,
            group_trees: 400,
            group_scaled: 320,
            scalar_trees: 50,
            scalar_simpler: 20,
            scalar_hooked: true,
        };
        let line = format_line(&active).unwrap();
        assert!(line.contains("trees at speed: active (factor 1.00, share 0.55, near 14.0 m, speed 25.0 m/s, peak 27.3 m/s)"), "{line}");
        assert!(line.contains("96/120 frames active (12 ramping; 150/240 since start)"), "{line}");
        assert!(line.contains("batched 320/400 scaled (80.0 %), standalone 20/50 simpler (40.0 %)"), "{line}");
    }
}
