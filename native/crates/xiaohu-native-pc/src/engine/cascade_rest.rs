//! The two far maps of the sun's shadows take turns (`XIAOHU_NATIVE_PC_CASCADE_REST=1`, `XIAOHU_NATIVE_PC_CASCADE_REST_FAST=1`; both off, and in no choice: cars
//! blink with them).
//!
//! The title draws the sun's four maps anew in every frame, into one texture that stays. The two near ones reach some 11 metres from the camera, the third 40
//! and the last 160. On an RTX 4070 (2100 frames of a city drive, 2560x1440, DLSS Quality) the third takes 0.165 ms of drawing and 0.021 of culling with 515
//! draws, the last 0.095 and 0.012 with 135; the third's job is often the last of a frame's recording. Here one of the two rests in each frame, so each is
//! drawn 30 times a second at 60.
//!
//! **How.** The title can leave a map out by itself: [`PREPARE`] leaves a mask of four bits at [`MASK`], and what records a map (title+0x111c550) leaves at once
//! if its bit is not set, culling and all. If one is missing, the others are cleared one by one, each with three corners over its own quarter. The first map is
//! not ready for that: it goes to its clearing before the texture is bound. [`FIRST_NEW`] sends it the way the others go; with all four drawn nothing changes.
//!
//! **Why the shadows do not swim.** Where a map lies is worked out once a frame ([`UPDATE`]), into one of two blocks the render thread reads a frame later.
//! What the shaders get is made from that block and the camera of the moment (title+0x53393b0): the camera's way from where the map's own view stood. So a map
//! that rests gets back all that was worked out for it when it was drawn ([`Slice`]), and its shadows stay where they are in the world. The axes of the sun are
//! one set for all maps; they turn 0.002 degrees a frame, 6 mm at 160 metres.
//!
//! **What is seen.** In a map that rests, what moves has its shadow of the frame before. So one map's rest ends where the camera has gone too far since it was
//! drawn: the player's car goes with the camera, and its long shadow in a low sun reaches into the third map. [`CASCADE_REST`] lets the third rest only up to
//! walking and slow driving ([`Limits::CAREFUL`]), [`CASCADE_REST_FAST`] also at speed: that is how the run tells what the careful one gives away. A car that
//! passes by has a shadow 30 times a second either way, from 11 metres on. Where the camera turns, a map that rests lacks a strip at its edge. There the
//! shaders take the next map (they go by whether a point lies in a map), and past [`Limits::edge`] it is drawn anew.
//!
//! **Why it is off.** What moves is not only late in its shadow on the road: it is lit wrongly itself. It is drawn where it is now and asks a map that has it
//! where it was. The rear of a car that drives away from the sun has moved off from its own picture, so that picture shades it: light in the frames in which the
//! map is drawn, dark in the others. "Extra fps" had both parts in 4.3.1; a player saw it, and a film of a taxi at 30 frames a second shows it.
//!
//! **Without the blink (`XIAOHU_NATIVE_PC_CASCADE_REST_STILL=1`, `cascade_rest_still`, off by itself).** Uses [`Limits::FAST`] as `_FAST` does, but before
//! resting either far map (`2` or `3`) checks the title's live vehicle pools (`DRIVERS_POOL`, `VEHICLES_POOL`) and per-entity main-camera visibility (`VIEWED`).
//! If any visible moving vehicle overlaps that map (not wholly inside nearer fresh maps) and projects larger than `XIAOHU_NATIVE_PC_CASCADE_REST_STILL_PX`
//! output pixels (default 16), that map is drawn fresh instead (`Why::Mover`). Parked/stopped vehicles and vehicles behind the camera or occluded by buildings
//! do not block rest, and blocking one far map still lets the other rest on its own turns.
//!
//! **Last map at driving speed (`XIAOHU_NATIVE_PC_CASCADE_SPEED=1`, `cascade_speed`, off by itself).** Reads the shared smoothed camera speed
//! (`render/samplers.rs::camera_speed_mps`, already nought in cutscenes, Photo Mode, aiming, orbit, cuts and pauses). Engages above 12 m/s and disengages
//! below 8 m/s with a soft ramp (0.50 s in, 0.35 s out): rests only the last map (`3`, from ~40 m to 160 m) in every other frame and never rests map `2`
//! (avoiding the 11–40 m moving-car blink). During the ramp, verified vehicle pools relax map `3`'s pixel guard smoothly from far to near (`XIAOHU_NATIVE_PC_CASCADE_SPEED_PX`,
//! default `0` = unconditional map `3` rest at full speed, or `16..=256` to keep a floor). Composes with `cascade_rest_still` so map `2` stays mover-guarded
//! while map `3` rests every other frame at speed.
//!
//! **When not.** Never the two near maps; and none in cutscenes, for [`WARM_UP`] frames behind a cut, a jump of the clock or of the sun, another number or
//! size of maps, another texture, or frames in which the title prepared no shadows.
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, PoisonError};

use xiaohu_native_game::hooks::Function;

use super::parts::{CASCADE_RAYS_REST, CASCADE_REST, CASCADE_REST_FAST, CASCADE_REST_STILL, CASCADE_SPEED, Part};
use super::probe_rest::{CUT, PAUSE_US, TIME_JUMPS, Title};

/// `update(view, camera's viewport)`: works out where the four maps lie, for the block of the side that is being made.
const UPDATE: Function = Function {
    rva: 0x97_DB60,
    entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0xB8, 0x78, 0x2C, 0x00, 0x00],
    rip_relative: &[],
};

/// `prepare(phase)`, on the render thread: among other things which maps are drawn ([`MASK`]).
const PREPARE: Function = Function {
    rva: 0x7B_4FC0,
    entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0x28, 0x08, 0x00, 0x00],
    rip_relative: &[],
};

/// In what records a map: `test edi, edi; je <clear the whole texture>` becomes `cmp edi, ebx; jb <the same>`. `edi` is the map's number, `ebx` 1 if all are
/// drawn and else 0. Only the first map of four goes there, as before; the first of fewer binds the texture and clears its own quarter, as the others do.
const FIRST: usize = 0x111_C641;
const FIRST_WAS: [u8; 8] = [0x85, 0xFF, 0x0F, 0x84, 0x8B, 0x00, 0x00, 0x00];
const FIRST_NEW: [u8; 8] = [0x39, 0xDF, 0x0F, 0x82, 0x8B, 0x00, 0x00, 0x00];

/// What has to stand in the title for all this to be true.
const CODE: [(usize, &[u8]); 14] = [
    // `PREPARE` writes the phase's `MASK`.
    (0x7B_5171, &[0x22, 0x05, 0x63, 0x96, 0xD2, 0x07, 0x88, 0x86, 0x04, 0x4A, 0x00, 0x00]),
    // `UPDATE` reads `SIDE`.
    (0x97_DBD3, &[0x48, 0x63, 0x05, 0xB6, 0x9E, 0xBA, 0x07]),
    // `PREPARE` reads `SIDE`.
    (0x7B_5012, &[0x48, 0x63, 0x05, 0x77, 0x2A, 0xD7, 0x07]),
    // `UPDATE` reads `COUNT`.
    (0x97_DC66, &[0x8B, 0x05, 0x68, 0xFF, 0xB5, 0x07]),
    // `PREPARE` reads `HALF`.
    (0x7B_52FA, &[0x44, 0x8A, 0x05, 0x00, 0x87, 0xD2, 0x07]),
    // `UPDATE` mirrors `[block+0x2E90]`, `[block+0x2E80]` and `[block+0x3240]` into globals.
    (0x97_F646, &[0xC5, 0xF8, 0x28, 0x8E, 0x90, 0x2E, 0x00, 0x00, 0xC5, 0xF8, 0x29, 0x0D, 0x2A, 0xDB, 0xB5]),
    (0x97_F656, &[0xC5, 0xF8, 0x28, 0x8E, 0x80, 0x2E, 0x00, 0x00, 0xC5, 0xF8, 0x29, 0x0D, 0x2A, 0xDB, 0xB5]),
    (0x97_F67F, &[0xC5, 0xF8, 0x5C, 0xC1, 0xC5, 0xF8, 0x29, 0x05, 0x75, 0xDD, 0xB5]),
    // What records a map: the test of its bit (`movzx eax, byte [r14+rax+4A04h]; bt eax, ecx`).
    (0x111_C5AD, &[0x41, 0x0F, 0xB6, 0x84, 0x06, 0x04, 0x4A, 0x00, 0x00, 0x0F, 0xA3, 0xC8]),
    (FIRST, &FIRST_WAS),
    // Behind FIRST: whether all are drawn, and the quarter that is cleared if not.
    (0x111_C69D, &[0x84, 0xDB, 0x0F, 0x85]),
    // The shaders' numbers take a map's half width from the block (`vmovaps xmm9, [rsi+2E40h]`).
    (0x533_94B5, &[0xC5, 0x78, 0x28, 0x8E, 0x40, 0x2E, 0x00, 0x00]),
    // `CUT` and `TIME_JUMPS` questions shared with `probe_rest`.
    (CUT, &[0x80, 0x3D, 0x61, 0xBA, 0x73, 0x06, 0, 0x0F, 0x84, 0x03, 0xE7, 0xD7, 0x02, 0xB0, 0x01, 0xC3]),
    (TIME_JUMPS, &[0x8B, 0x05, 0x6A, 0x4B, 0x81, 0x05, 0x89, 0xC1, 0xF7, 0xD9, 0x0F, 0x48, 0xC8]),
];

/// The two blocks, one for each side, and which side the update makes just now.
const BLOCKS: usize = 0x84D_C9C0 + 0x2F50;
const BLOCK: usize = 0x3360;
const SIDE: usize = 0x852_7A90;
/// How many maps there are, and whether they are the half ones.
const COUNT: usize = 0x84D_DBD4;
const HALF: usize = 0x84D_DA01;
/// Copies the update makes of some of a block's numbers, for its own threads.
const COPIES: [usize; 3] = [0x84D_D180, 0x84D_D190, 0x84D_D400];

/// Of the phase: which maps are drawn, a bit each.
const MASK: usize = 0x4A04;
/// Of a viewport: where its camera stands in the world.
const STANDS: usize = 0xF0;

/// Of a block, for each map: one over its width and depth, the view it is drawn with, the ball it has to hold, its least and greatest places along the sun's
/// axes, half its width, a number of its depth, half its depth, the size of a point, where it ends (twice), and the border in which it goes over into the next.
const INVERSE: usize = 0x120;
const VIEWS: usize = 0x1000;
const VIEW: usize = 0x760;
const BALLS: usize = 0x2D80;
const LEAST: usize = 0x2DC0;
const MOST: usize = 0x2E00;
const HALF_WIDTH: usize = 0x2E40;
const DEPTH: usize = 0x2E80;
const HALF_DEPTH: usize = 0x2E90;
const POINT: usize = 0x2EA0;
const ENDS: usize = 0x3200;
const ENDS_DEPTH: usize = 0x3210;
const BORDER: usize = 0x3240;
/// Of a block, for all maps: the sun's axes, a number of the border, and the texture.
const SUN: usize = 0x2EF0;
const BIAS: usize = 0x3238;
const TEXTURE: usize = 0x3268;

const MAPS: usize = 4;
/// The third map; the last is behind it.
const THIRD: usize = 2;
const ALL: u8 = 0xFF;
/// So many frames are drawn whole behind everything that makes the maps anew.
const WARM_UP: u32 = 4;
/// The sun jumped if one of its axes moved by more in a frame (0.029 degrees, ~8 cm at 160 m; normal time-of-day is ~3.5e-5).
const SUN_JUMPS: f32 = 5.0e-4;
/// So many updates without a [`PREPARE`] between them, and the texture is as old as nobody knows. (The two threads may pass each other by one.)
const UNSEEN: u32 = 3;

/// Retail 1.0.2.1 image hash and the vehicle-pass digest verified before reading the vehicle pools (`fast_sim/entity_rates/parked.rs`).
const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const VEHICLE_PASS: (usize, usize, &str) = (
    0x103_2B10,
    0x103_3245,
    "72c3218feb0a63736e4b2cf6a6cf618062c4679a5afade03222a3158b3783e9e",
);
/// Vehicle pools and per-entity visibility bitmask verified by [`VEHICLE_PASS`] (`fast_sim/entity_rates/parked.rs`).
const DRIVERS_POOL: usize = 0xA21_B6A0;
const VEHICLES_POOL: usize = 0x99A_B2F0;
const VIEWED: usize = 0xAB7_5FB0;
const VEHICLE_KIND: u32 = 2;
const CAMERA_VIEW: u32 = 1;
const SECTOR: f32 = 32.0;
const FORCED_FLAG: u32 = 0x8;
const PARKED_FLAG: u32 = 0x10;
const BODY_ASLEEP: u8 = 2;
const MAX_POOL_SLOTS: u32 = 0x1_0000;
const MAX_POOL_STRIDE: u32 = 0x1_0000;

/// Output-pixel floor above which a visible moving vehicle keeps its cascade drawn fresh (`4..=128`, default [`DEFAULT_STILL_PX`]).
const STILL_PX_SWITCH: &str = "XIAOHU_NATIVE_PC_CASCADE_REST_STILL_PX";
const DEFAULT_STILL_PX: f32 = 16.0;
const MIN_STILL_PX: f32 = 4.0;
const MAX_STILL_PX: f32 = 128.0;
const DEFAULT_SCREEN: [f32; 2] = [2560.0, 1440.0];
const DEFAULT_FOV_DEG: f32 = 50.0;
/// Screen dimensions are polled once in so many updates so settings' lock is not taken each frame.
const SCREEN_POLL: u32 = 64;
/// Speed-field floor (`driver+0x64`) below which a vehicle cannot self-shadow across one frame (< 4 mm/frame at 60 fps).
const STOPPED_SPEED: f32 = 0.05;
const PARKED_SPEED: f32 = 0.10;
/// Conservative vehicle radius bounds and visible-span share (`0.75 * R` ≈ 1.88 m for a 2.5 m sedan, >= 1.5 m rear height).
const MIN_MOVER_RADIUS: f32 = 1.5;
const DEFAULT_VEHICLE_RADIUS: f32 = 3.0;
const DEFAULT_BARE_RADIUS: f32 = 3.5;
const MAX_MOVER_RADIUS: f32 = 40.0;
const VISIBLE_SPAN_OF_RADIUS: f32 = 0.75;
/// Blend margin inside cascade `m-1`'s end so a vehicle straddling the split blocks cascade `m` too.
const INNER_BLEND: f32 = 0.85;
/// Frustum-cone margin so a vehicle entering the screen edge within a frame already counts.
const FRUSTUM_MARGIN: f32 = 1.15;
/// Diagonal factor over a cascade's orthographic box half-width (`>= sqrt(2)`).
const BOX_DIAG: f32 = 1.42;

/// Camera speed thresholds for [`CASCADE_SPEED`] (m/s): engage above 12 m/s, disengage below 8 m/s.
const SPEED_ON_MPS: f32 = 12.0;
const SPEED_OFF_MPS: f32 = 8.0;
/// Soft ramp durations (seconds) into and out of driving-speed Cascade 3 rest so nothing jumps in one frame.
const SPEED_RAMP_IN_S: f32 = 0.50;
const SPEED_RAMP_OUT_S: f32 = 0.35;
/// Optional pixel floor kept for Cascade 3 at full driving speed (`0` = unconditional C3 rest at `factor == 1.0`, or `16..=256`).
const SPEED_PX_SWITCH: &str = "XIAOHU_NATIVE_PC_CASCADE_SPEED_PX";
const DEFAULT_SPEED_PX: f32 = 0.0;
const MIN_SPEED_PX: f32 = 16.0;
const MAX_SPEED_PX: f32 = 256.0;
/// Console-profile jump keeping the main screen on 3 sun cascades (`engine/small.rs` +0x980666: `jne +1Eh`).
const SUN_LAYERS_JUMP: usize = 0x98_0666;
const SUN_LAYERS_STOCK: [u8; 2] = [0x75, 0x1E];
/// Consecutive frames cascade 3 rests under [`CASCADE_RAYS_REST`] (draws 1 of 4 frames = 75 % skip).
const MAX_RAYS_C3_STREAK: u8 = 3;

/// Title component pool header (`fast_sim/entity_rates/pool.rs`).
#[repr(C)]
struct Pool {
    items: *mut u8,
    stride: u32,
    capacity: u32,
    _used: [u8; 0x18],
    states: *const u32,
    live: u32,
}

const _: () = {
    assert!(std::mem::offset_of!(Pool, capacity) == 0xC);
    assert!(std::mem::offset_of!(Pool, states) == 0x28);
    assert!(std::mem::offset_of!(Pool, live) == 0x30);
};

/// Resting rule for one far cascade (`2` or `3`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum MapPolicy {
    /// Never rest this map.
    Never,
    /// Rest this map unconditionally (within camera `way`/`edge` limits).
    Always,
    /// Rest this map unless a visible moving vehicle in it projects larger than this many output pixels.
    UnlessMover(f32),
    /// Rest this map for up to this many consecutive frames (rays-on cascade 3, unused by main-screen opaque pixels).
    Streak(u8),
}

/// Active camera limits and per-cascade resting policies for the two far maps (`[THIRD, THIRD + 1]`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Policy {
    limits: Limits,
    maps: [MapPolicy; MAPS - THIRD],
}

impl Policy {
    const fn always(limits: Limits) -> Policy {
        Policy { limits, maps: [MapPolicy::Always; MAPS - THIRD] }
    }
}

/// Snapshot of which cascade-rest parts are active on this frame.
#[derive(Clone, Copy, Debug, Default)]
struct ActiveParts {
    cutscene: bool,
    fast: bool,
    still: bool,
    speed: bool,
    careful: bool,
    rays_c3: bool,
}

/// Hysteresis + soft ramp tracker for [`CASCADE_SPEED`] (`>= 12 m/s` on, `<= 8 m/s` off).
struct SpeedGate {
    last_us: Option<u64>,
    engaged: bool,
    factor: f32,
}

impl SpeedGate {
    const fn new() -> SpeedGate {
        SpeedGate { last_us: None, engaged: false, factor: 0.0 }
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
            if speed <= SPEED_OFF_MPS {
                self.engaged = false;
            }
        } else if speed >= SPEED_ON_MPS {
            self.engaged = true;
        }
        self.factor = if self.engaged {
            (self.factor + dt_s / SPEED_RAMP_IN_S).min(1.0)
        } else {
            (self.factor - dt_s / SPEED_RAMP_OUT_S).max(0.0)
        };
        (self.factor, self.engaged)
    }
}

/// How far a map may be from what it would be in this frame and still rest.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Limits {
    /// The camera's way since the map was drawn, in metres: the third map's, and the last one's.
    way: [f32; 2],
    /// The way of what it has to hold, in parts of half its width.
    edge: f32,
}

impl Limits {
    /// 7 metres a second at 60 frames for the third map, 60 for the last.
    const CAREFUL: Limits = Limits { way: [0.12, 1.0], edge: 0.04 };
    /// As far as the last one for both.
    const FAST: Limits = Limits { way: [1.0, 1.0], edge: 0.06 };
    /// Rays-on cascade 3 (3 rested frames at up to ~40 m/s stays well within 2.5 m of its ~90 m half-width).
    const RAYS_C3: Limits = Limits { way: [1.0, 2.5], edge: 0.06 };
}

/// What a frame's choice goes by.
#[derive(Clone, Copy)]
struct Now {
    /// None: the parts are held off, or a cutscene plays.
    policy: Option<Policy>,
    /// A cut, a jump of the clock, or frames nobody drew.
    anew: bool,
    count: i32,
    half: u8,
    texture: usize,
    sun: [[f32; 4]; 3],
    /// Where the camera stands.
    stands: [f32; 3],
    /// For each map the middle of what it has to hold, and half its width.
    holds: [([f32; 3], f32); MAPS],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Why {
    ThirdRests,
    LastRests,
    /// With three maps the third rests in every other frame, or only the last map is eligible.
    NobodysTurn,
    WarmUp,
    Held,
    Anew,
    /// The camera went too far for it.
    Way,
    /// It turned too far.
    Edge,
    /// A visible moving vehicle larger than the pixel floor lies in that map.
    Mover,
    /// Camera speed is below the driving-speed threshold.
    Slow,
}
const WHYS: usize = Why::Slow as usize + 1;
static TIMES: [AtomicU64; WHYS] = [const { AtomicU64::new(0) }; WHYS];

/// Whose turn it is. (No memory of the title's is touched here.)
struct Turns {
    warm_up: u32,
    turn: bool,
    /// Consecutive frames cascade 3 has rested since it was last drawn.
    last_streak: u8,
    like: Option<(i32, u8, usize, [[f32; 4]; 3])>,
    /// Where the camera and the middle of what each map holds were when it was drawn last.
    drawn: [Option<([f32; 3], [f32; 3])>; MAPS],
}

impl Turns {
    const fn new() -> Turns {
        Turns { warm_up: WARM_UP, turn: false, last_streak: 0, like: None, drawn: [None; MAPS] }
    }

    /// The map that rests in this frame, if one does, and why it is so.
    #[cfg(test)]
    fn one(&mut self, now: &Now) -> (Option<usize>, Why) {
        self.one_with(now, |_, _| false)
    }

    /// As [`Turns::one`], asking `mover_in` for the candidate resting map and its pixel floor only after all camera and warm-up checks pass.
    fn one_with(&mut self, now: &Now, mover_in: impl FnOnce(usize, f32) -> bool) -> (Option<usize>, Why) {
        let (rests, why) = self.choose_with(now, mover_in);
        self.last_streak = if rests == Some(THIRD + 1) { self.last_streak.saturating_add(1) } else { 0 };
        for (map, drawn) in self.drawn.iter_mut().enumerate() {
            if rests != Some(map) {
                *drawn = Some((now.stands, now.holds[map].0));
            }
        }
        (rests, why)
    }

    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    fn choose_with(&mut self, now: &Now, mover_in: impl FnOnce(usize, f32) -> bool) -> (Option<usize>, Why) {
        let before = self.like.replace((now.count, now.half, now.texture, now.sun));
        let like_before = before.is_some_and(|(count, half, texture, sun)| (count, half, texture) == (now.count, now.half, now.texture) && !sun_jumped(&sun, &now.sun));
        let Some(policy) = now.policy else {
            self.warm_up = WARM_UP;
            return (None, Why::Held);
        };
        if now.anew || !like_before || !(3..=MAPS as i32).contains(&now.count) {
            self.warm_up = WARM_UP;
            return (None, Why::Anew);
        }
        if self.warm_up > 0 {
            self.warm_up -= 1;
            return (None, Why::WarmUp);
        }
        if policy.maps == [MapPolicy::Never; MAPS - THIRD] {
            return (None, Why::Slow);
        }
        let map = if policy.maps[0] == MapPolicy::Never && matches!(policy.maps[1], MapPolicy::Streak(_)) {
            THIRD + 1
        } else {
            self.turn = !self.turn;
            if self.turn { THIRD } else { THIRD + 1 }
        };
        if map >= now.count as usize {
            return (None, Why::NobodysTurn);
        }
        let map_policy = policy.maps[map - THIRD];
        if map_policy == MapPolicy::Never {
            return (None, Why::NobodysTurn);
        }
        if let MapPolicy::Streak(max_rests) = map_policy
            && self.last_streak >= max_rests
        {
            return (None, Why::NobodysTurn);
        }
        let Some((stood, held)) = self.drawn[map] else { return (None, Why::WarmUp) };
        let (holds, half_width) = now.holds[map];
        // (Written so that a number that is none draws the map.)
        if !(way(stood, now.stands) <= policy.limits.way[map - THIRD]) {
            return (None, Why::Way);
        }
        if !(way(held, holds) <= policy.limits.edge * half_width) {
            return (None, Why::Edge);
        }
        if let MapPolicy::UnlessMover(max_px) = map_policy
            && mover_in(map, max_px)
        {
            return (None, Why::Mover);
        }
        (Some(map), if map == THIRD { Why::ThirdRests } else { Why::LastRests })
    }
}

/// How far apart two places are.
fn way(from: [f32; 3], to: [f32; 3]) -> f32 {
    from.iter().zip(to).map(|(a, b)| (a - b) * (a - b)).sum::<f32>().sqrt()
}

#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn sun_jumped(was: &[[f32; 4]; 3], is: &[[f32; 4]; 3]) -> bool {
    // (The fourth number of an axis is no part of it.)
    was.iter().zip(is).any(|(was, is)| was[..3].iter().zip(&is[..3]).any(|(a, b)| !((a - b).abs() <= SUN_JUMPS)))
}

/// Camera projection needed to cull behind-camera movers and compute projected screen pixels.
#[derive(Clone, Copy, Debug)]
struct CameraView {
    stands: [f32; 3],
    /// Unit forward vector (`-back`), if consistent with `stands`.
    forward: Option<[f32; 3]>,
    /// Vertical focal length in output pixels: `screen_h / (2 * tan(fov / 2))`.
    focal_px: f32,
    /// Conservative half-diagonal frustum tangent (`tan(fov / 2) * sqrt(1 + aspect^2) * FRUSTUM_MARGIN`).
    cone_tan: f32,
}

impl CameraView {
    fn new(stands: [f32; 3], back: Option<[f32; 3]>, fov_deg: f32, screen_w: f32, screen_h: f32) -> CameraView {
        let fov = if fov_deg.is_finite() && (1.0..179.0).contains(&fov_deg) { fov_deg } else { DEFAULT_FOV_DEG };
        let half_tan = (fov.to_radians() * 0.5).tan();
        let w = if screen_w.is_finite() && screen_w > 0.0 { screen_w } else { DEFAULT_SCREEN[0] };
        let h = if screen_h.is_finite() && screen_h > 0.0 { screen_h } else { DEFAULT_SCREEN[1] };
        let aspect = (w / h).clamp(1.0, 4.0);
        let forward = back.and_then(|b| {
            let len = (b[0] * b[0] + b[1] * b[1] + b[2] * b[2]).sqrt();
            (len.is_finite() && len > 0.5).then_some([-b[0] / len, -b[1] / len, -b[2] / len])
        });
        CameraView {
            stands,
            forward,
            focal_px: h / (2.0 * half_tan),
            cone_tan: half_tan * (1.0 + aspect * aspect).sqrt() * FRUSTUM_MARGIN,
        }
    }
}

/// Spatial range of one far cascade (`2` or `3`) for deciding whether a mover gets shaded by it.
#[derive(Clone, Copy, Debug)]
struct CascadeBand {
    inner: f32,
    outer: f32,
    center: [f32; 3],
    half_max: f32,
}

/// A live moving vehicle tested against a candidate resting cascade.
#[derive(Clone, Copy, Debug)]
struct Mover {
    pos: [f32; 3],
    radius: f32,
}

fn still_px_of(said: Option<&str>) -> f32 {
    said.and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (MIN_STILL_PX..=MAX_STILL_PX).contains(v))
        .unwrap_or(DEFAULT_STILL_PX)
}

fn speed_px_of(said: Option<&str>) -> f32 {
    match said.map(str::trim) {
        None | Some("") | Some("0") => DEFAULT_SPEED_PX,
        Some(s) => s
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && (MIN_SPEED_PX..=MAX_SPEED_PX).contains(v))
            .unwrap_or(DEFAULT_SPEED_PX),
    }
}

/// Cascade 3 resting policy during [`CASCADE_SPEED`]: smoothly relaxes the pixel floor over `factor` (`0 -> 1`).
fn speed_c3_policy(still_px: f32, speed_px: f32, factor: f32, movers_ready: bool) -> MapPolicy {
    let t = factor.clamp(0.0, 1.0);
    if t <= 0.0 {
        return MapPolicy::Never;
    }
    if speed_px > 0.0 {
        if !movers_ready {
            return MapPolicy::Never;
        }
        let target = speed_px.max(still_px);
        return MapPolicy::UnlessMover(still_px + (target - still_px) * t);
    }
    if t >= 1.0 {
        return MapPolicy::Always;
    }
    if !movers_ready {
        return MapPolicy::Never;
    }
    MapPolicy::UnlessMover(still_px / (1.0 - t).max(1e-4))
}

fn resolve_policy(active: ActiveParts, factor: f32, still_px: f32, speed_px: f32, movers_ready: bool) -> Option<Policy> {
    if active.cutscene {
        return None;
    }
    if active.fast {
        return Some(Policy::always(Limits::FAST));
    }
    let still_ok = active.still && movers_ready;
    if active.rays_c3 {
        let c2 = if still_ok {
            MapPolicy::UnlessMover(still_px)
        } else if active.careful {
            MapPolicy::Always
        } else {
            MapPolicy::Never
        };
        let limits = if active.careful && !still_ok {
            Limits { way: [Limits::CAREFUL.way[0], Limits::RAYS_C3.way[1]], edge: Limits::CAREFUL.edge }
        } else {
            Limits::RAYS_C3
        };
        return Some(Policy { limits, maps: [c2, MapPolicy::Streak(MAX_RAYS_C3_STREAK)] });
    }
    if still_ok && active.speed {
        let c3 = if factor > 0.0 {
            speed_c3_policy(still_px, speed_px, factor, true)
        } else {
            MapPolicy::UnlessMover(still_px)
        };
        return Some(Policy { limits: Limits::FAST, maps: [MapPolicy::UnlessMover(still_px), c3] });
    }
    if still_ok {
        return Some(Policy { limits: Limits::FAST, maps: [MapPolicy::UnlessMover(still_px); MAPS - THIRD] });
    }
    if active.speed {
        let c2 = if active.careful { MapPolicy::Always } else { MapPolicy::Never };
        let c3 = if factor > 0.0 {
            speed_c3_policy(still_px, speed_px, factor, movers_ready)
        } else if active.careful {
            MapPolicy::Always
        } else {
            MapPolicy::Never
        };
        let limits = if active.careful { Limits::CAREFUL } else { Limits::FAST };
        return Some(Policy { limits, maps: [c2, c3] });
    }
    active.careful.then_some(Policy::always(Limits::CAREFUL))
}

fn is_driver_still(speed: f32, flags_14: u32, asleep: bool) -> bool {
    speed.is_finite() && (speed < STOPPED_SPEED || (speed < PARKED_SPEED && flags_14 & PARKED_FLAG != 0 && asleep))
}

fn valid_ends(ends: [f32; MAPS]) -> bool {
    ends.iter().all(|e| e.is_finite()) && ends[0] >= 1.0 && ends[1] > ends[0] && ends[2] > ends[1] && ends[3] > ends[2] && ends[3] <= 2000.0
}

fn cascade_band(map: usize, stands: [f32; 3], holds: [([f32; 3], f32); MAPS], half_max: [f32; MAPS], ends: [f32; MAPS]) -> CascadeBand {
    let (inner, outer) = if valid_ends(ends) {
        (ends[map - 1] * INNER_BLEND, ends[map])
    } else {
        // Fallback when `ENDS` is not in world metres: guaranteed radius around the camera covered by nearer spheres.
        let inner = (0..map)
            .map(|k| {
                let d = way(stands, holds[k].0);
                if d.is_finite() && holds[k].1.is_finite() { (holds[k].1 - d).max(0.0) } else { 0.0 }
            })
            .fold(0.0f32, f32::max)
            * INNER_BLEND;
        (inner, f32::INFINITY)
    };
    CascadeBand { inner, outer, center: holds[map].0, half_max: half_max[map] }
}

/// Whether `mover` is in view, overlaps `band` (not wholly inside nearer fresh cascades), and projects larger than `max_px` output pixels.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn mover_blocks_cascade(mover: Mover, view: &CameraView, band: &CascadeBand, max_px: f32) -> bool {
    if !mover.pos.iter().all(|v| v.is_finite()) || !mover.radius.is_finite() || mover.radius <= 0.0 {
        return false;
    }
    let to = [mover.pos[0] - view.stands[0], mover.pos[1] - view.stands[1], mover.pos[2] - view.stands[2]];
    let dist2 = to[0] * to[0] + to[1] * to[1] + to[2] * to[2];
    let dist = dist2.sqrt();
    if dist + mover.radius < band.inner || dist - mover.radius > band.outer {
        return false;
    }
    if band.half_max.is_finite() && band.half_max > 0.0 && band.center.iter().all(|v| v.is_finite()) && way(mover.pos, band.center) > band.half_max * BOX_DIAG + mover.radius {
        return false;
    }
    if let Some(fwd) = view.forward {
        let z_cam = to[0] * fwd[0] + to[1] * fwd[1] + to[2] * fwd[2];
        if z_cam + mover.radius < 0.0 {
            return false;
        }
        let lat2 = (dist2 - z_cam * z_cam).max(0.0);
        let allowed = z_cam.max(0.0) * view.cone_tan + mover.radius;
        if lat2 > allowed * allowed {
            return false;
        }
    }
    let d_near = (dist - mover.radius).max(0.5);
    let px = mover.radius * VISIBLE_SPAN_OF_RADIUS * view.focal_px / d_near;
    !(px <= max_px)
}

/// Checks whether vehicle entity `id` is marked visible in the main camera by the title's `VIEWED` bitmask.
///
/// # Safety
/// `marks` is null or points to the title's vehicle visibility bitfield of at least `0x2_0000 / 8` dwords.
unsafe fn is_viewed(marks: *const u32, id: u32) -> bool {
    if marks.is_null() || (id >> 17) & 0x1F != VEHICLE_KIND {
        return true;
    }
    let index = id as usize & 0x1_FFFF;
    // SAFETY: by contract; index / 8 < 0x4000.
    let word = unsafe { marks.add(index / 8).read_volatile() };
    ((word >> ((index % 8) * 4)) & CAMERA_VIEW) != 0
}

/// Scans one vehicle pool (`driven = true`: `DRIVERS_POOL`, `false`: `VEHICLES_POOL`) and returns `true` on the first blocking mover.
///
/// # Safety
/// `pool` is null or points to a live title [`Pool`] on the update thread; `marks` meets [`is_viewed`]'s contract.
unsafe fn scan_pool(pool: *const Pool, marks: *const u32, driven: bool, view: &CameraView, band: &CascadeBand, max_px: f32) -> bool {
    let addr = pool as usize;
    if addr < 0x1_0000 || addr & 7 != 0 {
        return false;
    }
    // SAFETY: by contract; validated aligned non-null pool pointer on the update thread.
    let (items, stride, capacity, states, live) = unsafe {
        let p = &*pool;
        (p.items, p.stride, p.capacity, p.states, p.live)
    };
    if items.is_null() || states.is_null() || stride == 0 || stride > MAX_POOL_STRIDE {
        return false;
    }
    let slots = capacity.min(MAX_POOL_SLOTS) as usize;
    for slot in 0..slots {
        // SAFETY: `slot < capacity` and `states` holds `capacity` entries.
        if (unsafe { !states.add(slot).read_volatile() } & live) != 0 {
            continue;
        }
        // SAFETY: `slot < capacity` and each slot is `stride` bytes.
        let item = unsafe { items.add(slot * stride as usize) };
        let entity = (unsafe { item.add(8).cast::<usize>().read_unaligned() } & !15) as *const u8;
        if (entity as usize) < 0x1_0000 {
            continue;
        }
        // SAFETY: verified live vehicle entity layout (`VEHICLE_PASS`).
        let id = unsafe { entity.add(0x9C).cast::<u32>().read_unaligned() };
        if !unsafe { is_viewed(marks, id) } {
            continue;
        }
        let body = unsafe { entity.add(0x38).cast::<*const u8>().read_unaligned() };
        let asleep = (body as usize) < 0x1_0000 || unsafe { body.add(0x156).read_volatile() } == BODY_ASLEEP;
        let radius = if driven {
            let flags_10 = unsafe { item.add(0x10).cast::<u32>().read_unaligned() };
            let speed = unsafe { item.add(0x64).cast::<f32>().read_unaligned() };
            let flags_14 = unsafe { item.add(0x14).cast::<u32>().read_unaligned() };
            if flags_10 & FORCED_FLAG == 0 && is_driver_still(speed, flags_14, asleep) {
                continue;
            }
            let reach = unsafe { item.add(0x4C).cast::<f32>().read_unaligned() };
            if reach.is_finite() && reach > 0.0 { reach.clamp(MIN_MOVER_RADIUS, MAX_MOVER_RADIUS) } else { DEFAULT_VEHICLE_RADIUS }
        } else {
            if asleep {
                continue;
            }
            DEFAULT_BARE_RADIUS
        };
        // SAFETY: entity local position (`+0x70`) and 32 m sector coordinates (`+0x7C`).
        let (within, sector) = unsafe { (entity.add(0x70).cast::<[f32; 3]>().read_unaligned(), entity.add(0x7C).cast::<[i16; 2]>().read_unaligned()) };
        let pos = [within[0] + f32::from(sector[0]) * SECTOR, within[1] + f32::from(sector[1]) * SECTOR, within[2]];
        if mover_blocks_cascade(Mover { pos, radius }, view, band, max_px) {
            return true;
        }
    }
    false
}

/// Whether any visible moving vehicle in the title's pools blocks resting `band`.
///
/// # Safety
/// Called on the update thread after [`MOVERS_READY`] confirmed [`VEHICLE_PASS`].
unsafe fn has_visible_mover(title: Title, view: &CameraView, band: &CascadeBand, max_px: f32) -> bool {
    // SAFETY: verified by `VEHICLE_PASS` at install.
    let (marks, drivers, vehicles) = unsafe {
        let marks = ((title.0 + VIEWED + VEHICLE_KIND as usize * 16) as *const *const u32).read_volatile();
        let drivers = ((title.0 + DRIVERS_POOL) as *const *const Pool).read_volatile();
        let vehicles = ((title.0 + VEHICLES_POOL) as *const *const Pool).read_volatile();
        (marks, drivers, vehicles)
    };
    // SAFETY: pools and visibility bitfield owned by the title's update thread.
    unsafe { scan_pool(drivers, marks, true, view, band, max_px) || scan_pool(vehicles, marks, false, view, band, max_px) }
}

/// Output resolution cached every [`SCREEN_POLL`] frames so settings' lock stays off the hot path.
fn screen_size() -> [f32; 2] {
    if SCREEN_TICK.fetch_add(1, Relaxed).is_multiple_of(SCREEN_POLL)
        && let Some((w, h)) = crate::settings::output()
        && w > 0
        && h > 0
    {
        SCREEN_SIZE.store(u64::from(w) | (u64::from(h) << 32), Relaxed);
    }
    let packed = SCREEN_SIZE.load(Relaxed);
    if packed == 0 {
        DEFAULT_SCREEN
    } else {
        [(packed & 0xFFFF_FFFF) as u32 as f32, (packed >> 32) as u32 as f32]
    }
}

/// All that a block has for one map alone.
struct Slice {
    view: [u8; VIEW],
    /// [`FOURS`].
    fours: [[f32; 4]; 5],
    /// [`ONES`].
    ones: [f32; 6],
}
/// What has four numbers for each map, and what has one.
const FOURS: [usize; 5] = [INVERSE, BALLS, LEAST, MOST, HALF_WIDTH];
const ONES: [usize; 6] = [DEPTH, HALF_DEPTH, POINT, ENDS, ENDS_DEPTH, BORDER];

impl Slice {
    /// # Safety
    /// `block` is the side the update makes, on its thread; `map` is below [`MAPS`].
    unsafe fn of(block: usize, map: usize) -> Slice {
        // SAFETY: by contract; all places lie in the block.
        unsafe {
            Slice {
                view: ((block + VIEWS + map * VIEW) as *const [u8; VIEW]).read(),
                fours: FOURS.map(|at| ((block + at + map * 16) as *const [f32; 4]).read()),
                ones: ONES.map(|at| ((block + at + map * 4) as *const f32).read()),
            }
        }
    }

    /// # Safety
    /// As [`Slice::of`].
    unsafe fn goes_back(&self, block: usize, map: usize) {
        // SAFETY: by contract; all places lie in the block.
        unsafe {
            ((block + VIEWS + map * VIEW) as *mut [u8; VIEW]).write(self.view);
            for (at, four) in FOURS.iter().zip(self.fours) {
                ((block + at + map * 16) as *mut [f32; 4]).write(four);
            }
            for (at, one) in ONES.iter().zip(self.ones) {
                ((block + at + map * 4) as *mut f32).write(one);
            }
        }
    }
}

struct State {
    turns: Turns,
    /// Of the third map and the last, as each was drawn last.
    slices: [Option<Slice>; MAPS - THIRD],
    speed: SpeedGate,
    prepared: u32,
    unseen: u32,
}

static STATE: Mutex<State> = Mutex::new(State { turns: Turns::new(), slices: [const { None }; MAPS - THIRD], speed: SpeedGate::new(), prepared: 0, unseen: 0 });
static BASE: AtomicUsize = AtomicUsize::new(0);
static UPDATES: AtomicUsize = AtomicUsize::new(0);
static PREPARES: AtomicUsize = AtomicUsize::new(0);
/// Which maps are drawn, from the update to the render thread, for each side.
static DRAWS: [AtomicU8; 2] = [const { AtomicU8::new(ALL) }; 2];
static PREPARED: AtomicU32 = AtomicU32::new(0);
static MOVERS_READY: AtomicBool = AtomicBool::new(false);
static STILL_PX: AtomicU32 = AtomicU32::new(DEFAULT_STILL_PX.to_bits());
static SPEED_PX: AtomicU32 = AtomicU32::new(DEFAULT_SPEED_PX.to_bits());
static SCREEN_SIZE: AtomicU64 = AtomicU64::new(0);
static SCREEN_TICK: AtomicU32 = AtomicU32::new(0);
/// Periodic speed-mode diagnostics since the last log line: fast frames, C3 rests at speed, peak speed (cm/s).
static SPEED_FRAMES: AtomicU64 = AtomicU64::new(0);
static SPEED_C3_RESTS: AtomicU64 = AtomicU64::new(0);
static SPEED_PEAK_CM_S: AtomicU64 = AtomicU64::new(0);
static RAYS_C3_RESTS: AtomicU64 = AtomicU64::new(0);

fn active_parts() -> ActiveParts {
    let goes = |part: &Part| part.is_in_place() && part.works();
    ActiveParts {
        cutscene: crate::script_watch::cutscene_plays(),
        fast: goes(&CASCADE_REST_FAST),
        still: goes(&CASCADE_REST_STILL),
        speed: goes(&CASCADE_SPEED),
        careful: goes(&CASCADE_REST),
        rays_c3: goes(&CASCADE_RAYS_REST) && crate::render::finds_with_rays(),
    }
}

/// What the update copies of the border: for each map one less twice the number of all and its own.
fn border(all: f32, own: [f32; 4]) -> [f32; 4] {
    own.map(|own| 1.0 - (all + all + own))
}

unsafe extern "system" fn update(view: usize, camera: usize) {
    // SAFETY: the title's function with its own arguments.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, usize)>(UPDATES.load(Acquire))(view, camera) };
    if camera == 0 {
        return;
    }
    let title = Title(BASE.load(Acquire));
    let active = active_parts();
    let movers_ready = MOVERS_READY.load(Acquire);
    let (screen, stance) = if movers_ready && !active.cutscene && !active.fast && (active.still || active.speed) {
        (screen_size(), super::camera_place::stance_now())
    } else {
        (DEFAULT_SCREEN, None)
    };
    let (now_us, speed_mps, speed_guarded) = if active.speed {
        (
            super::beats::now_us(),
            crate::render::samplers::camera_speed_mps(),
            super::is_looked_at_closely() || super::is_aiming(),
        )
    } else {
        (0, 0.0, false)
    };
    // SAFETY: the update's thread, behind its own function, which has just read and written all of these: its side's block is nobody else's until the sides
    // change, and the render thread reads the other one.
    let (side, block, anew, count, half, texture, sun, stands, holds, half_max, ends) = unsafe {
        let side = (title.read::<i32>(SIDE) & 1) as usize;
        let block = title.0 + BLOCKS + side * BLOCK;
        let four = |at: usize, map: usize| ((block + at + map * 16) as *const [f32; 4]).read();
        let mut half_max = [0.0f32; MAPS];
        let holds = std::array::from_fn(|map| {
            let ([x, y, z, _], [across, up, ..]) = (four(BALLS, map), four(HALF_WIDTH, map));
            half_max[map] = across.max(up);
            ([x, y, z], across.min(up))
        });
        let ends = ((block + ENDS) as *const [f32; MAPS]).read();
        (
            side,
            block,
            title.says(CUT) || title.says(TIME_JUMPS),
            title.read::<i32>(COUNT),
            title.read::<u8>(HALF),
            ((block + TEXTURE) as *const usize).read(),
            ((block + SUN) as *const [[f32; 4]; 3]).read(),
            ((camera + STANDS) as *const [f32; 3]).read(),
            holds,
            half_max,
            ends,
        )
    };
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let state = &mut *state;
    let prepared = PREPARED.load(Acquire);
    state.unseen = if prepared == state.prepared { state.unseen.saturating_add(1) } else { 0 };
    state.prepared = prepared;
    let anew = anew || state.unseen >= UNSEEN;
    let (factor, speed_engaged) = if active.speed {
        state.speed.step(now_us, speed_mps, active.cutscene || speed_guarded || anew)
    } else {
        state.speed.reset();
        (0.0, false)
    };
    let still_px = f32::from_bits(STILL_PX.load(Relaxed));
    let speed_px = f32::from_bits(SPEED_PX.load(Relaxed));
    let policy = resolve_policy(active, factor, still_px, speed_px, movers_ready);
    let now = Now { policy, anew, count, half, texture, sun, stands, holds };
    let (rests, why) = state.turns.one_with(&now, |map, max_px| {
        if !movers_ready {
            return true;
        }
        let (back, fov) = stance
            .filter(|&(_, place, _)| way(place, now.stands) < 1.0)
            .map_or((None, DEFAULT_FOV_DEG), |(back, _, fov)| (Some(back), fov));
        let cam = CameraView::new(now.stands, back, fov, screen[0], screen[1]);
        let band = cascade_band(map, now.stands, now.holds, half_max, ends);
        // SAFETY: `movers_ready` requires `MOVERS_READY`, verified at install on this update thread.
        unsafe { has_visible_mover(title, &cam, &band, max_px) }
    });
    let mut draws = ALL;
    for (map, slice) in (THIRD..MAPS).zip(&mut state.slices) {
        // (A map that rests was drawn before, and its slice was taken then.)
        match slice {
            Some(slice) if rests == Some(map) => {
                // SAFETY: as above.
                unsafe { slice.goes_back(block, map) };
                draws &= !(1 << map);
            }
            // SAFETY: as above.
            _ => *slice = Some(unsafe { Slice::of(block, map) }),
        }
    }
    if draws != ALL {
        // SAFETY: as above; the update's own copies, made by it on this thread a moment ago.
        unsafe {
            title.write(COPIES[0], ((block + HALF_DEPTH) as *const [f32; 4]).read());
            title.write(COPIES[1], ((block + DEPTH) as *const [f32; 4]).read());
            title.write(COPIES[2], border(((block + BIAS) as *const f32).read(), ((block + BORDER) as *const [f32; 4]).read()));
        }
    }
    DRAWS[side].store(draws, Release);
    TIMES[why as usize].fetch_add(1, Relaxed);
    if active.rays_c3 && rests == Some(THIRD + 1) {
        RAYS_C3_RESTS.fetch_add(1, Relaxed);
    }
    if active.speed {
        if !active.cutscene && !speed_guarded && speed_mps.is_finite() {
            SPEED_PEAK_CM_S.fetch_max((speed_mps.max(0.0) * 100.0) as u64, Relaxed);
        }
        if speed_engaged || factor > 0.0 {
            SPEED_FRAMES.fetch_add(1, Relaxed);
            if rests == Some(THIRD + 1) {
                SPEED_C3_RESTS.fetch_add(1, Relaxed);
            }
        }
    }
}

unsafe extern "system" fn prepare(phase: usize) {
    // SAFETY: the title's function with its own argument.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize)>(PREPARES.load(Acquire))(phase) };
    let title = Title(BASE.load(Acquire));
    // SAFETY: the title's own number, which the function has just read: the render thread has the other side.
    let side = ((unsafe { title.read::<i32>(SIDE) } ^ 1) & 1) as usize;
    PREPARED.fetch_add(1, Release);
    // (Taken, not read: should this come twice for one update, all maps are drawn with the views they have.)
    let draws = DRAWS[side].swap(ALL, AcqRel);
    if draws != ALL {
        let mask = (phase + MASK) as *mut u8;
        // SAFETY: the function has just written this byte; the recording threads, which read it, get their jobs later.
        unsafe { mask.write(mask.read() & draws) };
    }
}

fn said(times: [u64; WHYS], speed_frames: u64, speed_c3_rests: u64, peak_cm_s: u64, show_speed: bool, rays_c3_rests: u64, show_rays_c3: bool) -> Option<String> {
    let frames: u64 = times.iter().sum();
    let of = |why: Why| times[why as usize];
    (frames > of(Why::Held)).then(|| {
        let speed = if show_speed || speed_frames > 0 {
            format!(
                "; at speed (peak {:.1} m/s): {speed_c3_rests} last-map rests in {speed_frames} fast frames",
                peak_cm_s as f64 / 100.0
            )
        } else {
            String::new()
        };
        let rays = if show_rays_c3 || rays_c3_rests > 0 {
            format!("; with rays (3 of 4): {rays_c3_rests} last-map rests")
        } else {
            String::new()
        };
        format!(
            "the sun's far shadow maps: in {frames} frames the third rested {} times and the last {}; both were drawn in {} for the camera's way, in {} for its turning, in {} for a moving vehicle, in {} below driving speed, in {} behind a cut or another sun, in {} as it was nobody's turn, in {} held off{speed}{rays}",
            of(Why::ThirdRests),
            of(Why::LastRests),
            of(Why::Way),
            of(Why::Edge),
            of(Why::Mover),
            of(Why::Slow),
            of(Why::Anew) + of(Why::WarmUp),
            of(Why::NobodysTurn),
            of(Why::Held)
        )
    })
}

/// For the log: how often which map rested since the last time, and what kept them from it.
pub(crate) fn line() -> Option<String> {
    said(
        std::array::from_fn(|why| TIMES[why].swap(0, Relaxed)),
        SPEED_FRAMES.swap(0, Relaxed),
        SPEED_C3_RESTS.swap(0, Relaxed),
        SPEED_PEAK_CM_S.swap(0, Relaxed),
        CASCADE_SPEED.is_in_place(),
        RAYS_C3_RESTS.swap(0, Relaxed),
        CASCADE_RAYS_REST.is_in_place(),
    )
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let mut wanted: Vec<&Part> = [&CASCADE_REST, &CASCADE_REST_FAST].into_iter().filter(|part| part.wanted()).collect();
    let still_wanted = CASCADE_REST_STILL.wanted();
    let speed_wanted = CASCADE_SPEED.wanted();
    let rays_c3_wanted = CASCADE_RAYS_REST.wanted();
    let still_px = still_px_of(std::env::var(STILL_PX_SWITCH).ok().as_deref());
    let speed_px = speed_px_of(std::env::var(SPEED_PX_SWITCH).ok().as_deref());
    let movers_ok = if still_wanted || speed_wanted {
        if crate::title::BUILD != RETAIL_BUILD {
            if still_wanted {
                CASCADE_REST_STILL.is_not("not retail build 1.0.2.1");
            }
            false
        } else {
            // SAFETY: code of the verified retail image mapped at `base`, by contract.
            let pass = unsafe { std::slice::from_raw_parts((base + VEHICLE_PASS.0) as *const u8, VEHICLE_PASS.1 - VEHICLE_PASS.0) };
            if blake3::hash(pass).to_hex().as_str() == VEHICLE_PASS.2 {
                true
            } else {
                if still_wanted {
                    CASCADE_REST_STILL.is_not("the vehicle pass is not the code expected");
                }
                false
            }
        }
    } else {
        false
    };
    if still_wanted && movers_ok {
        wanted.push(&CASCADE_REST_STILL);
    }
    if speed_wanted {
        if speed_px > 0.0 && !movers_ok {
            CASCADE_SPEED.is_not("XIAOHU_NATIVE_PC_CASCADE_SPEED_PX needs the verified retail vehicle pass");
        } else {
            wanted.push(&CASCADE_SPEED);
        }
    }
    // SAFETY: code of the program mapped at `base`, by contract.
    let is = |at: usize, code: &[u8]| unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) == code };
    if rays_c3_wanted {
        if !crate::render::finds_with_rays() {
            CASCADE_RAYS_REST.is_not("ray tracing is off, so the main screen may read the last sun shadow map");
        } else if !is(SUN_LAYERS_JUMP, &SUN_LAYERS_STOCK) {
            CASCADE_RAYS_REST.is_not("the 3-layer main-screen jump (+0x980666) was changed, so the main screen may read the last map");
        } else {
            wanted.push(&CASCADE_RAYS_REST);
        }
    }
    if wanted.is_empty() {
        return;
    }
    let not = |why: &str| wanted.iter().for_each(|part| part.is_not(why));
    if let Some((at, _)) = CODE.iter().find(|(at, code)| !is(*at, code)) {
        return not(&format!("+{at:#x} is not the code expected"));
    }
    BASE.store(base, Release);
    STILL_PX.store(still_px.to_bits(), Release);
    SPEED_PX.store(speed_px.to_bits(), Release);
    MOVERS_READY.store(movers_ok, Release);
    // (In this order each that is in place alone changes nothing: with all maps drawn the first goes where it went, and without `update` none rests.)
    // SAFETY: by contract; the bytes are compared, and each function of ours has the signature of the one it stands before.
    let done = unsafe {
        super::change(base, FIRST, &FIRST_WAS, &FIRST_NEW, "the clearing of the sun's first map")
            .and_then(|()| super::before(base, &PREPARE, prepare as *const () as usize, &PREPARES, "which of the sun's maps are drawn"))
            .and_then(|()| super::before(base, &UPDATE, update as *const () as usize, &UPDATES, "where the sun's maps lie"))
    };
    match done {
        Ok(()) => {
            for part in &wanted {
                if std::ptr::eq(*part, &CASCADE_REST) {
                    part.is_there("the two far maps of the sun's shadows take turns, the nearer of them at low speed");
                } else if std::ptr::eq(*part, &CASCADE_REST_FAST) {
                    part.is_there("the two far maps of the sun's shadows take turns, at speed too");
                } else if std::ptr::eq(*part, &CASCADE_REST_STILL) {
                    part.is_there(&format!(
                        "the two far maps of the sun's shadows take turns at speed when no visible moving vehicle over {still_px:.0} px lies in that map"
                    ));
                } else if std::ptr::eq(*part, &CASCADE_RAYS_REST) {
                    part.is_there(
                        "with ray tracing on, the sun's last shadow map (used by ray hits and far fog alone) rests 3 of 4 frames"
                    );
                } else {
                    let guard = if speed_px > 0.0 {
                        format!(" (guarding movers over {speed_px:.0} px)")
                    } else {
                        String::new()
                    };
                    part.is_there(&format!(
                        "the sun's last shadow map (from 40 m) rests in every other frame above {SPEED_ON_MPS:.0} m/s and returns below {SPEED_OFF_MPS:.0} m/s{guard}"
                    ));
                }
            }
        }
        Err(e) => {
            MOVERS_READY.store(false, Release);
            not(&e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUN_AT: [[f32; 4]; 3] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];

    fn now(x: f32) -> Now {
        let holds = [(3.0, 2.0), (8.0, 6.0), (30.0, 25.0), (100.0, 90.0)].map(|(ahead, half)| ([x + ahead, 0.0, 0.0], half));
        Now { policy: Some(Policy::always(Limits::CAREFUL)), anew: false, count: 4, half: 0, texture: 7, sun: SUN_AT, stands: [x, 0.0, 0.0], holds }
    }

    /// Turns that are warm, at 0.
    fn warm() -> Turns {
        let mut turns = Turns::new();
        assert_eq!(turns.one(&now(0.0)).1, Why::Anew);
        for _ in 0..WARM_UP {
            assert_eq!(turns.one(&now(0.0)), (None, Why::WarmUp));
        }
        turns
    }

    #[test]
    fn the_two_far_maps_take_turns_and_never_rest_twice_running() {
        let mut turns = warm();
        let rested: Vec<_> = (0..8).map(|n| turns.one(&now(n as f32 * 0.02)).0).collect();
        assert_eq!(rested, [Some(2), Some(3), Some(2), Some(3), Some(2), Some(3), Some(2), Some(3)]);
    }

    #[test]
    fn with_three_maps_the_third_rests_in_every_other_frame_and_with_two_none() {
        let with = |count: i32| {
            let mut turns = Turns::new();
            (0..WARM_UP + 5).map(|_| turns.one(&Now { count, ..now(0.0) }).0).skip(WARM_UP as usize + 1).collect::<Vec<_>>()
        };
        assert_eq!(with(3), [Some(2), None, Some(2), None]);
        assert_eq!(with(2), [None; 4]);
    }

    #[test]
    fn at_speed_the_third_map_rests_only_with_the_fast_part() {
        // 0.3 metres a frame: 18 metres a second at 60 frames.
        let drive = |limits: Limits| {
            let mut turns = warm();
            (1..=4).map(|n| turns.one(&Now { policy: Some(Policy::always(limits)), ..now(n as f32 * 0.3) })).collect::<Vec<_>>()
        };
        assert_eq!(drive(Limits::CAREFUL), [(None, Why::Way), (Some(3), Why::LastRests), (None, Why::Way), (Some(3), Why::LastRests)]);
        assert_eq!(drive(Limits::FAST).iter().map(|one| one.0).collect::<Vec<_>>(), [Some(2), Some(3), Some(2), Some(3)]);
        // And past every limit both are drawn.
        let mut turns = warm();
        assert!((1..=4).all(|n| turns.one(&Now { policy: Some(Policy::always(Limits::FAST)), ..now(n as f32 * 1.5) }) == (None, Why::Way)));
    }

    #[test]
    fn a_map_that_would_lack_a_wide_strip_is_drawn() {
        let mut turns = warm();
        // The camera stands and turns: what the third map holds goes aside by 2 metres of 25, what the last one holds by 2 of 90.
        let turned = |aside: f32| {
            let mut now = now(0.0);
            now.holds.iter_mut().for_each(|(middle, _)| middle[1] = aside);
            now
        };
        assert_eq!(turns.one(&turned(2.0)), (None, Why::Edge));
        assert_eq!(turns.one(&turned(4.0)), (Some(3), Why::LastRests));
        // It is measured from where the map was drawn last, not from the frame before.
        assert_eq!(turns.one(&turned(4.5)), (Some(2), Why::ThirdRests));
        let broken = Now { stands: [f32::NAN; 3], ..turned(4.5) };
        assert_eq!(turns.one(&broken), (None, Why::Way));
    }

    #[test]
    fn what_makes_the_maps_anew_draws_all_and_a_while_longer() {
        let sun = [[0.99, 0.14, 0.0, 0.0], [-0.14, 0.99, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
        for other in [Now { anew: true, ..now(0.0) }, Now { half: 1, ..now(0.0) }, Now { texture: 8, ..now(0.0) }, Now { sun, ..now(0.0) }] {
            let mut turns = warm();
            assert_eq!(turns.one(&now(0.0)).0, Some(2));
            assert_eq!(turns.one(&other), (None, Why::Anew));
            // (What it is like now stays.)
            let after = Now { anew: false, ..other };
            assert!((0..WARM_UP).all(|_| turns.one(&after) == (None, Why::WarmUp)));
            assert!(turns.one(&after).0.is_some());
        }
        let mut turns = warm();
        assert_eq!(turns.one(&Now { policy: None, ..now(0.0) }), (None, Why::Held));
        assert!((0..WARM_UP).all(|_| turns.one(&now(0.0)) == (None, Why::WarmUp)));
        // The sun's own way in a frame is no jump.
        let mut a_little = SUN_AT;
        a_little[0][1] = 4.0e-5;
        assert!(!sun_jumped(&SUN_AT, &a_little) && sun_jumped(&SUN_AT, &sun));
    }

    #[test]
    fn a_slice_comes_back_to_its_own_map_and_touches_no_other() {
        let mut block: Vec<u128> = (0..BLOCK as u128 / 16).map(|n| n * 0x0101_0101_0101_0101).collect();
        let was = block.clone();
        let at = block.as_mut_ptr() as usize;
        // SAFETY: a block of our own of the title's size.
        unsafe {
            let slice = Slice::of(at, 2);
            block.fill(0);
            slice.goes_back(at, 2);
        }
        let (was, is) = (bytes(&was), bytes(&block));
        let of_map = |map: usize| {
            let mut places = vec![(VIEWS + map * VIEW, VIEW)];
            places.extend(FOURS.iter().map(|at| (at + map * 16, 16)));
            places.extend(ONES.iter().map(|at| (at + map * 4, 4)));
            places
        };
        let ours = of_map(2);
        for (n, (was, is)) in was.iter().zip(is).enumerate() {
            let in_it = ours.iter().any(|(from, long)| (*from..from + long).contains(&n));
            assert_eq!(is, if in_it { *was } else { 0 }, "{n:#x}");
        }
        // No two maps share a byte, and all of them lie in front of what is of no map.
        let mut all: Vec<_> = (0..MAPS).flat_map(of_map).collect();
        all.sort_unstable();
        assert!(all.windows(2).all(|two| two[0].0 + two[0].1 <= two[1].0) && all.last().is_some_and(|(from, long)| from + long <= TEXTURE));
    }

    fn bytes(of: &[u128]) -> Vec<u8> {
        of.iter().flat_map(|n| n.to_ne_bytes()).collect()
    }

    #[test]
    fn the_first_map_still_clears_all_where_all_are_drawn() {
        // Only the two bytes that compare and the kind of jump are other ones; the way is the same: title+0x111c6d4.
        assert_eq!(FIRST_WAS[4..], FIRST_NEW[4..]);
        let way = i32::from_le_bytes(FIRST_NEW[4..].try_into().unwrap());
        assert_eq!((FIRST + 8).wrapping_add_signed(way as isize), 0x111_C6D4);
        // What the title asks and what it is asked now, for each map with all drawn (1) and with one missing (0).
        for (map, all) in (0..4u32).flat_map(|map| [(map, 1u32), (map, 0)]) {
            assert_eq!(map < all, map == 0 && all == 1);
        }
    }

    #[test]
    fn the_copies_are_what_the_title_works_out() {
        assert_eq!(border(0.25, [0.125, 0.25, 0.0, 0.5]), [0.375, 0.25, 0.5, 0.0]);
    }

    #[test]
    fn the_line_says_who_rested_and_nothing_while_all_is_held_off() {
        let mut times = [0; WHYS];
        times[Why::Held as usize] = 300;
        assert_eq!(said(times, 0, 0, 0, false, 0, false), None);
        times[Why::ThirdRests as usize] = 20;
        times[Why::LastRests as usize] = 140;
        times[Why::Way as usize] = 120;
        let line = said(times, 0, 0, 0, false, 0, false).unwrap();
        assert!(line.contains("in 580 frames the third rested 20 times and the last 140; both were drawn in 120 for the camera's way"), "{line}");
        assert!(line.contains("in 0 for a moving vehicle, in 0 below driving speed"), "{line}");
        let speed_line = said(times, 240, 120, 2500, true, 0, false).unwrap();
        assert!(speed_line.contains("at speed (peak 25.0 m/s): 120 last-map rests in 240 fast frames"), "{speed_line}");
        let rays_line = said(times, 0, 0, 0, false, 140, true).unwrap();
        assert!(rays_line.contains("with rays (3 of 4): 140 last-map rests"), "{rays_line}");
    }

    #[test]
    fn still_px_and_speed_px_thresholds_parse_and_clamp() {
        assert_eq!(still_px_of(None), DEFAULT_STILL_PX);
        for bad in ["", "0", "3.9", "129", "-5", "nan", "inf", "px"] {
            assert_eq!(still_px_of(Some(bad)), DEFAULT_STILL_PX, "{bad}");
        }
        assert_eq!(still_px_of(Some(" 24 ")), 24.0);
        assert_eq!(still_px_of(Some("4")), MIN_STILL_PX);
        assert_eq!(still_px_of(Some("128")), MAX_STILL_PX);

        assert_eq!(speed_px_of(None), DEFAULT_SPEED_PX);
        assert_eq!(speed_px_of(Some("0")), DEFAULT_SPEED_PX);
        for bad in ["", "15.9", "257", "-1", "nan", "inf", "px"] {
            assert_eq!(speed_px_of(Some(bad)), DEFAULT_SPEED_PX, "{bad}");
        }
        assert_eq!(speed_px_of(Some(" 48 ")), 48.0);
        assert_eq!(speed_px_of(Some("16")), MIN_SPEED_PX);
        assert_eq!(speed_px_of(Some("256")), MAX_SPEED_PX);
    }

    #[test]
    fn stationary_drivers_are_still_and_moving_or_nan_drivers_block() {
        assert!(is_driver_still(0.0, 0, false), "stopped at a red light");
        assert!(is_driver_still(0.04, 0, false), "creeping sub-texel");
        assert!(is_driver_still(0.08, PARKED_FLAG, true), "parked and asleep");
        assert!(!is_driver_still(0.08, PARKED_FLAG, false), "awake physics body");
        assert!(!is_driver_still(0.08, 0, true), "not marked parked");
        assert!(!is_driver_still(10.0, 0, false), "10 m/s");
        assert!(!is_driver_still(40.0, 0, false), "40 m/s");
        assert!(!is_driver_still(f32::NAN, PARKED_FLAG, true), "NaN fails safe");
    }

    #[test]
    fn moving_car_blocks_only_the_cascades_that_shade_it_above_the_pixel_floor() {
        let holds = [(3.0, 2.0), (8.0, 6.0), (30.0, 25.0), (100.0, 90.0)].map(|(ahead, half)| ([ahead, 0.0, 0.0], half));
        let half_max = [2.0, 6.0, 25.0, 90.0];
        let ends = [4.0, 11.0, 40.0, 160.0];
        let view = CameraView::new([0.0, 0.0, 0.0], Some([-1.0, 0.0, 0.0]), 50.0, 2560.0, 1440.0);
        let c2 = cascade_band(THIRD, [0.0; 3], holds, half_max, ends);
        let c3 = cascade_band(THIRD + 1, [0.0; 3], holds, half_max, ends);
        let car = |x: f32, y: f32| Mover { pos: [x, y, 0.0], radius: 2.5 };

        // 5 m (player's car or close traffic): wholly inside C0/C1 (never rested), blocks neither C2 nor C3.
        assert!(!mover_blocks_cascade(car(5.0, 0.0), &view, &c2, DEFAULT_STILL_PX));
        assert!(!mover_blocks_cascade(car(5.0, 0.0), &view, &c3, DEFAULT_STILL_PX));
        // 15 m and 30 m: inside C2 (~232 px and ~105 px > 16 px); blocks C2, leaves C3 free to rest.
        for d in [15.0, 30.0] {
            assert!(mover_blocks_cascade(car(d, 0.0), &view, &c2, DEFAULT_STILL_PX), "C2 at {d} m");
            assert!(!mover_blocks_cascade(car(d, 0.0), &view, &c3, DEFAULT_STILL_PX), "C3 at {d} m");
        }
        // 35 m: straddles C2/C3 blend boundary (34..40 m), so blocks both C2 and C3.
        assert!(mover_blocks_cascade(car(35.0, 0.0), &view, &c2, DEFAULT_STILL_PX));
        assert!(mover_blocks_cascade(car(35.0, 0.0), &view, &c3, DEFAULT_STILL_PX));
        // 60 m: inside C3 (~50 px > 16 px); blocks C3, leaves C2 free to rest.
        assert!(!mover_blocks_cascade(car(60.0, 0.0), &view, &c2, DEFAULT_STILL_PX));
        assert!(mover_blocks_cascade(car(60.0, 0.0), &view, &c3, DEFAULT_STILL_PX));
        // At 150 m with a 24 px floor (~19.6 px <= 24 px): small enough that C3 can rest.
        assert!(!mover_blocks_cascade(car(150.0, 0.0), &view, &c3, 24.0));
        // Behind the camera or 90 degrees to the side: cannot be seen, does not block.
        assert!(!mover_blocks_cascade(car(-15.0, 0.0), &view, &c2, DEFAULT_STILL_PX));
        assert!(!mover_blocks_cascade(car(0.0, 25.0), &view, &c2, DEFAULT_STILL_PX));
        assert!(!mover_blocks_cascade(car(15.0, 40.0), &view, &c2, DEFAULT_STILL_PX));
        // Fallback when `ends` is invalid: conservative inner bound still blocks 15 m in C2.
        let c2_fallback = cascade_band(THIRD, [0.0; 3], holds, half_max, [0.0; MAPS]);
        assert!(mover_blocks_cascade(car(15.0, 0.0), &view, &c2_fallback, DEFAULT_STILL_PX));
    }

    #[test]
    fn blocking_one_cascade_for_a_mover_still_lets_the_other_rest_on_its_turns() {
        let mut turns = warm();
        let still_policy = Some(Policy { limits: Limits::FAST, maps: [MapPolicy::UnlessMover(DEFAULT_STILL_PX); MAPS - THIRD] });
        let frame = |n: usize| Now { policy: still_policy, ..now(n as f32 * 0.4) };
        // Mover in C2 only: C2 draws fresh (`Why::Mover`), C3 still rests every second frame.
        let c2_busy: Vec<_> = (1..=6).map(|n| turns.one_with(&frame(n), |map, _| map == THIRD)).collect();
        assert_eq!(
            c2_busy,
            [
                (None, Why::Mover),
                (Some(3), Why::LastRests),
                (None, Why::Mover),
                (Some(3), Why::LastRests),
                (None, Why::Mover),
                (Some(3), Why::LastRests),
            ]
        );
        // Mover in C3 only: C2 rests every second frame, C3 draws fresh (`Why::Mover`).
        let mut turns = warm();
        let c3_busy: Vec<_> = (1..=6).map(|n| turns.one_with(&frame(n), |map, _| map == THIRD + 1)).collect();
        assert_eq!(
            c3_busy,
            [
                (Some(2), Why::ThirdRests),
                (None, Why::Mover),
                (Some(2), Why::ThirdRests),
                (None, Why::Mover),
                (Some(2), Why::ThirdRests),
                (None, Why::Mover),
            ]
        );
    }

    #[test]
    fn speed_gate_engages_above_12_holds_in_deadband_and_ramps_softly_out_below_8() {
        const FRAME_US: u64 = 13_333; // ~75 fps
        let mut gate = SpeedGate::new();
        let mut t = 1_000_000u64;
        let dt = FRAME_US as f32 * 1e-6;

        // Standing and slow driving (<= 11 m/s) stay at 0.
        for speed in [0.0, 5.0, 11.0] {
            for _ in 0..30 {
                let (f, engaged) = gate.step(t, speed, false);
                assert!(!engaged && f == 0.0);
                t += FRAME_US;
            }
        }

        // Accelerating to 25 m/s ramps smoothly 0 -> 1 over ~0.50 s without a single-frame jump.
        let mut prev = 0.0f32;
        let mut saw_mid = false;
        for _ in 0..50 {
            let (f, _) = gate.step(t, 25.0, false);
            assert!(f >= prev - 1e-6 && f - prev <= dt / SPEED_RAMP_IN_S + 1e-4);
            if f > 0.1 && f < 0.9 {
                saw_mid = true;
            }
            prev = f;
            t += FRAME_US;
        }
        assert!(gate.engaged && (gate.factor - 1.0).abs() < 1e-5 && saw_mid);

        // Deadband (9.5 m/s between 8 and 12) stays engaged at 1.0.
        for _ in 0..40 {
            let (f, engaged) = gate.step(t, 9.5, false);
            assert!(engaged && (f - 1.0).abs() < 1e-5);
            t += FRAME_US;
        }

        // Slowing below 8 m/s (6.0 m/s) ramps softly 1 -> 0 over ~0.35 s.
        let mut prev = 1.0f32;
        let mut saw_out = false;
        for _ in 0..45 {
            let (f, engaged) = gate.step(t, 6.0, false);
            assert!(!engaged && f <= prev + 1e-6 && prev - f <= dt / SPEED_RAMP_OUT_S + 1e-4);
            if f > 0.1 && f < 0.9 {
                saw_out = true;
            }
            prev = f;
            t += FRAME_US;
        }
        assert!(!gate.engaged && gate.factor == 0.0 && saw_out);

        // Guards, cuts, pauses, and NaN reset immediately.
        for _ in 0..50 {
            gate.step(t, 25.0, false);
            t += FRAME_US;
        }
        assert!(gate.factor > 0.99);
        assert_eq!(gate.step(t, 25.0, true), (0.0, false));
        t += FRAME_US;
        for _ in 0..50 {
            gate.step(t, 25.0, false);
            t += FRAME_US;
        }
        assert_eq!(gate.step(t + PAUSE_US, 25.0, false), (0.0, false));
        t += PAUSE_US + FRAME_US;
        for _ in 0..50 {
            gate.step(t, 25.0, false);
            t += FRAME_US;
        }
        assert_eq!(gate.step(t, f32::NAN, false), (0.0, false));
    }

    #[test]
    fn cascade_speed_rests_only_cascade_3_every_other_frame_and_composes_with_still() {
        let speed_only = ActiveParts { speed: true, ..ActiveParts::default() };
        let both = ActiveParts { still: true, speed: true, ..ActiveParts::default() };

        // Below driving speed (factor = 0): speed_only never rests (`Why::Slow`), keeps warm slices.
        let slow_policy = resolve_policy(speed_only, 0.0, DEFAULT_STILL_PX, 0.0, true);
        assert_eq!(slow_policy, Some(Policy { limits: Limits::FAST, maps: [MapPolicy::Never, MapPolicy::Never] }));
        let mut turns = warm();
        assert_eq!(turns.one(&Now { policy: slow_policy, ..now(0.0) }), (None, Why::Slow));

        // Mid-ramp (factor = 0.5): C2 stays Never, C3 relaxes from 16 px to 32 px (~90 m).
        let ramp_policy = resolve_policy(speed_only, 0.5, DEFAULT_STILL_PX, 0.0, true).unwrap();
        assert_eq!(ramp_policy.maps[0], MapPolicy::Never);
        assert_eq!(ramp_policy.maps[1], MapPolicy::UnlessMover(32.0));

        // Full speed (factor = 1.0): C2 NEVER rests (avoiding 11..40 m blink), C3 rests every other frame.
        let fast_policy = resolve_policy(speed_only, 1.0, DEFAULT_STILL_PX, 0.0, true);
        assert_eq!(fast_policy, Some(Policy { limits: Limits::FAST, maps: [MapPolicy::Never, MapPolicy::Always] }));
        let seq: Vec<_> = (1..=6)
            .map(|n| turns.one_with(&Now { policy: fast_policy, ..now(n as f32 * 0.35) }, |_, _| unreachable!("Always does not scan movers")))
            .collect();
        assert_eq!(
            seq,
            [
                (None, Why::NobodysTurn),
                (Some(3), Why::LastRests),
                (None, Why::NobodysTurn),
                (Some(3), Why::LastRests),
                (None, Why::NobodysTurn),
                (Some(3), Why::LastRests),
            ]
        );

        // Optional hard pixel floor at full speed (`speed_px = 48.0`): C3 keeps UnlessMover(48.0) even at factor = 1.0.
        let capped = resolve_policy(speed_only, 1.0, DEFAULT_STILL_PX, 48.0, true).unwrap();
        assert_eq!(capped.maps, [MapPolicy::Never, MapPolicy::UnlessMover(48.0)]);
        // Without verified vehicle pools, capped mode fails safe (Never) while uncapped waits full dwell (factor = 1.0).
        assert_eq!(resolve_policy(speed_only, 1.0, DEFAULT_STILL_PX, 48.0, false).unwrap().maps, [MapPolicy::Never, MapPolicy::Never]);
        assert_eq!(resolve_policy(speed_only, 0.5, DEFAULT_STILL_PX, 0.0, false).unwrap().maps, [MapPolicy::Never, MapPolicy::Never]);
        assert_eq!(resolve_policy(speed_only, 1.0, DEFAULT_STILL_PX, 0.0, false).unwrap().maps, [MapPolicy::Never, MapPolicy::Always]);

        // Composed (`cascade_rest_still` + `cascade_speed`): C2 stays strictly 16 px mover-guarded while C3 rests unconditionally at full speed.
        assert_eq!(
            resolve_policy(both, 0.0, DEFAULT_STILL_PX, 0.0, true).unwrap().maps,
            [MapPolicy::UnlessMover(16.0), MapPolicy::UnlessMover(16.0)]
        );
        assert_eq!(
            resolve_policy(both, 1.0, DEFAULT_STILL_PX, 0.0, true).unwrap().maps,
            [MapPolicy::UnlessMover(16.0), MapPolicy::Always]
        );
        // Cutscenes hold off everything.
        assert_eq!(resolve_policy(ActiveParts { cutscene: true, ..both }, 1.0, DEFAULT_STILL_PX, 0.0, true), None);
    }

    #[test]
    fn cascade_rays_rest_skips_cascade_3_three_of_four_frames_and_leaves_c2_fresh() {
        let rays_only = ActiveParts { rays_c3: true, ..ActiveParts::default() };
        let policy = resolve_policy(rays_only, 0.0, DEFAULT_STILL_PX, 0.0, false);
        assert_eq!(policy, Some(Policy { limits: Limits::RAYS_C3, maps: [MapPolicy::Never, MapPolicy::Streak(MAX_RAYS_C3_STREAK)] }));

        // Driving at ~25 m/s (0.35 m/frame at 72 fps): 3 rested frames = 1.05 m <= 2.5 m -> rests 3 of 4 frames.
        let mut turns = warm();
        let seq: Vec<_> = (1..=8)
            .map(|n| turns.one_with(&Now { policy, ..now(n as f32 * 0.35) }, |_, _| unreachable!("Streak does not scan movers")))
            .collect();
        assert_eq!(
            seq,
            [
                (Some(3), Why::LastRests),
                (Some(3), Why::LastRests),
                (Some(3), Why::LastRests),
                (None, Why::NobodysTurn),
                (Some(3), Why::LastRests),
                (Some(3), Why::LastRests),
                (Some(3), Why::LastRests),
                (None, Why::NobodysTurn),
            ]
        );

        // Large camera jump (> 2.5 m) redraws C3 immediately and resets the streak.
        let mut turns = warm();
        assert_eq!(turns.one(&Now { policy, ..now(0.5) }), (Some(3), Why::LastRests));
        assert_eq!(turns.one(&Now { policy, ..now(3.0) }), (None, Why::Way));
        assert_eq!(turns.one(&Now { policy, ..now(3.5) }), (Some(3), Why::LastRests));
        assert_eq!(turns.one(&Now { policy, ..now(4.0) }), (Some(3), Why::LastRests));
        assert_eq!(turns.one(&Now { policy, ..now(4.5) }), (Some(3), Why::LastRests));
        assert_eq!(turns.one(&Now { policy, ..now(5.0) }), (None, Why::NobodysTurn));

        // With only 3 cascades (count = 3), C3 does not exist so nothing rests.
        let mut turns = warm();
        assert_eq!(turns.one(&Now { policy, count: 3, ..now(0.0) }), (None, Why::Anew));
        for _ in 0..WARM_UP {
            assert_eq!(turns.one(&Now { policy, count: 3, ..now(0.0) }), (None, Why::WarmUp));
        }
        assert_eq!(turns.one(&Now { policy, count: 3, ..now(0.0) }), (None, Why::NobodysTurn));

        // Cutscenes hold it off; composes with `cascade_rest_still` on C2.
        assert_eq!(resolve_policy(ActiveParts { cutscene: true, ..rays_only }, 0.0, DEFAULT_STILL_PX, 0.0, true), None);
        let with_still = ActiveParts { rays_c3: true, still: true, ..ActiveParts::default() };
        assert_eq!(
            resolve_policy(with_still, 0.0, DEFAULT_STILL_PX, 0.0, true).unwrap().maps,
            [MapPolicy::UnlessMover(DEFAULT_STILL_PX), MapPolicy::Streak(MAX_RAYS_C3_STREAK)]
        );
    }

    #[test]
    fn pool_scan_checks_live_visibility_speed_and_bare_sleep_state() {
        #[repr(C, align(16))]
        struct Aligned<const N: usize>([u8; N]);

        let holds = [(3.0, 2.0), (8.0, 6.0), (30.0, 25.0), (100.0, 90.0)].map(|(ahead, half)| ([ahead, 0.0, 0.0], half));
        let view = CameraView::new([0.0; 3], Some([-1.0, 0.0, 0.0]), 50.0, 2560.0, 1440.0);
        let c2 = cascade_band(THIRD, [0.0; 3], holds, [2.0, 6.0, 25.0, 90.0], [4.0, 11.0, 40.0, 160.0]);

        let mut entity = Aligned([0u8; 0xB0]);
        let mut body = Aligned([0u8; 0x160]);
        body.0[0x156] = BODY_ASLEEP;
        let id: u32 = (VEHICLE_KIND << 17) | 3;
        entity.0[0x38..0x40].copy_from_slice(&(body.0.as_mut_ptr() as usize).to_ne_bytes());
        // World X = -12 + 1 * 32 = 20 m (in C2).
        entity.0[0x70..0x74].copy_from_slice(&(-12.0f32).to_ne_bytes());
        entity.0[0x7C..0x7E].copy_from_slice(&1i16.to_ne_bytes());
        entity.0[0x9C..0xA0].copy_from_slice(&id.to_ne_bytes());

        let mut item = Aligned([0u8; 0x80]);
        assert_eq!(entity.0.as_ptr() as usize & 15, 0);
        item.0[8..16].copy_from_slice(&(entity.0.as_ptr() as usize).to_ne_bytes());
        item.0[0x14..0x18].copy_from_slice(&PARKED_FLAG.to_ne_bytes());
        item.0[0x4C..0x50].copy_from_slice(&2.5f32.to_ne_bytes());
        item.0[0x64..0x68].copy_from_slice(&0.0f32.to_ne_bytes());

        let mut states = [1u32; 1];
        let mut marks = [0u32; 4];
        marks[0] = CAMERA_VIEW << (3 * 4);
        let make_pool = |item: &mut Aligned<0x80>, states: &[u32; 1]| Pool {
            items: item.0.as_mut_ptr(),
            stride: item.0.len() as u32,
            capacity: 1,
            _used: [0; 0x18],
            states: states.as_ptr(),
            live: 1,
        };

        // SAFETY: synthetic 16-byte-aligned structs living for each scan call.
        unsafe {
            // Parked/stopped driver at 20 m -> does not block C2.
            let pool = make_pool(&mut item, &states);
            assert!(!scan_pool(&pool, marks.as_ptr(), true, &view, &c2, DEFAULT_STILL_PX));
            // Moving at 10 m/s in main camera -> blocks C2.
            item.0[0x64..0x68].copy_from_slice(&10.0f32.to_ne_bytes());
            let pool = make_pool(&mut item, &states);
            assert!(scan_pool(&pool, marks.as_ptr(), true, &view, &c2, DEFAULT_STILL_PX));
            // Occluded / off-camera (`VIEWED` bit cleared) -> does not block C2.
            marks[0] = 0;
            let pool = make_pool(&mut item, &states);
            assert!(!scan_pool(&pool, marks.as_ptr(), true, &view, &c2, DEFAULT_STILL_PX));
            // Bare vehicle visible: asleep does not block, awake blocks.
            marks[0] = CAMERA_VIEW << (3 * 4);
            let pool = make_pool(&mut item, &states);
            assert!(!scan_pool(&pool, marks.as_ptr(), false, &view, &c2, DEFAULT_STILL_PX));
            body.0[0x156] = 1;
            let pool = make_pool(&mut item, &states);
            assert!(scan_pool(&pool, marks.as_ptr(), false, &view, &c2, DEFAULT_STILL_PX));
            // Dead pool slot (`!states & live != 0`) -> ignored.
            states[0] = 0;
            let pool = make_pool(&mut item, &states);
            assert!(!scan_pool(&pool, marks.as_ptr(), false, &view, &c2, DEFAULT_STILL_PX));
        }
    }
}