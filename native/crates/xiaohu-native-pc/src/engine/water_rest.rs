//! The water is worked out at the console's pace while none is in the picture (`XIAOHU_NATIVE_PC_WATER_REST=1`; off until it is measured), rests
//! altogether while none is in the picture or near anything (`XIAOHU_NATIVE_PC_WATER_FAR=1`; off until it is measured), and with
//! `XIAOHU_NATIVE_PC_WATER_CALM=1` (off until measured, live) also runs at 30 Hz (never 0 Hz) when the title's `IN_PICTURE` is true only because of water
//! hidden behind static buildings ([`super::water_hidden::take_calm`]), returning to full rate on frame 0 and for 0.25 s after whenever water is seen or active.
//!
//! Render phase 17 ([`SIMULATE`]) works out the sea's waves, what disturbs them, the shallow water around that, and the heights the processor reads for boats
//! and swimmers. It runs in every frame near water, also when the title itself draws no water at all, and leaves itself out only inside a building that shows
//! none. At the start of a frame the title marks whether there is water and whether any is in the picture; what draws water asks for both ([`IN_PICTURE`]).
//! While they say no, the phase is left out of a frame here unless it is due, 30 times a second. With [`WATER_FAR`] on, if no water plane overlaps either
//! simulation grid around the camera and no body, boat hull, disturber, script wave or GPU-to-CPU height lookup asks for water, the phase is left out until
//! one of those changes. A frame that shows water always runs it, and so does a frame of a cutscene, for its camera jumps. The rows that go back to the
//! processor behind it are not written then, and not carried either.
//!
//! **Time.** In the phase each of the title's two managers of water adds the frame's step to two clocks, `sum += min(step, 1/30)`, and ticks at most once a
//! run. That takes the phase to run in every frame, so the steps of the frames left out are kept ([`Owed`]) and put into the sums before the next run.
//!
//! The places and the rules are Classic's (`crates/xiaohu-game/src/water_rest.rs`, `XIAOHU_WATER_UNSEEN_HZ`), of the same build.
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use xiaohu_native_game::hooks::Function;

use super::parts::{WATER_CALM, WATER_FAR, WATER_REST};
use super::probe_rest::RAYS;
use super::view_guards::{self, Hold};
use super::water_hidden::{
    self, CALM_GUARD_CAMERA, CALM_GUARD_CUTSCENE, CALM_GUARD_HIZ, CALM_GUARD_RAYS, CALM_INDOOR, CALM_OK, CALM_SEEN_LIST, CALM_SEEN_LOCAL,
    CALM_SEEN_NEAR, CALM_SEEN_OCEAN,
};

/// `simulate(flag)`: all of render phase 17 (push rbx; sub rsp, 20h).
const SIMULATE: Function = Function { rva: 0xA8_DDE0, entry: &[0x53, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] };
/// The two bytes that both say "water is in the picture".
const IN_PICTURE: [usize; 2] = [0x76A_AAB6, 0x76A_AAB4];
/// A part of the phase goes to the second queue, and others wait for it: then nothing is left out.
const SECOND_QUEUE: usize = 0x76A_AABA;
/// The byte with which the phase leaves itself out.
const NOTHING_TO_DO: usize = 0x76A_AABB;
/// The frame's step (f32, seconds). It counts as nought while one of [`PAUSED`] is set or [`PAUSED_IF_ONE`] is 1.
const STEP: usize = 0xABB_EF4C;
const PAUSED: [usize; 2] = [0xABB_E2E0, 0x744_6278];
const PAUSED_IF_ONE: usize = 0xABB_E2E1;
/// The two managers; in each the byte that stops its clocks alone, and the sums of its two clocks (f32).
const MANAGERS: [usize; 2] = [0xA4D_C080, 0xA6F_C7E0];
const STOPPED: usize = 0x34;
const SUMS: [usize; 2] = [0x2_D2C8, 0x2_D248];

/// Camera is inside or adjacent to a water volume (bit 0, written by `+0x2923FD0`, tested in `+0xF6AFE0`).
const IN_WATER: usize = 0x76A_F280;
/// Inside each manager (`MANAGERS`): byte that says it is set up anew, lists of water planes and disturbers
/// (i32 count at `+4`), bodies turn and double-buffered body count (`+0x2D2F4`, stride `0x38010`).
const SET_UP_ANEW: usize = 0x2_D1C0;
const PLANES: usize = 0x9_D318;
const STIRRED: usize = 0x9_D320;
const LIST_COUNT: usize = 4;
const BODIES_TURN: usize = 0x9_D310;
const BODIES: usize = 0x2_D2F4;
const BODIES_STRIDE: usize = 0x3_8010;
/// Bit 0 set when the engine itself ignores shallow-water body counts (`+0x62B460`).
const NO_BODIES: usize = 0x7C8_226A;
/// Active boat hulls in water (`i32`, read at `+0xAA3C5C`).
const HULLS: usize = 0x7EC_81EC;
/// Script-driven water disturbers pointer (`usize`; i32 count at `+0x20`, read at `+0x88D627`).
const STIRRED_BY_SCRIPTS: usize = 0x92D_B3B0;
const SCRIPTS_COUNT: usize = 0x20;
/// On-demand GPU->CPU water height lookups (`+0x1491040`, `CS_ResolveHeightLookUps`):
/// bucket count (`u32`), array pointer (`usize`), element stride (`0x290`), and state (`u32` at `+0x158`; 0 = idle).
const LOOKUPS_COUNT: usize = 0x766_5D68;
const LOOKUPS_LIST: usize = 0x766_5D80;
const LOOKUP_STRIDE: usize = 0x290;
const LOOKUP_STATE: usize = 0x158;
/// Sanity cap on scanned height-lookup buckets: more than this is conservatively treated as active.
const MAX_LOOKUPS: usize = 64;

/// The engine's code that reads all of this, compared before anything is put in place.
const READ_BY: [(usize, &[u8]); 12] = [
    // movzx eax, byte ptr [76AAAB6h]; and al, byte ptr [76AAAB4h]; ret.
    (0x4DB_CD50, &[0x0F, 0xB6, 0x05, 0x5F, 0xDD, 0x8E, 0x02, 0x22, 0x05, 0x57, 0xDD, 0x8E, 0x02, 0xC3]),
    // mov al, byte ptr [76AAABAh]; ret.
    (0xA7_4F40, &[0x8A, 0x05, 0x74, 0x5B, 0xC3, 0x06, 0xC3]),
    // cmp byte ptr [76AAABBh], 0; jne (the end of `simulate`).
    (0xA8_DDE5, &[0x80, 0x3D, 0xCF, 0xCC, 0xC1, 0x06, 0x00, 0x75, 0x57]),
    // lea rdi, [A4DC080h], and lea rcx, [A6FC7E0h].
    (0x2E7_97C7, &[0x48, 0x8D, 0x3D, 0xB2, 0x28, 0x66, 0x07]),
    (0x2E7_97DE, &[0x48, 0x8D, 0x0D, 0xFB, 0x2F, 0x88, 0x07]),
    // cmp byte ptr [rcx+34h], 0.
    (0x2E6_9470, &[0x80, 0x79, 0x34, 0x00]),
    // cmp byte ptr [ABBE2E0h], 0; jne; call 4F7B6A0h.
    (0x2E6_9487, &[0x80, 0x3D, 0x52, 0x4E, 0xD5, 0x07, 0x00, 0x75, 0x1A, 0xE8, 0x0B, 0x22, 0x11, 0x02]),
    // cmp byte ptr [7446278h], 0; setne al; ret.
    (0x4F7_B6A0, &[0x80, 0x3D, 0xD1, 0xAB, 0x4C, 0x02, 0x00, 0x0F, 0x95, 0xC0, 0xC3]),
    // cmp byte ptr [ABBE2E1h], 1; je; vmovss xmm6, dword ptr [ABBEF4Ch].
    (0x2E6_9499, &[0x80, 0x3D, 0x41, 0x4E, 0xD5, 0x07, 0x01, 0x74, 0x08, 0xC5, 0xFA, 0x10, 0x35, 0xA2, 0x5A, 0xD5, 0x07]),
    // lea rcx, [rsi+2D2C0h], and lea rcx, [rsi+2D240h].
    (0x2E6_94B1, &[0x48, 0x8D, 0x8E, 0xC0, 0xD2, 0x02, 0x00]),
    (0x2E6_94CF, &[0x48, 0x8D, 0x8E, 0x40, 0xD2, 0x02, 0x00]),
    // vminss xmm1, xmm1, xmm0; vaddss xmm1, xmm1, dword ptr [rcx+8].
    (0x4FE_FB54, &[0xC5, 0xF2, 0x5D, 0xC8, 0xC5, 0xF2, 0x58, 0x49, 0x08]),
];

/// The engine's code that reads the `WATER_FAR` state, compared before `WATER_FAR` is put in place.
const FAR_READ_BY: [(usize, &[u8]); 12] = [
    // mov dl, byte ptr [76AF280h].
    (0xF6_B0C3, &[0x8A, 0x15, 0xB7, 0x41, 0x74, 0x06]),
    // mov r14, qword ptr [rcx+9D318h].
    (0x534_B700, &[0x4C, 0x8B, 0xB1, 0x18, 0xD3, 0x09, 0x00]),
    // mov r13d, dword ptr [r14+4].
    (0x534_B716, &[0x45, 0x8B, 0x6E, 0x04]),
    // mov rbx, qword ptr [rcx+9D320h].
    (0x62_AAF9, &[0x48, 0x8B, 0x99, 0x20, 0xD3, 0x09, 0x00]),
    // mov rax, qword ptr [92DB3B0h]; mov eax, dword ptr [rax+20h]; add eax, dword ptr [rcx+4].
    (0x88_D627, &[0x48, 0x8B, 0x05, 0x82, 0xDD, 0xA4, 0x08, 0x8B, 0x40, 0x20, 0x03, 0x41, 0x04]),
    // mov bl, byte ptr [rsi+2D1C0h].
    (0xAA_2A28, &[0x8A, 0x9E, 0xC0, 0xD1, 0x02, 0x00]),
    // mov ecx, dword ptr [rsi+9D310h].
    (0x62_B42E, &[0x8B, 0x8E, 0x10, 0xD3, 0x09, 0x00]),
    // imul rax, rax, 38010h; mov eax, dword ptr [rsi+rax+2D2F4h].
    (0x62_B446, &[0x48, 0x69, 0xC0, 0x10, 0x80, 0x03, 0x00, 0x8B, 0x84, 0x06, 0xF4, 0xD2, 0x02, 0x00]),
    // mov al, byte ptr [7C8226Ah].
    (0x62_B460, &[0x8A, 0x05, 0x04, 0x6E, 0x65, 0x07]),
    // mov eax, dword ptr [7EC81ECh].
    (0xAA_3C5C, &[0x8B, 0x05, 0x8A, 0x45, 0x42, 0x07]),
    // cmp dword ptr [7665D68h], 0.
    (0x149_1084, &[0x83, 0x3D, 0xDD, 0x4C, 0x1D, 0x06, 0x00]),
    // imul rsi, rbp, 290h; mov r13, qword ptr [7665D80h]; mov ecx, dword ptr [r13+rsi+158h].
    (0x149_10C7, &[0x48, 0x69, 0xF5, 0x90, 0x02, 0x00, 0x00, 0x4C, 0x8B, 0x2D, 0xAB, 0x4C, 0x1D, 0x06, 0x41, 0x8B, 0x8C, 0x35, 0x58, 0x01, 0x00, 0x00]),
];

/// Extra anchor verified for `WATER_FAR` ray-tracing guard (`view_guards::verify` checks mirrors and cutscene mode).
const FAR_EXTRA_CODE: [(usize, &[u8]); 1] = [
    // `probe_rest::RAYS` entry.
    (RAYS, &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x17, 0xC7, 0xD1, 0x04]),
];

/// The console's frame, in microseconds, and how early a run may come: a frame rate just above 30 is not to lose every second one.
pub(super) const PERIOD_US: u64 = 33_333;
pub(super) const EARLY_US: u64 = 1_500;
/// How long `water_calm` keeps phase 17 at full rate after water ceases to be calm (`0.25 s`).
const CALM_HOLD_US: u64 = 250_000;

/// When the phase is due next.
#[derive(Debug)]
pub(super) struct Turn {
    pub(super) due_us: u64,
}

impl Turn {
    /// Whether it runs at `now_us`: always if it `must`, else 30 times a second on average.
    pub(super) fn runs(&mut self, must: bool, now_us: u64) -> bool {
        self.runs_with(must, now_us, PERIOD_US)
    }

    /// As [`Turn::runs`], with an explicit target `period_us` (used at speed for 1/3-frame cadence).
    pub(super) fn runs_with(&mut self, must: bool, now_us: u64, period_us: u64) -> bool {
        let period_us = period_us.max(PERIOD_US);
        if must {
            self.due_us = now_us + period_us;
            return true;
        }
        if now_us + EARLY_US < self.due_us {
            return false;
        }
        // (From when it was due, so that the average holds; behind by a whole period, from now.)
        let next = self.due_us + period_us;
        self.due_us = if next <= now_us { now_us + period_us } else { next };
        true
    }
}

/// Whether phase 17 runs on this frame.
/// - `forced`: water is in the picture, on the second queue, or in a cutscene -> always runs.
/// - `far_on && far`: unseen and far from all water, bodies, hulls, scripts and height lookups -> rests until needed.
/// - `rest_on`: unseen (near water or `WATER_FAR` off) -> runs at 30 Hz.
/// - Otherwise (both switches held off) -> always runs.
fn runs_this_frame(turn: &mut Turn, forced: bool, rest_on: bool, far_on: bool, far: bool, now_us: u64) -> bool {
    if forced {
        return turn.runs(true, now_us);
    }
    if far_on && far {
        return false;
    }
    turn.runs(!rest_on, now_us)
}

/// Per-frame classification for `water_calm` (drives both phase-17 pacing and the `"calm water:"` log line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CalmOutcome {
    /// `water_calm` is off/not placed, `NOTHING_TO_DO != 0`, or `!seen` is owned by `water_rest` / `water_far`.
    Inactive,
    /// Calm: phase 17 paced at 30 Hz (never 0 Hz).
    Calm { ran: bool },
    /// Held at full rate: water entity list visible (term 1).
    HeldSeenList,
    /// Held at full rate: 512 m ocean tile visible (term 2).
    HeldSeenOcean,
    /// Held at full rate: local water quad or near-plane underwater (terms 3–4).
    HeldSeenLocal,
    /// Held at full rate: indoor frame where `0xF6B0B7` did not run.
    HeldIndoor,
    /// Held at full rate: within `0.25 s` after water was last seen, guarded, or active.
    HeldCooldown,
    /// Held at full rate: boats, swimmers/bodies, disturbers, scripts, camera in water, setup anew, or height lookups.
    HeldConsumers,
    /// Held at full rate: second queue active.
    HeldQueue,
    /// Held at full rate: ray tracing active.
    HeldRays,
    /// Held at full rate: cutscene or `MODE >= 2`.
    HeldCutscene,
    /// Held at full rate: camera cut, close look, or aiming.
    HeldCamera,
    /// Held at full rate: CPU Hi-Z not ready or non-finite.
    HeldHiz,
    /// Held at full rate: other (`>256` entities, null pointer, or off).
    HeldOther,
}

/// Holdover timer for `water_calm`: stays at full rate for [`CALM_HOLD_US`] (`0.25 s`) after water ceases to be calm.
#[derive(Debug, Default)]
struct CalmHold {
    full_until_us: u64,
}

impl CalmHold {
    fn check(&mut self, held_by: Option<CalmOutcome>, now_us: u64) -> Result<(), CalmOutcome> {
        if let Some(why) = held_by {
            self.full_until_us = now_us.saturating_add(CALM_HOLD_US);
            return Err(why);
        }
        if now_us < self.full_until_us {
            return Err(CalmOutcome::HeldCooldown);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct FrameInput {
    seen: bool,
    nothing_to_do: bool,
    forced_unseen: bool,
    rest_on: bool,
    far_on: bool,
    far: bool,
    calm_on: bool,
    calm_held_by: Option<CalmOutcome>,
    now_us: u64,
}

/// Pure frame decision unifying `water_rest`, `water_far`, and `water_calm`.
/// In the `water_calm` state phase 17 always runs at 30 Hz (never 0 Hz, even if `far_on` is true),
/// wakes on frame 0 when the calm word drops, and stays at full rate for [`CALM_HOLD_US`] (`0.25 s`) after.
fn decide_frame(turn: &mut Turn, hold: &mut CalmHold, input: FrameInput) -> (bool, CalmOutcome) {
    if input.seen {
        if input.calm_on && !input.nothing_to_do {
            return match hold.check(input.calm_held_by, input.now_us) {
                Ok(()) => {
                    let ran = turn.runs(false, input.now_us);
                    (ran, CalmOutcome::Calm { ran })
                }
                Err(why) => (turn.runs(true, input.now_us), why),
            };
        }
        return (turn.runs(true, input.now_us), CalmOutcome::Inactive);
    }
    if input.forced_unseen && input.calm_on && !input.nothing_to_do {
        hold.full_until_us = hold.full_until_us.max(input.now_us.saturating_add(CALM_HOLD_US));
    }
    if input.rest_on || (input.far_on && (input.far || input.forced_unseen)) {
        let ran = runs_this_frame(turn, input.forced_unseen, input.rest_on, input.far_on, input.far, input.now_us);
        return (ran, CalmOutcome::Inactive);
    }
    if input.forced_unseen {
        return (turn.runs(true, input.now_us), CalmOutcome::Inactive);
    }
    if input.calm_on && !input.nothing_to_do {
        return match hold.check(input.calm_held_by, input.now_us) {
            Ok(()) => {
                let ran = turn.runs(false, input.now_us);
                (ran, CalmOutcome::Calm { ran })
            }
            Err(why) => (turn.runs(true, input.now_us), why),
        };
    }
    (turn.runs(true, input.now_us), CalmOutcome::Inactive)
}

/// The tick of the title's clocks, which is also the longest step they take in, and what is kept free under two ticks for rounding (seconds).
const TICK: f32 = 1.0 / 30.0;
const SPARE: f32 = 0.000_1;

/// What the four clocks are owed of the frames left out, a tick at most, as a run ticks only once.
#[derive(Debug, Default)]
struct Owed([f32; 4]);

impl Owed {
    fn left_out(&mut self, clock: usize, step: f32) {
        if step > 0.0 {
            self.0[clock] = (self.0[clock] + step.min(TICK)).min(TICK);
        }
    }

    /// The sum to put in before a run with a frame of `step`, if the clock is owed something. What would bring a second tick, which the title drops, stays owed.
    /// A clock that stands gets nothing: the sum alone could make it tick.
    fn paid(&mut self, clock: usize, sum: f32, step: f32) -> Option<f32> {
        let owed = self.0[clock];
        if owed <= 0.0 || step.is_nan() || step <= 0.0 || !(0.0..TICK).contains(&sum) {
            return None;
        }
        let paid = owed.min(2.0 * TICK - SPARE - sum - step.min(TICK));
        if paid <= 0.0 {
            return None;
        }
        self.0[clock] = owed - paid;
        Some(sum + paid)
    }
}

/// The step a manager's clocks get.
fn step_of(step: f32, paused: [u8; 2], paused_if_one: u8, stopped: u8) -> f32 {
    if stopped != 0 || paused != [0, 0] || paused_if_one == 1 { 0.0 } else { step }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static FAR_PLACED: AtomicBool = AtomicBool::new(false);
static CALM_SIM_READY: AtomicBool = AtomicBool::new(false);
static TURN: Mutex<(Turn, Owed, CalmHold)> = Mutex::new((Turn { due_us: 0 }, Owed([0.0; 4]), CalmHold { full_until_us: 0 }));
/// Frames since the last line: seen, unseen+ran, unseen+left_out, unseen+far, and `water_far` holds (mirror, rays, cutscene, mode).
static FRAMES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// Per-reason frame counts for `water_calm` since the last `"calm water:"` log line.
static CALM_FRAMES: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];

const F_SEEN: usize = 0;
const F_UNSEEN_RAN: usize = 1;
const F_LEFT_OUT: usize = 2;
const F_FAR: usize = 3;
const F_HELD_MIRROR: usize = 4;
const F_HELD_RAYS: usize = 5;
const F_HELD_CUTSCENE: usize = 6;
const F_HELD_MODE: usize = 7;

const CF_CALM_RAN: usize = 0;
const CF_CALM_LEFT_OUT: usize = 1;
const CF_SEEN_LIST: usize = 2;
const CF_SEEN_OCEAN: usize = 3;
const CF_SEEN_LOCAL: usize = 4;
const CF_INDOOR: usize = 5;
const CF_COOLDOWN: usize = 6;
const CF_CONSUMERS: usize = 7;
const CF_QUEUE: usize = 8;
const CF_RAYS: usize = 9;
const CF_CUTSCENE: usize = 10;
const CF_CAMERA: usize = 11;
const CF_HIZ: usize = 12;
const CF_OTHER: usize = 13;

/// Whether phase-17 simulation side of `WATER_CALM` is verified and hooked (checked by `water_hidden::install`).
pub(super) fn calm_sim_ready() -> bool {
    CALM_SIM_READY.load(Acquire)
}

/// # Safety
/// `base + at` is a readable byte in the title's data on the phase-17 thread.
unsafe fn byte_at(base: usize, at: usize) -> u8 {
    // SAFETY: by contract.
    unsafe { (*((base + at) as *const AtomicU8)).load(Acquire) }
}

fn byte(at: usize) -> u8 {
    // SAFETY: a byte of the title's own data, which its code reads on this thread in the function we stand in for.
    unsafe { byte_at(BASE.load(Acquire), at) }
}

fn word(at: usize) -> &'static AtomicU32 {
    // SAFETY: an aligned word of the title's own data, written on this thread alone while the phase is under way.
    unsafe { &*((BASE.load(Acquire) + at) as *const AtomicU32) }
}

/// # Safety
/// `base + at` is an aligned pointer-sized word in the title's data on the phase-17 thread.
unsafe fn usize_at(base: usize, at: usize) -> usize {
    // SAFETY: by contract.
    unsafe { (*((base + at) as *const AtomicUsize)).load(Acquire) }
}

/// # Safety
/// `ptr` is a readable 4-byte integer in the title's data on the phase-17 thread.
unsafe fn i32_at(ptr: usize) -> i32 {
    // SAFETY: by contract.
    unsafe { (ptr as *const i32).read_unaligned() }
}

/// # Safety
/// `list` is 0 or points to a counted list of the title's with its i32 count at `count_off`.
unsafe fn list_non_empty(list: usize, count_off: usize) -> bool {
    // SAFETY: by contract; `list != 0` checked before dereference.
    list != 0 && unsafe { i32_at(list + count_off) } > 0
}

/// Whether any on-demand GPU->CPU water height lookup (`+0x1491040`) is pending or counting down.
///
/// # Safety
/// `base` is the mapped title image; called on the phase-17 thread (the same thread `+0x1491040` runs on).
unsafe fn has_pending_lookups(base: usize) -> bool {
    // SAFETY: verified by [`FAR_READ_BY`]; read identically by `+0x1491040` on this thread.
    let count = unsafe { (*((base + LOOKUPS_COUNT) as *const AtomicU32)).load(Acquire) } as usize;
    if count == 0 {
        return false;
    }
    if count > MAX_LOOKUPS {
        return true;
    }
    // SAFETY: verified by [`FAR_READ_BY`].
    let list = unsafe { usize_at(base, LOOKUPS_LIST) };
    if list == 0 {
        return false;
    }
    (0..count).any(|i| {
        // SAFETY: `count` buckets of stride `LOOKUP_STRIDE` live at `list`, read identically by `+0x1491040`.
        unsafe { ((list + i * LOOKUP_STRIDE + LOOKUP_STATE) as *const u32).read_unaligned() != 0 }
    })
}

/// Whether any active consumer needs full-rate water simulation on this frame: camera inside/adjacent to water,
/// active boat hulls, script wave disturbers, grid setup anew, shallow-water disturbers, buoyant bodies/swimmers
/// (unless `NO_BODIES`), or pending GPU->CPU water height lookups.
///
/// # Safety
/// `base` is the mapped title image; called on the phase-17 thread inside [`simulate`].
unsafe fn has_water_consumers(base: usize) -> bool {
    // SAFETY: all addresses and offsets are verified by [`FAR_READ_BY`] before `FAR_PLACED` or `CALM_SIM_READY` is set.
    unsafe {
        if byte_at(base, IN_WATER) & 1 != 0 {
            return true;
        }
        if i32_at(base + HULLS) > 0 || list_non_empty(usize_at(base, STIRRED_BY_SCRIPTS), SCRIPTS_COUNT) {
            return true;
        }
        let no_bodies = byte_at(base, NO_BODIES) & 1 != 0;
        for manager in MANAGERS {
            if byte_at(base, manager + SET_UP_ANEW) != 0 || list_non_empty(usize_at(base, manager + STIRRED), LIST_COUNT) {
                return true;
            }
            if !no_bodies {
                let turn = (*((base + manager + BODIES_TURN) as *const AtomicU32)).load(Acquire);
                let of_this_frame = 1 - (turn as usize & 1);
                if i32_at(base + manager + BODIES + BODIES_STRIDE * of_this_frame) > 0 {
                    return true;
                }
            }
        }
        has_pending_lookups(base)
    }
}

/// Whether water is far from everything on this frame: not idle, no water plane overlaps either simulation grid
/// around the camera, and [`has_water_consumers`] is false.
///
/// # Safety
/// `base` is the mapped title image; called on the phase-17 thread inside [`simulate`].
unsafe fn is_far(base: usize) -> bool {
    // SAFETY: all addresses and offsets are verified by [`READ_BY`] and [`FAR_READ_BY`] before `FAR_PLACED` is set.
    unsafe {
        if byte_at(base, NOTHING_TO_DO) != 0 || has_water_consumers(base) {
            return false;
        }
        !MANAGERS.into_iter().any(|manager| list_non_empty(usize_at(base, manager + PLANES), LIST_COUNT))
    }
}

/// Classifies why `water_calm` must hold phase 17 at full rate on this frame, or returns `None` when calm.
/// Drops the mirror guard because `water_calm` leaves `IN_PICTURE` and all water draws untouched and keeps
/// phase 17 stepping at 30 Hz (never 0 Hz).
///
/// # Safety
/// `base` is the verified mapped title image (`READ_BY`, `FAR_READ_BY`, `view_guards`); called on the phase-17 thread.
unsafe fn calm_hold_reason(base: usize, calm_hint: u8) -> Option<CalmOutcome> {
    // SAFETY: `READ_BY` is verified before `CALM_SIM_READY` is set; phase-17 thread.
    if unsafe { byte_at(base, SECOND_QUEUE) } != 0 {
        return Some(CalmOutcome::HeldQueue);
    }
    if crate::render::finds_with_rays() {
        return Some(CalmOutcome::HeldRays);
    }
    // SAFETY: `view_guards` is verified before `CALM_SIM_READY` is set.
    if unsafe { view_guards::hold_without_mirror(base, false) }.is_some() {
        return Some(CalmOutcome::HeldCutscene);
    }
    match calm_hint {
        CALM_OK => {
            // SAFETY: `FAR_READ_BY` is verified before `CALM_SIM_READY` is set; phase-17 thread.
            if unsafe { has_water_consumers(base) } { Some(CalmOutcome::HeldConsumers) } else { None }
        }
        CALM_SEEN_LIST => Some(CalmOutcome::HeldSeenList),
        CALM_SEEN_OCEAN => Some(CalmOutcome::HeldSeenOcean),
        CALM_SEEN_LOCAL | CALM_SEEN_NEAR => Some(CalmOutcome::HeldSeenLocal),
        CALM_INDOOR => Some(CalmOutcome::HeldIndoor),
        CALM_GUARD_RAYS => Some(CalmOutcome::HeldRays),
        CALM_GUARD_CUTSCENE => Some(CalmOutcome::HeldCutscene),
        CALM_GUARD_CAMERA => Some(CalmOutcome::HeldCamera),
        CALM_GUARD_HIZ => Some(CalmOutcome::HeldHiz),
        _ => Some(CalmOutcome::HeldOther),
    }
}

fn record_calm(outcome: CalmOutcome) {
    let idx = match outcome {
        CalmOutcome::Inactive => return,
        CalmOutcome::Calm { ran: true } => CF_CALM_RAN,
        CalmOutcome::Calm { ran: false } => CF_CALM_LEFT_OUT,
        CalmOutcome::HeldSeenList => CF_SEEN_LIST,
        CalmOutcome::HeldSeenOcean => CF_SEEN_OCEAN,
        CalmOutcome::HeldSeenLocal => CF_SEEN_LOCAL,
        CalmOutcome::HeldIndoor => CF_INDOOR,
        CalmOutcome::HeldCooldown => CF_COOLDOWN,
        CalmOutcome::HeldConsumers => CF_CONSUMERS,
        CalmOutcome::HeldQueue => CF_QUEUE,
        CalmOutcome::HeldRays => CF_RAYS,
        CalmOutcome::HeldCutscene => CF_CUTSCENE,
        CalmOutcome::HeldCamera => CF_CAMERA,
        CalmOutcome::HeldHiz => CF_HIZ,
        CalmOutcome::HeldOther => CF_OTHER,
    };
    CALM_FRAMES[idx].fetch_add(1, Relaxed);
}

/// Before a run the clocks get what they are owed; of a frame left out they are owed the step.
fn see_to_clocks(owed: &mut Owed, runs: bool) {
    if byte(NOTHING_TO_DO) != 0 {
        *owed = Owed::default();
        return;
    }
    let step = f32::from_bits(word(STEP).load(Acquire));
    let (paused, if_one) = (PAUSED.map(byte), byte(PAUSED_IF_ONE));
    for (m, manager) in MANAGERS.into_iter().enumerate() {
        let step = step_of(step, paused, if_one, byte(manager + STOPPED));
        for (s, sum) in SUMS.into_iter().enumerate() {
            let clock = m * SUMS.len() + s;
            if !runs {
                owed.left_out(clock, step);
                continue;
            }
            let sum = word(manager + sum);
            if let Some(now) = owed.paid(clock, f32::from_bits(sum.load(Acquire)), step) {
                sum.store(now.to_bits(), Release);
            }
        }
    }
}

unsafe extern "system" fn simulate(flag: u32) {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    let now_us = BEGAN.get_or_init(Instant::now).elapsed().as_micros() as u64;
    let base = BASE.load(Acquire);
    // Always consume this frame's `water_calm` handoff once per frame so indoor frames never inherit a stale outdoor `CALM_OK`.
    let calm_hint = water_hidden::take_calm();
    let seen = IN_PICTURE.map(byte).iter().all(|&mark| mark != 0);
    let nothing_to_do = byte(NOTHING_TO_DO) != 0;
    let far_placed = FAR_PLACED.load(Acquire);
    let rest_on = WATER_REST.is_in_place() && WATER_REST.works();
    let far_on = far_placed && WATER_FAR.works();
    let calm_on = CALM_SIM_READY.load(Acquire) && WATER_CALM.is_in_place() && WATER_CALM.works();
    // Mirrors and ray-traced reflections can show distant ocean behind the camera (`!IN_PICTURE`), so `water_far`
    // must not freeze the deep-ocean FFT ring while either is active (nor during cutscenes / `MODE >= 2`).
    let (forced_unseen, far_blocked) = if seen {
        (true, true)
    } else if far_placed {
        // SAFETY: `view_guards` and `RAYS` are verified before `FAR_PLACED` is set.
        let hold = unsafe { view_guards::hold(base, false) };
        let (cutscene_forced, blocked) = match hold {
            Some(Hold::Cutscene) => {
                FRAMES[F_HELD_CUTSCENE].fetch_add(1, Relaxed);
                (true, true)
            }
            Some(Hold::Mode) => {
                FRAMES[F_HELD_MODE].fetch_add(1, Relaxed);
                (true, true)
            }
            Some(Hold::Mirror) => {
                FRAMES[F_HELD_MIRROR].fetch_add(1, Relaxed);
                (false, true)
            }
            Some(Hold::Cut) => (false, true),
            None => {
                // (The title says yes with ray tracing off too, `engine/fog_rest.rs`: whether rays find anything is ours to know.)
                // SAFETY: `RAYS` is verified by `FAR_EXTRA_CODE` before `FAR_PLACED` is set.
                let rays = crate::render::finds_with_rays()
                    && unsafe { std::mem::transmute::<usize, unsafe extern "system" fn() -> u8>(base + RAYS)() != 0 };
                if rays {
                    FRAMES[F_HELD_RAYS].fetch_add(1, Relaxed);
                }
                (false, rays)
            }
        };
        (byte(SECOND_QUEUE) != 0 || cutscene_forced, blocked)
    } else {
        (byte(SECOND_QUEUE) != 0 || crate::script_watch::cutscene_plays(), false)
    };
    // SAFETY: `BASE` is the verified title image and this is the phase-17 thread.
    let far = !seen && far_placed && !far_blocked && unsafe { is_far(base) };
    let calm_held_by = if calm_on && !nothing_to_do && (seen || !(rest_on || (far_on && far) || forced_unseen)) {
        // SAFETY: `READ_BY`, `FAR_READ_BY`, and `view_guards` are verified before `CALM_SIM_READY` is set.
        unsafe { calm_hold_reason(base, calm_hint) }
    } else {
        None
    };
    let (runs, calm_outcome) = {
        let mut state = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let (turn, owed, hold) = &mut *state;
        let (runs, outcome) = decide_frame(
            turn,
            hold,
            FrameInput { seen, nothing_to_do, forced_unseen, rest_on, far_on, far, calm_on, calm_held_by, now_us },
        );
        see_to_clocks(owed, runs);
        (runs, outcome)
    };
    record_calm(calm_outcome);
    // (Counted by what the picture shows, also while held off: so one run says how often there is anything to win.)
    FRAMES[if seen { F_SEEN } else if runs { F_UNSEEN_RAN } else { F_LEFT_OUT }].fetch_add(1, Relaxed);
    if far {
        FRAMES[F_FAR].fetch_add(1, Relaxed);
    }
    if runs {
        // SAFETY: the function this stands in for, with its argument.
        unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(u32)>(ORIGINAL.load(Acquire))(flag) };
    }
}

/// For the log: in how many frames `water_calm` was calm (and left phase 17 out at 30 Hz) and what held the others.
pub(crate) fn calm_line() -> Option<String> {
    let c: [u64; 14] = std::array::from_fn(|n| CALM_FRAMES[n].swap(0, Relaxed));
    calm_told(&c)
}

fn calm_told(c: &[u64; 14]) -> Option<String> {
    let calm = c[CF_CALM_RAN] + c[CF_CALM_LEFT_OUT];
    let seen = c[CF_SEEN_LIST] + c[CF_SEEN_OCEAN] + c[CF_SEEN_LOCAL] + c[CF_INDOOR];
    let guards = c[CF_QUEUE] + c[CF_RAYS] + c[CF_CUTSCENE] + c[CF_CAMERA] + c[CF_HIZ] + c[CF_OTHER];
    let total = calm + seen + c[CF_COOLDOWN] + c[CF_CONSUMERS] + guards;
    (total > 0).then(|| {
        format!(
            "calm water: calm in {calm} of {total} frames ({} left out at 30 Hz); held by {seen} seen ({} list, {} ocean, {} local/near, {} indoor), {} 0.25s hold, {} boats/bodies/lookups, {guards} guards ({} queue, {} rays, {} cutscene/mode, {} cut/close/aim, {} hiz, {} other)",
            c[CF_CALM_LEFT_OUT],
            c[CF_SEEN_LIST],
            c[CF_SEEN_OCEAN],
            c[CF_SEEN_LOCAL],
            c[CF_INDOOR],
            c[CF_COOLDOWN],
            c[CF_CONSUMERS],
            c[CF_QUEUE],
            c[CF_RAYS],
            c[CF_CUTSCENE],
            c[CF_CAMERA],
            c[CF_HIZ],
            c[CF_OTHER],
        )
    })
}

/// For the log: in how many frames since the last time it ran for nobody, and how many were left out.
pub(crate) fn line() -> Option<String> {
    let c: [u64; 8] = std::array::from_fn(|n| FRAMES[n].swap(0, Relaxed));
    let (seen, unseen, left_out, far) = (c[F_SEEN], c[F_UNSEEN_RAN], c[F_LEFT_OUT], c[F_FAR]);
    (seen + unseen + left_out > 0).then(|| {
        if FAR_PLACED.load(Relaxed) {
            format!(
                "the water: in the picture in {seen} frames; not in it in {} ({far} far; held: {} mirror, {} rays, {} cutscene, {} mode), and left out of {left_out} of those",
                unseen + left_out,
                c[F_HELD_MIRROR],
                c[F_HELD_RAYS],
                c[F_HELD_CUTSCENE],
                c[F_HELD_MODE],
            )
        } else {
            format!("the water: in the picture in {seen} frames; not in it in {}, and left out of {left_out} of those", unseen + left_out)
        }
    })
}

/// The pieces of [`READ_BY`] that read the two bytes [`goes_beside`] goes by.
const BESIDE: std::ops::Range<usize> = 1..3;

/// Whether the title's word for this frame is that the water goes to the second queue, and there is some to work out. (`second`: [`SECOND_QUEUE`].)
fn is_beside(second: u8, nothing_to_do: u8) -> bool {
    second != 0 && nothing_to_do == 0
}

/// The same for the frame the title has prepared last; `false` where its code is not the one expected. For counting alone: nothing goes by it.
///
/// # Safety
/// `base`: where the title's program is mapped.
pub(super) unsafe fn goes_beside(base: usize) -> bool {
    static KNOWN: OnceLock<bool> = OnceLock::new();
    // SAFETY: code and two bytes of data of the program mapped at `base`, by contract.
    unsafe {
        *KNOWN.get_or_init(|| READ_BY[BESIDE].iter().all(|(at, code)| std::slice::from_raw_parts((base + at) as *const u8, code.len()) == *code))
            && is_beside(
                (*((base + SECOND_QUEUE) as *const AtomicU8)).load(Acquire),
                (*((base + NOTHING_TO_DO) as *const AtomicU8)).load(Acquire),
            )
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let want_rest = WATER_REST.wanted();
    let want_far = WATER_FAR.wanted();
    let want_calm = WATER_CALM.wanted();
    if !want_rest && !want_far && !want_calm {
        return;
    }
    // SAFETY: code of the program mapped at `base`, by contract.
    let mismatch = |table: &[(usize, &[u8])]| {
        table
            .iter()
            .find(|(at, code)| unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) } != *code)
            .map(|(at, _)| format!("+{at:#x} is not the code expected"))
    };
    if let Some(why) = mismatch(&READ_BY) {
        if want_rest {
            WATER_REST.is_not(&why);
        }
        if want_far {
            WATER_FAR.is_not(&why);
        }
        if want_calm {
            WATER_CALM.is_not(&why);
        }
        return;
    }
    // `WATER_FAR` and `WATER_CALM` both read `FAR_READ_BY` (consumers/lookups) and `view_guards`; `WATER_FAR` also calls `RAYS`.
    let consumers_err = if want_far || want_calm {
        mismatch(&FAR_READ_BY).or_else(|| {
            // SAFETY: code of the program mapped at `base`, by contract.
            unsafe { view_guards::verify(base) }.err()
        })
    } else {
        None
    };
    let far_ok = want_far && match consumers_err.clone().or_else(|| mismatch(&FAR_EXTRA_CODE)) {
        Some(why) => {
            WATER_FAR.is_not(&why);
            false
        }
        None => true,
    };
    let calm_ok = want_calm && match consumers_err {
        Some(why) => {
            WATER_CALM.is_not(&why);
            false
        }
        None => true,
    };
    if !want_rest && !far_ok && !calm_ok {
        return;
    }
    BASE.store(base, Release);
    // SAFETY: by contract; the bytes are compared, and ours takes what the engine's does.
    match unsafe { super::before(base, &SIMULATE, simulate as *const () as usize, &ORIGINAL, "the water") } {
        Ok(()) => {
            if want_rest {
                WATER_REST.is_there("the water is worked out 30 times a second while none is in the picture");
            }
            if far_ok {
                FAR_PLACED.store(true, Release);
                WATER_FAR.is_there("the water rests while none is in the picture or near anything");
            }
            if calm_ok {
                // (`WATER_CALM.is_there` is announced by `water_hidden::install` once `0xF6B0B7` is also hooked.)
                CALM_SIM_READY.store(true, Release);
            }
        }
        Err(e) => {
            if want_rest {
                WATER_REST.is_not(&e);
            }
            if far_ok {
                WATER_FAR.is_not(&e);
            }
            if calm_ok {
                WATER_CALM.is_not(&e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(fps: u64, frames: u64) -> Vec<bool> {
        let mut turn = Turn { due_us: 0 };
        (0..frames).map(|n| turn.runs(false, n * 1_000_000 / fps)).collect()
    }

    #[test]
    fn unseen_it_runs_thirty_times_a_second_and_never_less_than_the_console() {
        for fps in [31, 45, 52, 60, 72, 90, 120, 144, 240] {
            let ran = runs(fps, fps * 20).into_iter().filter(|ran| *ran).count();
            assert!((590..=620).contains(&ran), "{fps}: {ran}");
        }
        for fps in [20, 25, 30] {
            assert!(runs(fps, 300).iter().all(|ran| *ran), "{fps}");
        }
    }

    #[test]
    fn a_frame_that_must_always_runs() {
        let mut turn = Turn { due_us: 0 };
        assert!((0..100).all(|n| turn.runs(true, n * 5_000)));
        // Out of the picture: the last run was just now. Back in it: at once.
        assert!(!turn.runs(false, 500_000) && turn.runs(true, 505_000));
        // Nothing for long: one run, and then by turns again.
        assert!(turn.runs(false, 9_000_000) && !turn.runs(false, 9_010_000));
    }

    #[test]
    fn far_unseen_rests_and_wakes_on_first_frame() {
        let mut turn = Turn { due_us: 0 };
        // Both off: every frame runs even when far.
        assert!((0..60).all(|n| runs_this_frame(&mut turn, false, false, false, true, n * 13_333)));
        // WATER_FAR on (with or without WATER_REST): far unseen frames rest completely.
        for rest_on in [false, true] {
            let mut turn = Turn { due_us: 0 };
            assert!((0..240).all(|n| !runs_this_frame(&mut turn, false, rest_on, true, true, 1_000_000 + n * 13_333)));
            // Water enters the picture: runs on the very first frame.
            assert!(runs_this_frame(&mut turn, true, rest_on, true, false, 5_000_000));
            // Back to far unseen -> rests again; then a boat/plane/lookup nears after >1 period -> runs on frame 0.
            assert!(!runs_this_frame(&mut turn, false, rest_on, true, true, 5_013_333));
            assert!(runs_this_frame(&mut turn, false, rest_on, true, false, 6_000_000));
        }
    }

    /// The title's own clock (`+0x4FEFB40`): so many ticks in ten seconds, also with frames left out.
    #[test]
    fn the_waters_time_goes_on() {
        for fps in [31u64, 45, 60, 72, 90, 120, 240] {
            let (mut owed, mut sum, step) = (Owed::default(), 0.0f32, 1.0 / fps as f32);
            let mut ticks = 0;
            for ran in runs(fps, fps * 10) {
                if !ran {
                    owed.left_out(0, step);
                    continue;
                }
                sum = owed.paid(0, sum, step).unwrap_or(sum) + step.min(TICK);
                ticks += u32::from(sum >= TICK);
                while sum >= TICK {
                    sum -= TICK;
                }
            }
            assert!((294..=302).contains(&ticks), "{fps}: {ticks}");
        }
    }

    #[test]
    fn a_clock_that_stands_is_owed_and_paid_nothing() {
        let mut owed = Owed::default();
        for step in [0.0, -1.0, f32::NAN] {
            owed.left_out(0, step);
        }
        assert_eq!((owed.0, owed.paid(0, 0.01, 0.01)), ([0.0; 4], None));
        (0..9).for_each(|_| owed.left_out(0, 5.0));
        assert_eq!(owed.0[0], TICK);
        for (sum, step) in [(0.03, 0.0), (0.03, f32::NAN), (f32::NAN, 0.01), (0.5, 0.01), (-0.1, 0.01)] {
            assert_eq!(owed.paid(0, sum, step), None, "{sum} {step}");
        }
        let given = [([0, 0], 0, 0), ([0, 0], 2, 0), ([1, 0], 0, 0), ([0, 1], 0, 0), ([0, 0], 1, 0), ([0, 0], 0, 1)];
        assert_eq!(given.map(|(paused, one, stopped)| step_of(0.02, paused, one, stopped)), [0.02, 0.02, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn it_goes_beside_only_with_the_titles_word_and_something_to_do() {
        assert_eq!([(0, 0), (1, 0), (0, 1), (1, 1)].map(|(second, nothing)| is_beside(second, nothing)), [false, true, false, false]);
    }

    #[test]
    fn is_far_wakes_on_planes_stirs_bodies_hulls_scripts_and_lookups() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        // SAFETY: isolated reserved address range owned and freed by this test.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 0xABC_0000, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        let of_grids = MANAGERS.iter().flat_map(|m| [SET_UP_ANEW, PLANES, STIRRED, BODIES_TURN, BODIES, BODIES + BODIES_STRIDE].map(|f| m + f));
        for at in of_grids.chain([NOTHING_TO_DO, IN_WATER, NO_BODIES, HULLS, STIRRED_BY_SCRIPTS, LOOKUPS_COUNT, LOOKUPS_LIST]) {
            // SAFETY: committing pages inside our reserved range.
            unsafe { assert!(!VirtualAlloc((base + (at & !0xFFF)) as *const _, 0x2000, MEM_COMMIT, PAGE_READWRITE).is_null()) };
        }
        let mut planes_list = [0i32; 4];
        let mut stirred_list = [0i32; 4];
        let mut scripts_list = [0i32; 16];
        let mut lookups = vec![0u32; 2 * LOOKUP_STRIDE / 4];
        // SAFETY: all pointers live for this test and point into committed pages.
        unsafe {
            assert!(is_far(base));

            *((base + NOTHING_TO_DO) as *mut u8) = 1;
            assert!(!is_far(base));
            *((base + NOTHING_TO_DO) as *mut u8) = 0;

            *((base + IN_WATER) as *mut u8) = 1;
            assert!(!is_far(base));
            *((base + IN_WATER) as *mut u8) = 0;

            *((base + HULLS) as *mut i32) = 1;
            assert!(!is_far(base));
            *((base + HULLS) as *mut i32) = 0;

            *((base + STIRRED_BY_SCRIPTS) as *mut usize) = scripts_list.as_mut_ptr() as usize;
            scripts_list[SCRIPTS_COUNT / 4] = 1;
            assert!(!is_far(base));
            scripts_list[SCRIPTS_COUNT / 4] = 0;
            assert!(is_far(base));

            *((base + MANAGERS[0] + SET_UP_ANEW) as *mut u8) = 1;
            assert!(!is_far(base));
            *((base + MANAGERS[0] + SET_UP_ANEW) as *mut u8) = 0;

            *((base + MANAGERS[1] + PLANES) as *mut usize) = planes_list.as_mut_ptr() as usize;
            planes_list[LIST_COUNT / 4] = 1;
            assert!(!is_far(base));
            planes_list[LIST_COUNT / 4] = 0;

            *((base + MANAGERS[0] + STIRRED) as *mut usize) = stirred_list.as_mut_ptr() as usize;
            stirred_list[LIST_COUNT / 4] = 1;
            assert!(!is_far(base));
            stirred_list[LIST_COUNT / 4] = 0;

            // Active body side for turn == 0 is index 1; index 0 is the previous frame's slot.
            *((base + MANAGERS[1] + BODIES) as *mut i32) = 2;
            assert!(is_far(base));
            *((base + MANAGERS[1] + BODIES + BODIES_STRIDE) as *mut i32) = 1;
            assert!(!is_far(base));
            *((base + NO_BODIES) as *mut u8) = 1;
            assert!(is_far(base));
            *((base + NO_BODIES) as *mut u8) = 0;
            *((base + MANAGERS[1] + BODIES + BODIES_STRIDE) as *mut i32) = 0;

            // Height-lookup buckets: state 0 is idle, non-zero wakes up, count > MAX_LOOKUPS wakes up.
            *((base + LOOKUPS_LIST) as *mut usize) = lookups.as_mut_ptr() as usize;
            *((base + LOOKUPS_COUNT) as *mut u32) = 2;
            assert!(is_far(base));
            lookups[(LOOKUP_STRIDE + LOOKUP_STATE) / 4] = 1;
            assert!(!is_far(base));
            lookups[(LOOKUP_STRIDE + LOOKUP_STATE) / 4] = 0;
            assert!(is_far(base));
            *((base + LOOKUPS_COUNT) as *mut u32) = (MAX_LOOKUPS + 1) as u32;
            assert!(!is_far(base));

            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }

    /// What the displacement at `at` of a piece of `table` reaches; the instruction has `after` bytes more behind it.
    fn reached_in(table: &[(usize, &[u8])], piece: usize, at: usize, after: usize) -> usize {
        let (rva, code) = table[piece];
        (rva + at + 4 + after).wrapping_add_signed(i32::from_le_bytes(code[at..at + 4].try_into().unwrap()) as isize)
    }

    fn reached(piece: usize, at: usize, after: usize) -> usize {
        reached_in(&READ_BY, piece, at, after)
    }

    #[test]
    fn the_places_are_the_ones_the_engines_code_names() {
        assert_eq!([reached(0, 3, 0), reached(0, 9, 0)], IN_PICTURE);
        assert_eq!((reached(1, 2, 0), reached(2, 2, 1)), (SECOND_QUEUE, NOTHING_TO_DO));
        assert_eq!([reached(3, 3, 0), reached(4, 3, 0)], MANAGERS);
        assert_eq!(usize::from(READ_BY[5].1[2]), STOPPED);
        assert_eq!((reached(6, 2, 1), reached(6, 10, 0), reached(7, 2, 1)), (PAUSED[0], READ_BY[7].0, PAUSED[1]));
        assert_eq!((reached(8, 2, 1), reached(8, 13, 0)), (PAUSED_IF_ONE, STEP));
        let within = usize::from(READ_BY[11].1[8]);
        assert_eq!([9, 10].map(|piece: usize| u32::from_le_bytes(READ_BY[piece].1[3..7].try_into().unwrap()) as usize + within), SUMS);
        // What counts the water on the second queue reads these two and no others.
        assert_eq!(READ_BY[BESIDE].iter().map(|(at, _)| *at).collect::<Vec<_>>(), [READ_BY[1].0, READ_BY[2].0]);
        // The first piece of the phase behind what our jump takes.
        assert_eq!(READ_BY[2].0, SIMULATE.rva + SIMULATE.entry.len());
    }

    #[test]
    fn the_far_places_are_the_ones_the_engines_code_names() {
        let u32_at = |piece: usize, at: usize| u32::from_le_bytes(FAR_READ_BY[piece].1[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(reached_in(&FAR_READ_BY, 0, 2, 0), IN_WATER);
        assert_eq!(u32_at(1, 3), PLANES);
        assert_eq!(usize::from(FAR_READ_BY[2].1[3]), LIST_COUNT);
        assert_eq!(u32_at(3, 3), STIRRED);
        assert_eq!(reached_in(&FAR_READ_BY, 4, 3, 0), STIRRED_BY_SCRIPTS);
        assert_eq!((usize::from(FAR_READ_BY[4].1[9]), usize::from(FAR_READ_BY[4].1[12])), (SCRIPTS_COUNT, LIST_COUNT));
        assert_eq!(u32_at(5, 2), SET_UP_ANEW);
        assert_eq!(u32_at(6, 2), BODIES_TURN);
        assert_eq!((u32_at(7, 3), u32_at(7, 10)), (BODIES_STRIDE, BODIES));
        assert_eq!(reached_in(&FAR_READ_BY, 8, 2, 0), NO_BODIES);
        assert_eq!(reached_in(&FAR_READ_BY, 9, 2, 0), HULLS);
        assert_eq!(reached_in(&FAR_READ_BY, 10, 2, 1), LOOKUPS_COUNT);
        assert_eq!((u32_at(11, 3), reached_in(&FAR_READ_BY, 11, 10, 0), u32_at(11, 18)), (LOOKUP_STRIDE, LOOKUPS_LIST, LOOKUP_STATE));
    }

    #[test]
    fn calm_runs_at_30hz_never_0hz_and_wakes_on_frame_0_with_025s_hold() {
        // At 60, 75, and 90 fps in calm state: 30 Hz (never 0 Hz even when `far_on && far` are true).
        for fps in [60u64, 75, 90] {
            let mut turn = Turn { due_us: 0 };
            let mut hold = CalmHold::default();
            let frames = fps * 10;
            let mut ran_count = 0u64;
            let mut left_out = 0u64;
            for n in 0..frames {
                let (ran, outcome) = decide_frame(
                    &mut turn,
                    &mut hold,
                    FrameInput {
                        seen: true,
                        nothing_to_do: false,
                        forced_unseen: false,
                        rest_on: true,
                        far_on: true,
                        far: true,
                        calm_on: true,
                        calm_held_by: None,
                        now_us: n * 1_000_000 / fps,
                    },
                );
                assert_eq!(outcome, CalmOutcome::Calm { ran }, "fps={fps} n={n}");
                if ran {
                    ran_count += 1;
                } else {
                    left_out += 1;
                }
            }
            assert!((295..=305).contains(&ran_count), "fps={fps}: expected ~300 runs in 10s, got {ran_count}");
            assert!(left_out > 0, "fps={fps}: expected skipped calm frames");
        }

        // Frame-0 wake when calm drops, followed by an exact 0.25 s (`250_000 us`) full-rate holdover.
        let mut turn = Turn { due_us: 0 };
        let mut hold = CalmHold::default();
        let make = |now_us, calm_on, held_by| FrameInput {
            seen: true,
            nothing_to_do: false,
            forced_unseen: false,
            rest_on: false,
            far_on: false,
            far: false,
            calm_on,
            calm_held_by: held_by,
            now_us,
        };
        assert_eq!(decide_frame(&mut turn, &mut hold, make(0, true, None)), (true, CalmOutcome::Calm { ran: true }));
        assert_eq!(decide_frame(&mut turn, &mut hold, make(16_666, true, None)), (false, CalmOutcome::Calm { ran: false }));

        // Water peeks round a corner at t = 20_000: MUST run on frame 0 immediately.
        assert_eq!(decide_frame(&mut turn, &mut hold, make(20_000, true, Some(CalmOutcome::HeldSeenList))), (true, CalmOutcome::HeldSeenList));
        // Still held at full rate at t = 269_999 (1 us before 0.25 s expires).
        assert_eq!(decide_frame(&mut turn, &mut hold, make(269_999, true, None)), (true, CalmOutcome::HeldCooldown));
        // At t = 270_000 (exact 0.25 s after 20_000), calm resumes (30 Hz -> skipped 1 us after the previous run).
        assert_eq!(decide_frame(&mut turn, &mut hold, make(270_000, true, None)), (false, CalmOutcome::Calm { ran: false }));

        // A boat/lookup wake during cooldown extends the 0.25 s window from the new wake time.
        assert_eq!(decide_frame(&mut turn, &mut hold, make(300_000, true, Some(CalmOutcome::HeldConsumers))), (true, CalmOutcome::HeldConsumers));
        assert_eq!(decide_frame(&mut turn, &mut hold, make(549_999, true, None)), (true, CalmOutcome::HeldCooldown));
        assert_eq!(decide_frame(&mut turn, &mut hold, make(550_000, true, None)), (false, CalmOutcome::Calm { ran: false }));

        // Live toggle off -> full rate immediately (`Inactive`); toggle back on -> calm immediately (no stale hold).
        assert_eq!(decide_frame(&mut turn, &mut hold, make(600_000, false, None)), (true, CalmOutcome::Inactive));
        assert_eq!(decide_frame(&mut turn, &mut hold, make(616_666, true, None)), (false, CalmOutcome::Calm { ran: false }));

        // `!seen` with only `WATER_CALM` on still paces at 30 Hz (never 0 Hz), while `WATER_FAR` still rests at 0 Hz when `!seen`.
        let mut unseen_calm = make(700_000, true, None);
        unseen_calm.seen = false;
        assert_eq!(decide_frame(&mut turn, &mut hold, unseen_calm), (true, CalmOutcome::Calm { ran: true }));
        unseen_calm.now_us = 716_666;
        assert_eq!(decide_frame(&mut turn, &mut hold, unseen_calm), (false, CalmOutcome::Calm { ran: false }));
        unseen_calm.far_on = true;
        unseen_calm.far = true;
        unseen_calm.now_us = 900_000;
        assert_eq!(decide_frame(&mut turn, &mut hold, unseen_calm), (false, CalmOutcome::Inactive));
    }

    #[test]
    fn has_water_consumers_wakes_on_active_water_but_not_empty_hidden_planes() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        // SAFETY: isolated reserved address range owned and freed by this test.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 0xABC_0000, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        let of_grids = MANAGERS.iter().flat_map(|m| [SET_UP_ANEW, PLANES, STIRRED, BODIES_TURN, BODIES, BODIES + BODIES_STRIDE].map(|f| m + f));
        for at in of_grids.chain([NOTHING_TO_DO, IN_WATER, NO_BODIES, HULLS, STIRRED_BY_SCRIPTS, LOOKUPS_COUNT, LOOKUPS_LIST]) {
            // SAFETY: committing pages inside our reserved range.
            unsafe { assert!(!VirtualAlloc((base + (at & !0xFFF)) as *const _, 0x2000, MEM_COMMIT, PAGE_READWRITE).is_null()) };
        }
        let mut planes_list = [0i32; 4];
        let mut stirred_list = [0i32; 4];
        let mut scripts_list = [0i32; 16];
        let mut lookups = vec![0u32; 2 * LOOKUP_STRIDE / 4];
        // SAFETY: all pointers live for this test and point into committed pages.
        unsafe {
            assert!(!has_water_consumers(base));

            // An empty hidden water plane in the 256 m box blocks `is_far` (0 Hz) but does NOT block `water_calm` (30 Hz).
            *((base + MANAGERS[1] + PLANES) as *mut usize) = planes_list.as_mut_ptr() as usize;
            planes_list[LIST_COUNT / 4] = 1;
            assert!(!has_water_consumers(base));
            assert!(!is_far(base));
            planes_list[LIST_COUNT / 4] = 0;

            // Boats, swimmers, disturbers, scripts, setup anew, camera in water, and height lookups all wake `has_water_consumers`.
            *((base + HULLS) as *mut i32) = 1;
            assert!(has_water_consumers(base));
            *((base + HULLS) as *mut i32) = 0;

            *((base + IN_WATER) as *mut u8) = 1;
            assert!(has_water_consumers(base));
            *((base + IN_WATER) as *mut u8) = 0;

            *((base + STIRRED_BY_SCRIPTS) as *mut usize) = scripts_list.as_mut_ptr() as usize;
            scripts_list[SCRIPTS_COUNT / 4] = 1;
            assert!(has_water_consumers(base));
            scripts_list[SCRIPTS_COUNT / 4] = 0;

            *((base + MANAGERS[0] + SET_UP_ANEW) as *mut u8) = 1;
            assert!(has_water_consumers(base));
            *((base + MANAGERS[0] + SET_UP_ANEW) as *mut u8) = 0;

            *((base + MANAGERS[0] + STIRRED) as *mut usize) = stirred_list.as_mut_ptr() as usize;
            stirred_list[LIST_COUNT / 4] = 1;
            assert!(has_water_consumers(base));
            stirred_list[LIST_COUNT / 4] = 0;

            *((base + MANAGERS[1] + BODIES + BODIES_STRIDE) as *mut i32) = 1;
            assert!(has_water_consumers(base));
            *((base + NO_BODIES) as *mut u8) = 1;
            assert!(!has_water_consumers(base));
            *((base + NO_BODIES) as *mut u8) = 0;
            *((base + MANAGERS[1] + BODIES + BODIES_STRIDE) as *mut i32) = 0;

            *((base + LOOKUPS_LIST) as *mut usize) = lookups.as_mut_ptr() as usize;
            *((base + LOOKUPS_COUNT) as *mut u32) = 2;
            assert!(!has_water_consumers(base));
            lookups[(LOOKUP_STRIDE + LOOKUP_STATE) / 4] = 1;
            assert!(has_water_consumers(base));

            VirtualFree(base as *mut _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn calm_log_line_counts_calm_and_all_hold_reasons() {
        assert!(calm_told(&[0; 14]).is_none());
        let line = calm_told(&[60, 120, 5, 4, 3, 2, 15, 7, 1, 2, 3, 4, 5, 6]).unwrap();
        assert_eq!(
            line,
            "calm water: calm in 180 of 237 frames (120 left out at 30 Hz); held by 14 seen (5 list, 4 ocean, 3 local/near, 2 indoor), 15 0.25s hold, 7 boats/bodies/lookups, 21 guards (1 queue, 2 rays, 3 cutscene/mode, 4 cut/close/aim, 5 hiz, 6 other)"
        );
    }
}
