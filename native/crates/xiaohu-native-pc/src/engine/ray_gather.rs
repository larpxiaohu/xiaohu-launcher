//! What rays can hit is gathered by a walk of our own, in the engine's place (`XIAOHU_NATIVE_PC_RAY_GATHER=1`; off until it is measured).
//!
//! In every frame with rays one recording job ("g-buffer, ray-tracing structures", render phase 78, `+0x93CD30`) goes through the engine's things that rays
//! could hit, some thousands, and makes an instance of each ([`place::WALK`]). Of 78 looks at threads that were in that job, 54 found them in this walk, many
//! of them waiting for memory; the job takes 4.4 to 5.7 ms on a Ryzen 7 9800X3D. The rest of it is ours and the engine's: what is built, and what is copied.
//!
//! **EngineHook** has written the walk anew, by the engine's rules (`xiaohu-native-ray-gather`), and this module follows its adapter: the *look* only
//! reads, for blocks of 64 entries, with several of them on their way at once; the *commit* then does what changes anything, entry by entry in the engine's
//! order and through the engine's own functions, on the thread the engine gave the job. With [`helper::PROCESSORS`] processors or more a thread of ours looks
//! at blocks ahead meanwhile ([`helper`]). Nobody waits for it: a block it has not done is looked at here.
//!
//! **Nothing is put in place unless every byte is as expected**: the whole of the engine's functions the walk stands for ([`SAME`]), and the calls in them.
//! Else the engine's walk stays, and the log says why. What a walk of ours cannot have (a helper, the thread's own kind) it goes without.
//!
//! | `XIAOHU_NATIVE_PC_RAY_GATHER` | |
//! |---|---|
//! | `1` | our walk |
//! | `2` | a check: our look first, then the engine's walk, whose every call is held against what the look says it will be ([`check`]). Slower than either. |
//! | `3` | our walk without the helper |
//!
//! `XIAOHU_NATIVE_PC_PARTS=ray_gather` has both walks by turns in one run, and the log's line has the time of each, of the whole job, and how much each made.
//!
//! From **EngineHook** 3.3 by SavageCore and the EngineHook contributors (`crates/enginehook-adapter/src/rt_gather`), GPL-3.0-or-later; changed for Xiaohu
//! Native on 31 December 2026: our own checks before anything is put in place, going on without a helper where theirs ends the program, other measuring.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::time::Instant;

use xiaohu_native_ray_gather::compare::ARMS;
use xiaohu_native_ray_gather::entry::{SimplerCounts, Unported};
use xiaohu_native_ray_gather::lanes;
use xiaohu_native_ray_gather::mem::{Memory, Process};
use xiaohu_native_ray_gather::walk::records;

use super::parts::{RAY_GATHER, RAY_SIMPLER};

mod asked;
mod check;
mod hand;
mod helper;
mod place;
#[cfg(test)]
mod tests;
mod walk;

const SWITCH: &str = "XIAOHU_NATIVE_PC_RAY_GATHER";
const SIMPLER_FROM_SWITCH: &str = "XIAOHU_NATIVE_PC_RAY_SIMPLER_FROM";
const SIMPLER_FROM_DEFAULT: f32 = 8.0;
const SIMPLER_FROM_MIN: f32 = 0.0;
const SIMPLER_FROM_MAX: f32 = 100.0;

/// A call in the engine's code: where it is, and what it calls. (`E8` and the way there.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Call(usize, usize);

impl Call {
    fn code(self) -> [u8; 5] {
        let way = (self.1 as i64 - (self.0 as i64 + 5)) as i32;
        let mut code = [0xE8; 5];
        code[1..].copy_from_slice(&way.to_le_bytes());
        code
    }
}

/// The walk's one call, and that of the whole job (which is only timed).
const WALKS: Call = Call(0x16E_FAB6, place::WALK);
const JOB: Call = Call(0x93_CD9C, 0x16E_F290);

/// Which call of the engine's walk it is, for the check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Of {
    Geometry,
    Instance,
    /// The instance of one place of a thing that stands in several.
    Spot,
    /// ... of one strand of a thing with pieces of its own.
    Strand,
    /// ... of one strand of a merged body, by the body's own geometry, or by the thing's.
    Within,
    Apart,
    /// The scene's own instance, behind the loop.
    Scene,
    /// One of the engine's functions does the whole entry; which of [`ARMS`].
    Given(usize),
    /// The function for simple models, for one strand of a thing with parts of its own.
    Part,
    NearThing,
    NearStrand,
    Tail,
    Tagged,
}

/// All calls of the walk that the commit makes too.
#[rustfmt::skip]
const CALLS: [(Of, Call); 19] = [
    (Of::Geometry, Call(0x326_AF31, place::GEOMETRY)),
    (Of::Instance, Call(0x326_B1BC, place::INSTANCE)),
    (Of::Spot, Call(0x326_447F, place::INSTANCE)),
    (Of::Within, Call(0x326_5669, place::INSTANCE)),
    (Of::Strand, Call(0x326_578C, place::INSTANCE)),
    (Of::Apart, Call(0x326_5910, place::INSTANCE)),
    (Of::Scene, Call(0x326_5FBF, place::INSTANCE)),
    (Of::Given(0), Call(0x326_28E2, place::GIVEN[0])),
    (Of::Given(1), Call(0x326_2985, place::GIVEN[1])),
    (Of::Given(2), Call(0x326_293F, place::GIVEN[2])),
    (Of::Given(3), Call(0x326_2997, place::GIVEN[3])),
    (Of::Given(4), Call(0x326_5D75, place::GIVEN[4])),
    (Of::Given(5), Call(0x326_2B2C, place::GIVEN[5])),
    (Of::Given(6), Call(0x326_2B54, place::GIVEN[6])),
    (Of::Part, Call(0x326_3480, place::GIVEN[4])),
    (Of::NearThing, Call(0x326_306E, place::NEAR)),
    (Of::NearStrand, Call(0x326_4DDF, place::NEAR)),
    (Of::Tail, Call(0x326_5FE5, place::TAIL)),
    (Of::Tagged, Call(0x326_37B9, place::TAGGED)),
];

/// The engine's functions that are done anew here, whole: where, how long, and what [`sum`] gives of their bytes. The walk, what it calls for each piece, and
/// the four that say how strands fade.
const SAME: [(usize, usize, u64); 6] = [
    (place::WALK, 0x408B, 0xDE35_3273_09C5_D2E2),
    (0x326_AD60, 0x476, 0xE883_E2B5_013C_7F84),
    (place::FADE_SHARED, 0x383, 0x1299_6868_A065_5AE2),
    (place::FADE_SHARED_FIRST, 0x2FA, 0x50B3_B6E9_FF20_E54C),
    (place::FADE_OWN, 0x66, 0x8517_E734_3642_B2D1),
    (place::FADE_OWN_FIRST, 0x1BF, 0xB9D0_A5D3_9318_7EC6),
];

/// FNV-1a.
fn sum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xCBF2_9CE4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01B3))
}

/// Whether the engine's code is the one that is written anew here; else where it is not.
///
/// # Safety
/// The program of this build is mapped at `base`.
unsafe fn is_it(base: usize) -> Result<(), usize> {
    // SAFETY: by contract.
    let code = |at: usize, len: usize| unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) };
    if let Some((at, ..)) = SAME.iter().find(|(at, len, is)| sum(code(*at, *len)) != *is) {
        return Err(*at);
    }
    let calls = CALLS.iter().map(|(_, call)| call).chain([&WALKS, &JOB]);
    match calls.into_iter().find(|call| code(call.0, 5) != call.code()) {
        Some(call) => Err(call.0),
        None => Ok(()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Ours,
    Check,
    Alone,
}

fn mode(word: Option<&str>) -> Mode {
    match word.map(str::trim) {
        Some("2") => Mode::Check,
        Some("3") => Mode::Alone,
        _ => Mode::Ours,
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);

/// An `F` at `at` in the engine.
///
/// # Safety
/// There is a function with the signature `F`, and [`BASE`] is set.
unsafe fn engines<F: Copy>(at: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    // SAFETY: by contract.
    unsafe { std::mem::transmute_copy(&(BASE.load(Acquire) + at)) }
}

/// What walks of one kind took and made since the last line: how many, nanoseconds, entries, instances, records of materials.
type Sums = [AtomicU64; 5];
/// Of the engine's walk and of ours.
static WALKED: [Sums; 2] = [const { [const { AtomicU64::new(0) }; 5] }; 2];
/// The same of the whole job: how many, and nanoseconds.
static JOBS: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];

/// Distance threshold squared (metres^2) from which [`RAY_SIMPLER`] steps RT models to a simpler level.
static SIMPLER_FROM_SQ: AtomicU32 = AtomicU32::new((SIMPLER_FROM_DEFAULT * SIMPLER_FROM_DEFAULT).to_bits());
/// Updated once per frame in [`frame`] so RT walks never take locks to check cutscene state.
static SIMPLER_CUTSCENE: AtomicBool = AtomicBool::new(false);
/// Since the last log line: `[walks_on, walks_off, composites, simple, general, near_kept, guarded_kept]`.
static SIMPLER: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn add<const N: usize>(sums: &[AtomicU64; N], now: [u64; N]) {
    sums.iter().zip(now).for_each(|(sum, n)| _ = sum.fetch_add(n, Relaxed));
}

fn taken<const N: usize>(sums: &[AtomicU64; N]) -> [u64; N] {
    sums.each_ref().map(|sum| sum.swap(0, Relaxed))
}

fn parse_simpler_from(raw: Option<&str>) -> f32 {
    let Some(raw) = raw else { return SIMPLER_FROM_DEFAULT };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return SIMPLER_FROM_DEFAULT;
    }
    match trimmed.parse::<f32>() {
        Ok(v) if v.is_finite() => v.clamp(SIMPLER_FROM_MIN, SIMPLER_FROM_MAX),
        _ => SIMPLER_FROM_DEFAULT,
    }
}

/// Called once a frame from `render::frames::ends` so RT walks read cutscene state lock-free.
pub(crate) fn frame() {
    if RAY_SIMPLER.is_in_place() {
        SIMPLER_CUTSCENE.store(
            crate::script_watch::cutscene_plays() || super::is_looked_at_closely() || super::is_aiming(),
            Relaxed,
        );
    }
}

/// Sampled once at the start of each scene walk so the walk thread and helper thread share one setting.
pub(super) fn simpler_from_sq() -> (bool, f32) {
    if RAY_SIMPLER.is_in_place() && RAY_SIMPLER.works() && !SIMPLER_CUTSCENE.load(Relaxed) {
        (true, f32::from_bits(SIMPLER_FROM_SQ.load(Relaxed)))
    } else {
        (false, f32::INFINITY)
    }
}

pub(super) fn note_simpler(on: bool, counts: SimplerCounts) {
    add(
        &SIMPLER,
        [u64::from(on), u64::from(!on), counts.composites.into(), counts.simple.into(), counts.general.into(), counts.near_kept.into(), counts.guarded_kept.into()],
    );
}

fn simpler_said([walks_on, walks_off, composites, simple, general, near_kept, guarded_kept]: [u64; 7], from_m: f32, active: bool) -> Option<String> {
    if walks_on + walks_off == 0 {
        return None;
    }
    let stepped = composites + simple + general;
    let mode = if active { "ray_simpler: active" } else { "held off just now" };
    Some(format!(
        "simpler rays (from {from_m:.1} m): {walks_on} walks active ({walks_off} held off); {stepped} stepped [composites={composites} simple={simple} general={general}], \
         {near_kept} kept near, {guarded_kept} kept guarded ({mode})"
    ))
}

/// Periodic summary line for `render::hooks::others_lines` when [`RAY_SIMPLER`] is in place.
pub(crate) fn simpler_line() -> Option<String> {
    if !RAY_SIMPLER.is_in_place() {
        return None;
    }
    let from_m = f32::from_bits(SIMPLER_FROM_SQ.load(Relaxed)).sqrt();
    simpler_said(taken(&SIMPLER), from_m, RAY_SIMPLER.works())
}

/// How many instances the scene has, and records of materials all have together.
fn made(m: &Process, scene: u64) -> [u64; 2] {
    [m.u32(scene + 0x24).into(), m.u16(place::at(place::BUILD_WORD)).into()]
}

/// Runs a walk of `scene`, ours or not, and notes what it took and made.
fn noted(scene: usize, ours: bool, walk: impl FnOnce() -> usize) -> usize {
    // SAFETY: what is read here the walk reads or writes, on this very thread.
    let m = unsafe { Process::new() };
    let (s, began) = (scene as u64, Instant::now());
    let (entries, before) = (records(&m, s), made(&m, s));
    let answer = walk();
    let after = made(&m, s);
    let [instances, materials] = [0, 1].map(|n: usize| after[n].saturating_sub(before[n]));
    add(&WALKED[usize::from(ours)], [1, began.elapsed().as_nanos() as u64, entries.into(), instances, materials]);
    answer
}

/// In place of the engine's walk of a scene, which answers nothing.
extern "system" fn walks(scene: usize, b: usize, c: usize, d: usize) -> usize {
    if RAY_GATHER.works() {
        return noted(scene, true, || {
            walk::run(scene);
            0
        });
    }
    // SAFETY: the function this stands in for, with its arguments.
    noted(scene, false, || (unsafe { engines::<extern "system" fn(usize, usize, usize, usize) -> usize>(place::WALK) })(scene, b, c, d))
}

/// In place of the whole job's one call. (`in_full`: a byte.)
extern "system" fn job(in_full: usize) -> usize {
    let (began, ours) = (Instant::now(), RAY_GATHER.works());
    // SAFETY: the function this stands in for, with its argument.
    let answer = (unsafe { engines::<extern "system" fn(usize) -> usize>(JOB.1) })(in_full);
    add(&JOBS[usize::from(ours)], [1, began.elapsed().as_nanos() as u64]);
    answer
}

/// What one kind of walk came to, for a frame's job.
fn said(name: &str, [walks, nanos, entries, instances, materials]: [u64; 5], [jobs, whole]: [u64; 2]) -> Option<String> {
    let each = |n: u64| n as f64 / jobs.max(1) as f64;
    (walks > 0).then(|| {
        format!(
            "{name}: {:.2} of the job's {:.2} ms, {:.1} scenes with {:.0} things, {:.1} instances and {:.1} materials made",
            each(nanos) / 1e6,
            each(whole) / 1e6,
            each(walks),
            each(entries),
            each(instances),
            each(materials)
        )
    })
}

/// For the log: what it took since the last time.
pub(crate) fn line() -> Option<String> {
    if !RAY_GATHER.is_in_place() {
        return None;
    }
    if let Some(line) = check::line() {
        return Some(line);
    }
    let kinds = [(1, "by our walk"), (0, "by the engine's")];
    let both: Vec<_> = kinds.into_iter().filter_map(|(k, name): (usize, _)| said(name, taken(&WALKED[k]), taken(&JOBS[k]))).collect();
    (!both.is_empty()).then(|| format!("what rays can hit was gathered {}{}", both.join("; "), helper::said()))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    // (Without rays the scene rests: `ray_scene`.)
    let wants_simpler = RAY_SIMPLER.wanted();
    if !crate::render::finds_with_rays() || !RAY_GATHER.wanted() {
        if wants_simpler {
            RAY_SIMPLER.is_not("ray tracing or ray_gather is off");
        }
        return;
    }
    if !lanes::fits() {
        RAY_GATHER.is_not("the processor has no AVX2 and FMA");
        if wants_simpler {
            RAY_SIMPLER.is_not("ray_gather is not in place");
        }
        return;
    }
    // SAFETY: by contract.
    if let Err(at) = unsafe { is_it(base) } {
        RAY_GATHER.is_not(&format!("the program is another at +{at:#x}; the engine gathers what rays can hit itself"));
        if wants_simpler {
            RAY_SIMPLER.is_not("ray_gather is not in place");
        }
        return;
    }
    BASE.store(base, Release);
    let mode = mode(std::env::var(SWITCH).ok().as_deref());
    // SAFETY: by contract, and every call has just been compared; what goes in takes and gives what the engine's function does, and calls it.
    let put = |call: Call, ours: usize| unsafe { xiaohu_native_loader::call_site(base + call.0, &call.code(), ours) };
    let placed = if mode == Mode::Check {
        CALLS.iter().try_for_each(|(of, call)| put(*call, check::stand_in(*of))).and_then(|()| put(WALKS, check::walks as *const () as usize))
    } else {
        helper::take(mode == Mode::Ours && xiaohu_native_core::processors::usable() >= helper::PROCESSORS);
        put(JOB, job as *const () as usize).and_then(|()| put(WALKS, walks as *const () as usize))
    };
    // (Where one call could not be written, those that were still do what the engine's do: each goes on to the engine's function.)
    match placed {
        Err(e) => {
            RAY_GATHER.is_not(&e.to_string());
            if wants_simpler {
                RAY_SIMPLER.is_not("ray_gather is not in place");
            }
        }
        Ok(()) if mode == Mode::Check => {
            RAY_GATHER.is_there("what rays can hit is gathered by the engine, and each call it makes is held against our own look");
            if wants_simpler {
                RAY_SIMPLER.is_not("ray_gather is in check mode");
            }
        }
        Ok(()) => {
            RAY_GATHER.is_there(&format!("what rays can hit is gathered by a walk of our own ({}, {})", lanes::form().0, if helper::is_taken() { "with a helper" } else { "without a helper" }));
            if wants_simpler {
                let from_m = parse_simpler_from(std::env::var(SIMPLER_FROM_SWITCH).ok().as_deref());
                SIMPLER_FROM_SQ.store((from_m * from_m).to_bits(), Release);
                let _ = crate::script_watch::cutscene_plays();
                RAY_SIMPLER.is_there(&format!("ray-tracing structures use simpler models from {from_m:.1} m on while keeping full detail in the picture"));
            }
        }
    }
}

/// The function that does an entry of this kind.
fn given(arm: Unported) -> usize {
    place::GIVEN[ARMS.iter().position(|(is, _)| *is == arm).unwrap_or(0)]
}
