//! A frame in which the rays of the light around rest (`engine/gather_rest.rs` says which): of the title's passes for it only the last is run, with a program
//! of ours in its place.
//!
//! * Those that lay the probes, trace, sort, shade and gather are not recorded ([`LEFT_OUT`]).
//! * The probes' filter ([`FILTERS`]) is not either, but what it hands on to the next frame is: the title keeps that twice and takes turns, so in the filter's
//!   place the one of the last frame is copied to where the next frame looks ([`BYTES`], [`PICTURES`]).
//! * The mixing with the frames before ([`MIXES`]) runs with our program (`shaders/programs/34fb51b8a0312e82.rested.compute.hlsl`), which binds what the
//!   pack's own binds: it shows the last frame's light where it is now, and hands on the same.
//!
//! Before anything rests, a whole frame has to have shown that both can be done ([`ready`]). If one cannot later on, whole frames follow until it can again, and after a few such nothing rests any more ([`Misses`]).
//!
//! Which passes these are and what they keep is taken over from another project (`native/NOTICE.md`).
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;

use super::engine::Pipe;
use super::pipelines::Made;
use super::rays;
use super::recorder::Recorder;
use super::stand_in::{Place, StandIn, Wants};
use super::textures::Tex;
use crate::engine::parts::{ESTIMATE_REST, GATHER_1440_REST, GATHER_REST_DEAD, GATHER_REST_RR, PROBES_SLOW, REST_LEAN};

/// What becomes of a pass in a frame at rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rest {
    LeftOut,
    HandsOn,
    Again,
}

const LEFT_OUT: [u64; 14] = [
    0xb538_852f_58c9_9307,
    0xdf93_b9fe_80e2_b9c2,
    0x39f0_e9ae_b156_a61c,
    0xcb6a_dcc6_da26_13ff,
    0x2809_db6c_31de_483d,
    0x76fd_b58d_bf70_1cbe,
    0x66d8_f8f6_a74f_eddb,
    // CS_ScreenProbes_TraceRays.
    0xf22a_76fc_b967_ee59,
    0xffdb_4344_5541_c981,
    0xb48d_48f8_304e_5bd3,
    0x6bb4_93a3_9685_ddcc,
    0x51b2_cf55_e244_b3f5,
    // CS_FinalGather, its two forms.
    0x2dc3_64df_5d32_78b8,
    0x940c_2635_dc13_12f4,
];
/// Without ray tracing this is not recorded either: CS_ScreenProbes_PrefilterRadianceMips, which only the two that gather read. (Not the picture's depth made
/// small, 0xaf70_2fa3_ced4_e6be: who reads that was looked up in one frame alone, and water or smoke would go by an old one.)
const LEFT_OUT_WITHOUT_RAYS: [u64; 1] = [0x17e7_3620_4a05_a105];
/// With ray tracing on (`GATHER_REST_DEAD`, bit-exact): passes whose outputs have zero readers on rested frames:
/// `CS_ScreenProbes_PrefilterRadianceMips` (`17e73620`, read only by `CS_FinalGather_0/1` in `LEFT_OUT`) and
/// `CS_ScreenSpaceBentCones_DisocclusionDilate` (`3811b073`, read only by active `34fb51b8` at `t1.7`, never by any rested stand-in,
/// and overwritten every frame by `CS_ScreenSpaceBentConesCheckerboard` `117143a2`).
const DEAD_WITH_RAYS: [u64; 2] = [0x17e7_3620_4a05_a105, 0x3811_b073_4e38_9cd6];
static DEAD_SKIPPED: AtomicU64 = AtomicU64::new(0);
/// CS_ScreenProbes_RadianceSpatialFilter.
const FILTERS: u64 = 0x8cb2_7ccf_2d50_c606;
/// CS_ScreenProbes_TemporalResolve.
pub(super) const MIXES: u64 = 0x34fb_51b8_a031_2e82;

/// In the filter's tables: what the last frame left, and where this one's goes that the next one reads: buffers and pictures.
const BYTES: [[Place; 2]; 4] = [[(1, 2), (1, 10)], [(1, 0), (1, 11)], [(1, 1), (1, 12)], [(1, 4), (0, 35)]];
const PICTURES: [[Place; 2]; 2] = [[(1, 7), (1, 13)], [(1, 9), (1, 6)]];

const PROGRAM: &[u8] = include_bytes!("../../shaders/programs/34fb51b8a0312e82.rested.dxil");
/// What [`MIXES`] is given, as `native/shaders/replace/34fb51b8a0312e82.compute.tabled` has it. ([`super::young_light`] stands in for it too.)
pub(super) const MIXING_WANTS: Wants = Wants {
    constants: &[(1, 28), (0, 120), (0, 123), (1, 27)],
    raw: &[(1, 0), (0, 38), (0, 23)],
    read: &[
        (1, 5), (1, 9), (1, 13), (0, 80), (1, 7), (1, 14), (0, 56), (0, 58), (0, 65), (0, 86), (1, 1), (1, 2), (1, 3), (1, 4), (1, 6), (1, 8), (1, 10), (1, 11),
        (1, 12), (1, 15),
    ],
    written: &[(1, 20), (1, 21), (1, 16), (1, 18), (1, 17), (1, 19), (1, 24), (1, 25)],
    shifts: 6,
    table_1: Some(5),
};
static AGAIN: StandIn = StandIn::new("the light the rays gather", PROGRAM, MIXING_WANTS);
const PROGRAM_LEAN: &[u8] = include_bytes!("../../shaders/programs/34fb51b8a0312e82.rested.lean.dxil");
static AGAIN_LEAN: StandIn = StandIn::new("the lean light the rays gather", PROGRAM_LEAN, MIXING_WANTS);

/// An empty `.dxil` beside the source means the lean program has not been compiled yet; `StandIn::of` would otherwise hand it to a worker thread and fail.
fn lean_refuses(program: &[u8]) -> Option<&'static str> {
    program.is_empty().then_some("shaders/programs/34fb51b8a0312e82.rested.lean.dxil was never compiled")
}

fn lean_is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !REST_LEAN.wanted() {
            return false;
        }
        let why = lean_refuses(PROGRAM_LEAN);
        match why {
            Some(why) => REST_LEAN.is_not(why),
            None => REST_LEAN.is_there("frames at rest run the lean program for the light around"),
        }
        why.is_none()
    })
}

static ASKED: AtomicBool = AtomicBool::new(false);
static RESTS: AtomicBool = AtomicBool::new(false);
/// In the frame that is recorded next our own light without rays may rest as well ([`ours_rests`]).
static OURS: AtomicBool = AtomicBool::new(false);

/// The last whole frame's filter had everything where it can be handed on; something went wrong in a frame at rest.
static HANDS_ON: AtomicBool = AtomicBool::new(false);
static MISSED: Misses = Misses::new();

/// Somebody will want frames to rest.
pub(crate) fn asks() {
    ASKED.store(true, Release);
}

/// The frame that is recorded next rests or not. (Said by the title's update before it has the frame recorded, as the title's own marks for these passes are.)
pub(crate) fn frame(rests: bool, ours: bool) {
    RESTS.store(rests, Release);
    OURS.store(ours, Release);
}

/// Whether the points of our own light without rays are not gathered anew in this frame. (The light itself is written in every frame, by its own depth: else
/// the shade under whatever moves would be a frame old.)
pub(super) fn ours_rests() -> bool {
    OURS.load(Acquire)
}


/// Whether Ray Reconstruction blocks screen-probe gathering from resting: always blocked unless [`GATHER_REST_RR`] is on and raw reflections are off.
fn rr_blocks(makes: bool, raw: bool, allow_rr: bool) -> bool {
    makes && (raw || !allow_rr)
}

/// Whether a frame could rest. (Ray Reconstruction disables reflection denoisers, not `CS_ScreenProbes_TemporalResolve`; still held off unless [`GATHER_REST_RR`] is on without raw reflections.)
pub(crate) fn ready() -> bool {
    HANDS_ON.load(Acquire) && AGAIN.is_there() && !MISSED.are_too_many() && !blocked_by_rr()
}

/// Whether Ray Reconstruction currently prevents screen-probe gathering from resting.
pub(crate) fn blocked_by_rr() -> bool {
    rr_blocks(super::rr::makes(), super::rr::raw(), GATHER_REST_RR.on())
}

/// Whether DLSS Ray Reconstruction is currently making the frames (independent of [`GATHER_REST_RR`]).
pub(crate) fn rr_making() -> bool {
    super::rr::makes()
}

/// Whether raw reflections (`render.raw.pack` / `raw_light.rs`) are active under Ray Reconstruction.
pub(crate) fn rr_raw() -> bool {
    super::rr::raw()
}

pub(super) fn rests() -> bool {
    RESTS.load(Acquire)
}

/// Whether `hash` is `CS_ScreenProbes_PrefilterRadianceMips` (`17e736204a05a105`), skipped on rested RT frames by [`GATHER_1440_REST`]
/// (zero RT readers when `CS_FinalGather_*` is skipped, verified on recorded ray-traced frames).
#[inline]
pub(super) fn prefilter_rested_rays(hash: u64) -> bool {
    LEFT_OUT_WITHOUT_RAYS.contains(&hash) && super::light::rays() && GATHER_1440_REST.on()
}

fn dead_with_rays_refuses(rays: bool) -> Option<&'static str> {
    (!rays).then_some("ray tracing is off (rayless rests already handle unread passes)")
}

fn dead_with_rays_is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !GATHER_REST_DEAD.wanted() {
            return false;
        }
        let why = dead_with_rays_refuses(super::light::rays());
        match why {
            Some(why) => GATHER_REST_DEAD.is_not(why),
            None => GATHER_REST_DEAD.is_there("frames at rest with rays leave out PrefilterRadianceMips and BentCones DisocclusionDilate"),
        }
        why.is_none()
    })
}

/// Whether `hash` is an audited dead pass on rested frames with ray tracing on (`GATHER_REST_DEAD`).
pub(super) fn dead_with_rays(hash: u64) -> bool {
    DEAD_WITH_RAYS.contains(&hash) && dead_with_rays_is_there() && GATHER_REST_DEAD.works()
}

/// Notes one rested pass left out by [`dead_with_rays`].
pub(super) fn counted_dead_skip() {
    DEAD_SKIPPED.fetch_add(1, Relaxed);
}

fn format_dead_line(skipped: u64) -> Option<String> {
    (skipped > 0).then(|| format!("gather_rest_dead: left out {skipped} unread rested passes (PrefilterRadianceMips / BentCones Dilate)"))
}

/// Summary line for the regular report (`render/hooks.rs`).
pub(super) fn dead_line() -> Option<String> {
    format_dead_line(DEAD_SKIPPED.swap(0, Relaxed))
}

/// What a frame at rest does with the program of this sum, if it is one of these. (Nothing is, while nobody asks.)
pub(super) fn of(hash: u64) -> Option<Rest> {
    if !ASKED.load(Relaxed) {
        return None;
    }
    known(hash).or_else(|| {
        if dead_with_rays(hash) {
            return Some(Rest::LeftOut);
        }
        if !LEFT_OUT_WITHOUT_RAYS.contains(&hash) && !super::probes_shine::DEAD_AT_REST.contains(&hash) {
            return None;
        }
        if super::light::rays() {
            return (LEFT_OUT_WITHOUT_RAYS.contains(&hash) && GATHER_1440_REST.on()).then_some(Rest::LeftOut);
        }
        let by_estimate = LEFT_OUT_WITHOUT_RAYS.contains(&hash) && (ESTIMATE_REST.on() || PROBES_SLOW.on());
        let by_shine = super::probes_shine::dead_at_rest(hash);
        (by_estimate || by_shine).then_some(Rest::LeftOut)
    })
}

fn known(hash: u64) -> Option<Rest> {
    match hash {
        FILTERS => Some(Rest::HandsOn),
        MIXES => Some(Rest::Again),
        _ => LEFT_OUT.contains(&hash).then_some(Rest::LeftOut),
    }
}

/// Frames at rest that could not be what they should be. The next ones are whole, until one of them has shown again that it can be done; after
/// [`Misses::MOST`] nothing rests any more in this run. (When the pictures get another size, the frame in which that happens may be one at rest: that is no
/// reason to stop for good.)
pub(super) struct Misses(AtomicU32);

impl Misses {
    const MOST: u32 = 8;

    pub(super) const fn new() -> Misses {
        Misses(AtomicU32::new(0))
    }

    pub(super) fn are_too_many(&self) -> bool {
        self.0.load(Relaxed) >= Misses::MOST
    }

    /// One more, and why.
    pub(super) fn one(&self, what: &str, why: &str) {
        let n = self.0.fetch_add(1, Relaxed) + 1;
        if n < Misses::MOST {
            tracing::warn!("{what}: a frame could not rest ({n} of {} until none does any more in this run): {why}", Misses::MOST);
        } else if n == Misses::MOST {
            tracing::warn!("{what} rest no more in this run: {why}");
        }
    }
}

fn stops(why: &str) {
    HANDS_ON.store(false, Release);
    MISSED.one("the rays of the light around", why);
}

// ---------------------------------------------------------------------------
// In the recording.
// ---------------------------------------------------------------------------

struct Kept {
    bytes: Vec<[u64; 3]>,
    pictures: Vec<[Arc<Tex>; 2]>,
}

impl Recorder {
    /// The filter's dispatch, put together but not recorded: whether what it keeps can be handed on, and at rest that is done.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`]; at rest nothing more comes into its list, for the dispatch is left out.
    pub(super) unsafe fn hands_light_on(&mut self, pipe: Pipe, rests: bool) {
        // SAFETY: the caller's.
        let kept = unsafe { self.kept_of_light(pipe) };
        if !rests {
            static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
            HANDS_ON.store(kept.is_ok(), Release);
            if let Err(why) = kept {
                // (Each reason once, and a few at the most: the first may only be that no frame was before.)
                let mut said = SAID.lock().unwrap_or_else(PoisonError::into_inner);
                if said.len() < 6 && !said.contains(&why) {
                    tracing::warn!("the light the rays gather does not rest for now: {why}");
                    said.push(why);
                }
            }
            return;
        }
        // SAFETY: the caller's.
        if let Err(why) = kept.and_then(|kept| unsafe { self.hands_on(&kept) }) {
            stops(&why);
        }
    }

    /// # Safety
    /// As [`Self::hands_light_on`].
    unsafe fn kept_of_light(&mut self, pipe: Pipe) -> Result<Kept, String> {
        if pipe != Pipe::Compute {
            return Err("it is recorded for the second queue".into());
        }
        let mut bytes = Vec::new();
        for places in BYTES {
            // SAFETY: the caller's.
            let [from, to] = places.map(|(slot, entry)| unsafe { self.bytes_said(pipe, slot, entry) });
            match (from, to) {
                (Some((from, len)), Some((to, room))) if len != 0 && len == room && from != to => bytes.push([to, from, len]),
                _ => return Err(format!("the buffers at {places:?} are {from:x?} and {to:x?}")),
            }
        }
        let mut pictures = Vec::new();
        for places in PICTURES {
            // (The first of the first pair is read as three numbers with one exponent and was written as a word, so its view names the memory and no object. Until
            // that was looked up as well, nothing ever rested.)
            // SAFETY: the caller's.
            let [from, to] = places.map(|place| unsafe { self.picture_said(pipe, place) });
            match (from, to) {
                (Some(from), Some(to)) if from.id != to.id && from.title == to.title && from.format == to.format => pictures.push([from, to]),
                (from, to) => return Err(format!("the pictures at {places:?} are {:?} and {:?}", from.map(|t| t.title), to.map(|t| t.title))),
            }
        }
        Ok(Kept { bytes, pictures })
    }

    /// # Safety
    /// As [`Self::hands_light_on`].
    unsafe fn hands_on(&mut self, kept: &Kept) -> Result<(), String> {
        for &[to, from, len] in &kept.bytes {
            self.hand_on_bytes(to, from, len)?;
        }
        let all: Vec<_> = kept.pictures.iter().flatten().cloned().collect();
        // SAFETY: the caller's; textures of one shape, at home, which copies may read and write there.
        let there = unsafe {
            self.aside(&all, |list| {
                rays::barrier(list);
                kept.pictures.iter().for_each(|[from, to]| list.CopyResource(&to.resource, &from.resource));
                rays::barrier(list);
            })
        };
        there.then_some(()).ok_or_else(|| "there was no list for its pictures".into())
    }

    /// The mixing's dispatch, put together but not recorded: at rest it runs with our program.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] and right before the dispatch itself.
    pub(super) unsafe fn lights_again(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, rests: bool) {
        let device = &self.shared().device;
        let again = AGAIN.of(device, made);
        let lean = lean_is_there().then(|| AGAIN_LEAN.of(device, made)).flatten();
        let ours = if REST_LEAN.works() { lean.or(again) } else { again };

        if !rests {
            return;
        }
        match ours {
            Some(state) => {
                // SAFETY: a list of ours with this signature set; the state lives as long as the renderer, for `AGAIN` / `AGAIN_LEAN` holds it.
                unsafe { list.SetPipelineState(&state) };
                self.forget_pipeline();
            }
            None => stops("its program belongs to another pack"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_frames_may_miss_before_nothing_rests_any_more() {
        let missed = Misses::new();
        for _ in 1..Misses::MOST {
            missed.one("a test", "another size");
            assert!(!missed.are_too_many());
        }
        missed.one("a test", "another size");
        assert!(missed.are_too_many());
    }

    #[test]
    fn each_pass_is_known_once_and_nothing_else_is() {
        let all: std::collections::BTreeSet<u64> = LEFT_OUT.into_iter().chain([FILTERS, MIXES]).collect();
        assert_eq!(all.len(), 16);
        assert_eq!([LEFT_OUT[0], FILTERS, MIXES].map(known), [Some(Rest::LeftOut), Some(Rest::HandsOn), Some(Rest::Again)]);
        // The light caches' and the reflections' go on.
        for hash in [0xa53a_7977_fe76_2268, 0x5a51_983c_7d66_607b, 0x6d7f_e774_5ab9_c6d8, 0] {
            assert_eq!(known(hash), None, "{hash:016x}");
        }
        assert_eq!(of(MIXES), None, "nobody asked");
        // (The two that rest without rays alone are none of them.)
        assert!(LEFT_OUT_WITHOUT_RAYS.iter().all(|&hash| known(hash).is_none() && of(hash).is_none()));
        assert!(!ready());
    }

    #[test]
    fn what_is_handed_on_goes_from_each_place_to_another() {
        let places: Vec<Place> = BYTES.iter().chain(&PICTURES).flatten().copied().collect();
        let apart: std::collections::BTreeSet<Place> = places.iter().copied().collect();
        assert_eq!((places.len(), apart.len()), (12, 12));
    }

    #[test]
    fn our_program_is_one() {
        assert!(PROGRAM.starts_with(b"DXBC") && u32::from_le_bytes(PROGRAM[24..28].try_into().unwrap()) as usize == PROGRAM.len());
        assert!(lean_refuses(&[]).is_some());
        assert!(lean_refuses(PROGRAM).is_none());
        if !PROGRAM_LEAN.is_empty() {
            assert!(
                PROGRAM_LEAN.starts_with(b"DXBC")
                    && u32::from_le_bytes(PROGRAM_LEAN[24..28].try_into().unwrap()) as usize == PROGRAM_LEAN.len()
            );
        }
    }

    #[test]
    fn dead_with_rays_skips_only_audited_passes_and_formats_line() {
        assert_eq!(DEAD_WITH_RAYS, [0x17e7_3620_4a05_a105, 0x3811_b073_4e38_9cd6]);
        assert!(dead_with_rays_refuses(false).is_some() && dead_with_rays_refuses(true).is_none());
        assert!(!DEAD_WITH_RAYS.contains(&0x1171_43a2_78e9_a631), "bent-cones checkerboard has lighting readers");
        assert!(!DEAD_WITH_RAYS.contains(&0xaf70_2fa3_ced4_e6be), "water/smoke read downsampled depth");
        assert!(DEAD_WITH_RAYS.iter().all(|&hash| known(hash).is_none()));
        assert_eq!(format_dead_line(0), None);
        assert_eq!(
            format_dead_line(450).as_deref(),
            Some("gather_rest_dead: left out 450 unread rested passes (PrefilterRadianceMips / BentCones Dilate)")
        );
    }

    #[test]
    fn rr_blocks_unless_gather_rest_rr_is_on_without_raw_reflections() {
        assert!(!rr_blocks(false, false, false));
        assert!(!rr_blocks(false, true, false));
        assert!(rr_blocks(true, false, false), "blocked by default under RR");
        assert!(rr_blocks(true, true, false), "blocked with raw reflections");
        assert!(rr_blocks(true, true, true), "raw_light.rs decorrelates probes; must stay blocked");
        assert!(!rr_blocks(true, false, true), "allowed under RR when GATHER_REST_RR is on and raw is off");
    }
}
