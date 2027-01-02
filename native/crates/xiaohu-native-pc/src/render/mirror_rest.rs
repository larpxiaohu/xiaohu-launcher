//! A frame in which the rays of the reflections on solid things rest (`engine/mirror_rest.rs` says which).
//!
//! * The program that lists the tiles that mirror ([`LISTS`]) runs for one group: a corner. What follows goes by that list, and finds next to nothing.
//! * In the place of the mixing with the frames before ([`SHOWS`]) a program of ours runs over the whole picture
//!   (`shaders/programs/71883e40620a567a.rested.compute.hlsl`): it shows what the last frame mirrored, where it is now.
//! * For that it has to know how far off the mirrored things are ([`HITS`]). The title keeps that for a frame alone, so it is copied aside behind each traced
//!   frame's mixing, and back in front of ours.
//!
//! Before anything rests a traced frame has to have shown that both can be done ([`ready`]). If one cannot later on, nothing rests any more in this run.
//!
//! Which passes these are and what they keep is taken over from another project (`native/NOTICE.md`).
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use super::engine::Pipe;
use super::gather_rest::Misses;
use super::passes;
use super::pipelines::Made;
use super::rays;
use super::recorder::Recorder;
use super::stand_in::{Place, StandIn, Wants};
use super::textures::Tex;
use super::plan::{Plan, Source};
use crate::engine::parts::{CALM_REFLECTIONS, MIRROR_RESOLVE_FAST, MIRROR_REST_DEAD, MIRROR_WIDE};

/// One of the two programs that are something else in a frame at rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mirror {
    Lists,
    Shows,
}

/// CS_Tiling_Generate_Opaque.
const LISTS: u64 = 0x2cc4_c197_ee29_e291;
/// CS_TemporalResolve2_Opaque.
const SHOWS: u64 = 0x7188_3e40_620a_567a;
/// Render phase ID for `lighting` (opaque reflections; never `scene, water` = 11).
pub(super) const LIGHTING_PHASE: u32 = 1;
/// `CS_ClearRayBins` (zeroes shared ray-trace indirect arguments; must run on rested frames).
const CLEAR_RAY_BINS: u64 = 0xf9ed_5334_3e37_1f47;
/// `CS_ClearShaderBins` (zeroes `0x2d60` shader-bin indirect arguments; must run on rested frames).
const CLEAR_SHADER_BINS: u64 = 0x570f_1473_f464_1b30;
/// Same-list opaque ray-budgeting and ray-binning passes behind `CS_ClearRayBins` (exact match to `rayless_refl::ALPHA_AFTER_CLEAR`).
const OPAQUE_AFTER_CLEAR: [u64; 6] = [
    0xc7d7_a628_3fad_3cd6,
    0x03e3_e267_83a5_799b,
    0x88de_f822_f75b_d744,
    0x9d1d_228b_02e5_6a96,
    0x50e8_5445_3343_3879,
    0xdd41_1d22_d78b_3625,
];

/// Category of dead rested opaque reflection work omitted by [`MIRROR_REST_DEAD`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeadKind {
    Tiling,
    PrePass,
    RayBins,
    Trace,
    Resolve,
}

impl DeadKind {
    pub(super) const fn reason(self) -> &'static str {
        match self {
            Self::Tiling => "LEFT OUT (rested opaque reflection tiling)",
            Self::PrePass => "LEFT OUT (rested opaque reflection prepass)",
            Self::RayBins => "LEFT OUT (rested opaque reflection ray binning)",
            Self::Trace => "LEFT OUT (rested opaque reflection ray trace)",
            Self::Resolve => "LEFT OUT (rested opaque reflection dead pre-resolve)",
        }
    }
}

/// Per-recorder state tracking the rested opaque reflection front-end sequence in `lighting` (`phase == Some(1)`).
/// Reset on list boundaries, draws, and whenever `MIRROR_REST_DEAD` or `mirror_rest::rests()` is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum OpaqueChain {
    #[default]
    Idle,
    /// `CS_Tiling_Generate_Opaque` was left out behind `CS_Tiling_Clear`; awaiting `CS_ClearRayBins`.
    SawTiling,
    /// `CS_ClearRayBins` ran behind skipped tiling, so shared ray-trace indirect args are zeroed.
    ClearedRayBins,
}

impl OpaqueChain {
    /// Advances the per-list state for a compute dispatch in `phase` while opaque reflections rest with rays ON.
    pub(super) fn step(&mut self, phase: Option<u32>, hash: u64, title: &str, direct: bool) -> Option<DeadKind> {
        if phase != Some(LIGHTING_PHASE) {
            *self = Self::Idle;
            return None;
        }
        if hash == LISTS && direct {
            *self = Self::SawTiling;
            return Some(DeadKind::Tiling);
        }
        if title.starts_with("CS_RayPrePass_Opaque") {
            return Some(DeadKind::PrePass);
        }
        if matches!(title, "CS_GenerateShaderBins_Tiled" | "CS_ResolveScreenSpace") {
            *self = Self::Idle;
            return Some(DeadKind::Resolve);
        }
        match *self {
            Self::SawTiling => {
                if hash == CLEAR_RAY_BINS {
                    *self = Self::ClearedRayBins;
                } else if hash != CLEAR_SHADER_BINS {
                    *self = Self::Idle;
                }
                None
            }
            Self::ClearedRayBins => {
                if hash == CLEAR_SHADER_BINS {
                    None
                } else if OPAQUE_AFTER_CLEAR.contains(&hash) {
                    Some(DeadKind::RayBins)
                } else if title.starts_with("CS_RaytraceVBuffer") {
                    *self = Self::Idle;
                    Some(DeadKind::Trace)
                } else {
                    *self = Self::Idle;
                    None
                }
            }
            Self::Idle => None,
        }
    }
}

/// Telemetry for [`MIRROR_REST_DEAD`]: `[tiling, prepass, ray_bins, trace, resolve, inline_copies, aside_copies]`.
static DEAD_COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// In the tables of [`SHOWS`]: how far off what is mirrored is, and a picture as large as the scene that it writes in every frame.
const HITS: Place = (1, 2);
const NOTES: Place = (1, 17);

/// One source, made twice: `TABLED` for packs whose programs look views up in the title's tables (`XIAOHU_NATIVE_PACK_TABLES`, as ours do). Those take three of the
/// inputs at other registers, and one of two outputs from the heap, for only one of them is there in a frame.
const PROGRAM: &[u8] = include_bytes!("../../shaders/programs/71883e40620a567a.rested.dxil");
const TABLED: &[u8] = include_bytes!("../../shaders/programs/71883e40620a567a.rested.tabled.dxil");
/// As the translations have them. (The first: as a frame of 30 Dec 2026 had them with NVIDIA's pack number 9.)
static FORMS: [StandIn; 3] = [
    StandIn::new(
        "the reflections",
        TABLED,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (0, 56), (0, 66), (0, 86), (1, 0), (1, 2), (1, 5), (1, 7), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17)],
            shifts: 11,
            table_1: Some(5),
        },
    ),
    StandIn::new(
        "the reflections",
        PROGRAM,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (1, 7), (0, 66), (0, 86), (1, 0), (1, 2), (0, 56), (1, 5), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17), (1, 18), (1, 16)],
            shifts: 11,
            table_1: None,
        },
    ),
    // (As the first, beside the quick program of an RX 9000's pack (`shaders/radeon`), which has both outputs at registers too. They stay in the tables' lists.)
    StandIn::new(
        "the reflections",
        TABLED,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (0, 56), (0, 66), (0, 86), (1, 0), (1, 2), (1, 5), (1, 7), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17), (1, 18), (1, 16)],
            shifts: 11,
            table_1: Some(5),
        },
    ),
];
/// The one of them this run's pack asks for.
static FORM: OnceLock<&'static StandIn> = OnceLock::new();

/// Wide/wave32 6-ring rested variant (`MIRROR_WIDE`): same bindings as [`FORMS`], 64 px border fill and zero-LDS wave exchange.
const WIDE_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/71883e40620a567a.rested.wide.dxil");
const WIDE_TABLED: &[u8] = include_bytes!("../../shaders/programs/71883e40620a567a.rested.wide.tabled.dxil");
static WIDE_FORMS: [StandIn; 3] = [
    StandIn::new(
        "the reflections (wide)",
        WIDE_TABLED,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (0, 56), (0, 66), (0, 86), (1, 0), (1, 2), (1, 5), (1, 7), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17)],
            shifts: 11,
            table_1: Some(5),
        },
    ),
    StandIn::new(
        "the reflections (wide)",
        WIDE_PROGRAM,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (1, 7), (0, 66), (0, 86), (1, 0), (1, 2), (0, 56), (1, 5), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17), (1, 18), (1, 16)],
            shifts: 11,
            table_1: None,
        },
    ),
    StandIn::new(
        "the reflections (wide)",
        WIDE_TABLED,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (0, 56), (0, 66), (0, 86), (1, 0), (1, 2), (1, 5), (1, 7), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17), (1, 18), (1, 16)],
            shifts: 11,
            table_1: Some(5),
        },
    ),
];
static WIDE_FORM: OnceLock<&'static StandIn> = OnceLock::new();

/// Bit-exact fast traced resolve stand-in (`MIRROR_RESOLVE_FAST`): same direct bindings as [`FORMS`], hardware f16 RNE and 2 barriers.
const FAST_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/71883e40620a567a.fast.dxil");
const FAST_TABLED: &[u8] = include_bytes!("../../shaders/programs/71883e40620a567a.fast.tabled.dxil");
static FAST_FORMS: [StandIn; 3] = [
    StandIn::new(
        "the reflections (fast resolve)",
        FAST_TABLED,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (0, 56), (0, 66), (0, 86), (1, 0), (1, 2), (1, 5), (1, 7), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17)],
            shifts: 11,
            table_1: Some(5),
        },
    ),
    StandIn::new(
        "the reflections (fast resolve)",
        FAST_PROGRAM,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (1, 7), (0, 66), (0, 86), (1, 0), (1, 2), (0, 56), (1, 5), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17), (1, 18), (1, 16)],
            shifts: 11,
            table_1: None,
        },
    ),
    StandIn::new(
        "the reflections (fast resolve)",
        FAST_TABLED,
        Wants {
            constants: &[(0, 129), (1, 19)],
            raw: &[(0, 22), (1, 1), (0, 34)],
            read: &[(1, 13), (0, 94), (1, 6), (1, 9), (1, 10), (0, 56), (0, 66), (0, 86), (1, 0), (1, 2), (1, 5), (1, 7), (1, 8), (1, 11)],
            written: &[(1, 14), (1, 15), (1, 17), (1, 18), (1, 16)],
            shifts: 11,
            table_1: Some(5),
        },
    ),
];
static FAST_FORM: OnceLock<&'static StandIn> = OnceLock::new();
static FAST_USED: AtomicU64 = AtomicU64::new(0);
static FAST_FALLBACK: AtomicU64 = AtomicU64::new(0);

/// Checks that `u0` (`countBuf`, `(1, 14)`) carries raw shift index `15` (`Nudge(15u)`) and word 10 (`ud[2].z`) is either absent, zero, or `FirstGroupX`.
fn fast_plan_matches(plan: &Plan) -> bool {
    let [stage] = &plan.stages[..] else { return false };
    let u0_shift_ok = stage
        .uavs
        .iter()
        .flat_map(|run| &run.views)
        .next()
        .is_some_and(|(_, v)| (v.slot, v.entry) == (1, 14) && v.shift_index == 15);
    let first_group_ok = stage.words.as_ref().is_none_or(|words| {
        words
            .from
            .iter()
            .find(|(idx, _)| *idx == 10)
            .is_none_or(|(_, src)| matches!(src, Source::FirstGroupX | Source::Zero))
    });
    u0_shift_ok && first_group_ok
}

fn again_fast(device: &ID3D12Device, made: &Made) -> Option<ID3D12PipelineState> {
    if !fast_plan_matches(&made.plan) {
        return None;
    }
    let idx = FAST_FORMS.iter().position(|form| form.takes(&made.plan)).unwrap_or(0);
    let bytes = if idx == 1 { FAST_PROGRAM } else { FAST_TABLED };
    if bytes.is_empty() {
        return None;
    }
    FAST_FORM.get_or_init(|| &FAST_FORMS[idx]).of(device, made)
}

/// Ours for the pipeline `made`, if it is there. (Where neither was written for it, the first says in the log what differs.)
fn again(device: &ID3D12Device, made: &Made) -> Option<ID3D12PipelineState> {
    FORM.get_or_init(|| FORMS.iter().find(|form| form.takes(&made.plan)).unwrap_or(&FORMS[0])).of(device, made)
}

fn again_wide(device: &ID3D12Device, made: &Made) -> Option<ID3D12PipelineState> {
    let idx = WIDE_FORMS.iter().position(|form| form.takes(&made.plan)).unwrap_or(0);
    let bytes = if idx == 1 { WIDE_PROGRAM } else { WIDE_TABLED };
    if bytes.is_empty() {
        return None;
    }
    WIDE_FORM.get_or_init(|| &WIDE_FORMS[idx]).of(device, made)
}

static ASKED: AtomicBool = AtomicBool::new(false);
static RESTS: AtomicBool = AtomicBool::new(false);
/// Whether the next rested frame binds the 6-ring wave32 stand-in (`MIRROR_WIDE`).
static USE_WIDE: AtomicBool = AtomicBool::new(false);
/// Whether the next traced frame should copy hit distances aside (false while the turn settling window guarantees the next two frames cannot rest).
static KEEP: AtomicBool = AtomicBool::new(true);
/// The last traced frame's distances were kept; something went wrong in a frame at rest.
static KEEPS: AtomicBool = AtomicBool::new(false);
static MISSED: Misses = Misses::new();

struct Aside {
    size: [u32; 2],
    format: u32,
    texture: ID3D12Resource,
}

struct Kept {
    now: Option<Aside>,
    /// Those of another size, that lists on their way may still use.
    left: Vec<(Instant, Aside)>,
}
// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Kept {}

static KEPT: Mutex<Kept> = Mutex::new(Kept { now: None, left: Vec::new() });

/// Somebody will want frames to rest.
pub(crate) fn asks() {
    ASKED.store(true, Release);
}

/// The frame that is recorded next rests or not. (Said by the title's update before it has the frame recorded.)
pub(crate) fn frame(rests: bool) {
    RESTS.store(rests, Release);
}

/// Whether the next rested frame runs the 6-ring wave32 stand-in (`MIRROR_WIDE`).
pub(crate) fn use_wide(wide: bool) {
    USE_WIDE.store(wide, Release);
}

/// Whether the 6-ring wave32 stand-in for [`MIRROR_WIDE`] has compiled and is ready to bind.
pub(crate) fn wide_ready() -> bool {
    WIDE_FORM.get().is_some_and(|form| form.is_there())
}

/// Whether the next traced frame needs to copy hit distances aside for a possible following rested frame.
pub(crate) fn keep(want: bool) {
    KEEP.store(want, Release);
}

/// Whether a frame could rest. (Ray Reconstruction makes its picture from the rays of every frame, and [`CALM_REFLECTIONS`] its history from every mixing.)
pub(crate) fn ready() -> bool {
    KEEPS.load(Acquire) && FORM.get().is_some_and(|form| form.is_there()) && !MISSED.are_too_many() && !super::rr::makes() && !CALM_REFLECTIONS.on()
}

/// Whether Ray Reconstruction or [`CALM_REFLECTIONS`] currently prevents opaque reflections from resting.
pub(crate) fn blocked_by_mode() -> bool {
    super::rr::makes() || CALM_REFLECTIONS.on()
}

pub(super) fn rests() -> bool {
    RESTS.load(Acquire)
}

/// Whether [`MIRROR_REST_DEAD`] is active with ray tracing on.
#[inline]
pub(super) fn dead_active() -> bool {
    dead_chosen(|| MIRROR_REST_DEAD.on(), super::light::rays)
}

fn dead_chosen(wanted: impl FnOnce() -> bool, rays: impl FnOnce() -> bool) -> bool {
    wanted() && rays()
}

/// Records one dead rested opaque reflection dispatch skipped by [`MIRROR_REST_DEAD`].
#[inline]
pub(super) fn count_dead(kind: DeadKind) {
    DEAD_COUNTS[kind as usize].fetch_add(1, Relaxed);
}

/// Periodic status line for [`MIRROR_REST_DEAD`].
pub(in crate::render) fn dead_line() -> Option<String> {
    dead_said([0, 1, 2, 3, 4, 5, 6].map(|i| DEAD_COUNTS[i].swap(0, Relaxed)))
}

fn dead_said([tiling, prepass, ray_bins, trace, resolve, inline_copies, aside_copies]: [u64; 7]) -> Option<String> {
    let skipped = tiling + prepass + ray_bins + trace + resolve;
    (skipped + inline_copies > 0).then(|| {
        format!(
            "rested opaque reflection dead chain: {skipped} passes left out ({tiling} tiling, {prepass} prepass, {ray_bins} ray bins, {trace} trace, {resolve} pre-resolve);              hits copies: {inline_copies} inline, {aside_copies} aside (XIAOHU_NATIVE_PC_MIRROR_REST_DEAD=0: not)"
        )
    })
}

/// Whether `hash` is the traced opaque reflection resolve and [`MIRROR_RESOLVE_FAST`] is live for this turn.
pub(super) fn resolve_fast_of(hash: u64) -> bool {
    hash == SHOWS && MIRROR_RESOLVE_FAST.on()
}

/// Whether `hash` is the traced opaque reflection resolve and [`MIRROR_RESOLVE_FAST`] should prewarm its PSO.
pub(super) fn resolve_fast_prewarm(hash: u64) -> bool {
    hash == SHOWS && MIRROR_RESOLVE_FAST.is_asked_for()
}

/// Periodic status line for [`MIRROR_RESOLVE_FAST`].
pub(in crate::render) fn resolve_fast_line() -> Option<String> {
    fast_said(FAST_USED.swap(0, Relaxed), FAST_FALLBACK.swap(0, Relaxed))
}

fn fast_said(used: u64, fallback: u64) -> Option<String> {
    (used + fallback > 0).then(|| {
        format!(
            "the reflections' fast resolve: {used} traced passes with our program, {fallback} with the title's (XIAOHU_NATIVE_PC_MIRROR_RESOLVE_FAST)"
        )
    })
}

/// Which of the two programs this sum is. (Neither, while nobody asks.)
pub(super) fn of(hash: u64) -> Option<Mirror> {
    if ASKED.load(Relaxed) { known(hash) } else { None }
}

fn known(hash: u64) -> Option<Mirror> {
    match hash {
        LISTS => Some(Mirror::Lists),
        SHOWS => Some(Mirror::Shows),
        _ => None,
    }
}

fn stops(why: &str) {
    KEEPS.store(false, Release);
    MISSED.one("the reflections", why);
}

/// The size and the format of a texture that can be kept: one plain picture.
fn plain(t: &Tex) -> Option<([u32; 2], u32)> {
    let of = &t.title;
    (of.mips == 1 && of.depth == 1 && of.samples <= 1 && t.planes == 1).then_some(([of.width as u32, of.height], t.format))
}

impl Recorder {
    /// # Safety
    /// As [`Recorder::says`].
    unsafe fn picture_at(&mut self, pipe: Pipe, place: Place) -> Option<Arc<Tex>> {
        // SAFETY: the caller's.
        unsafe { self.picture_said(pipe, place) }
    }

    /// Before the mixing of a traced frame: our program is asked for, so that it is there when a frame rests.
    pub(super) fn asks_for_mirrors(&self, made: &Made) {
        let _ = again(&self.shared().device, made);
        if MIRROR_WIDE.is_asked_for() {
            let _ = again_wide(&self.shared().device, made);
        }
    }

    /// Prewarms the bit-exact fast traced reflection resolve PSO (`MIRROR_RESOLVE_FAST`), even when `mirror_rest` is off or Ray Reconstruction is on.
    pub(super) fn asks_for_fast_mirrors(&self, made: &Made) {
        let _ = again_fast(&self.shared().device, made);
    }

    /// Right before a traced `SHOWS` dispatch: swaps to our bit-exact fast resolve PSO when ready.
    ///
    /// # Safety
    /// As [`Self::mirrors_again`].
    pub(super) unsafe fn mirrors_resolve_fast(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made) {
        if let Some(ours) = again_fast(&self.shared().device, made) {
            // SAFETY: the caller's; `FAST_FORMS` keeps `ours` alive for the process.
            unsafe { self.mirrors_again(list, &ours) };
            FAST_USED.fetch_add(1, Relaxed);
        } else {
            FAST_FALLBACK.fetch_add(1, Relaxed);
        }
    }

    /// Behind the mixing of a traced frame: the distances are copied aside.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], right behind it, with nothing more to come into its list.
    pub(super) unsafe fn keeps_mirrors(&mut self, pipe: Pipe) {
        if super::rr::makes() || MISSED.are_too_many() {
            return KEEPS.store(false, Release);
        }
        if KEEPS.load(Acquire) && !KEEP.load(Acquire) {
            return;
        }
        // SAFETY: the caller's.
        let done = unsafe { self.keeps_hits(pipe) };
        KEEPS.store(done.is_ok(), Release);
        if let Err(why) = done {
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::warn!("the reflections do not rest for now: {why}"));
        }
    }

    /// # Safety
    /// As [`Self::keeps_mirrors`].
    unsafe fn keeps_hits(&mut self, pipe: Pipe) -> Result<(), String> {
        if pipe != Pipe::Compute {
            return Err("they are recorded for the second queue".into());
        }
        // SAFETY: the caller's.
        let hits = unsafe { self.picture_at(pipe, HITS) }.ok_or("how far off the mirrored things are is not found")?;
        let (size, format) = plain(&hits).ok_or_else(|| format!("how far off the mirrored things are is {:?}", hits.title))?;
        let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = &mut *kept;
        kept.left.retain(|(since, _)| since.elapsed() < Duration::from_secs(5));
        if kept.now.as_ref().is_some_and(|aside| (aside.size, aside.format) != (size, format)) {
            kept.left.extend(kept.now.take().map(|aside| (Instant::now(), aside)));
        }
        let to = match &kept.now {
            Some(aside) => aside.texture.clone(),
            None => {
                let texture = passes::texture(&self.shared().device, size, DXGI_FORMAT(format as i32))?;
                kept.now = Some(Aside { size, format, texture: texture.clone() });
                texture
            }
        };
        // SAFETY: the caller's; two pictures of one size and format, both at home.
        unsafe { self.copies_hits(&hits, false, |list| list.CopyResource(&to, &hits.resource)) }.map(|_| ())
    }

    /// Copies between `hits` and our private `COMMON` texture: inline on the open graphics list when [`MIRROR_REST_DEAD`] is on
    /// (zero list split, zero `rays::barrier`), otherwise falling back to [`Self::copies_aside`]. Returns whether the list was ended.
    ///
    /// # Safety
    /// As [`Self::keeps_mirrors`].
    unsafe fn copies_hits(
        &mut self,
        hits: &Arc<Tex>,
        dst_is_hits: bool,
        copy: impl FnOnce(&ID3D12GraphicsCommandList7),
    ) -> Result<bool, String> {
        if MIRROR_REST_DEAD.on() {
            let mut copy = Some(copy);
            // SAFETY: the caller's; `hits` and our private `COMMON` texture stay alive across in-flight lists.
            if unsafe { self.copy_texture_inline(hits, dst_is_hits, |list| (copy.take().expect("once"))(list)) } {
                DEAD_COUNTS[5].fetch_add(1, Relaxed);
                return Ok(false);
            }
            DEAD_COUNTS[6].fetch_add(1, Relaxed);
            // SAFETY: the caller's.
            unsafe { self.copies_aside(hits, copy.take().expect("once")) }?;
            return Ok(true);
        }
        // SAFETY: the caller's.
        unsafe { self.copies_aside(hits, copy) }?;
        Ok(true)
    }

    /// A copy from or to `hits` in a list by itself, behind and before everything else.
    ///
    /// # Safety
    /// As [`Self::keeps_mirrors`].
    unsafe fn copies_aside(&mut self, hits: &Arc<Tex>, copy: impl FnOnce(&ID3D12GraphicsCommandList7)) -> Result<(), String> {
        // SAFETY: the caller's.
        let there = unsafe {
            self.aside(std::slice::from_ref(hits), |list| {
                rays::barrier(list);
                copy(list);
                rays::barrier(list);
            })
        };
        there.then_some(()).ok_or_else(|| "there was no list for a copy".into())
    }

    /// The mixing of a frame at rest, put together but not recorded: the last distances are put back (inline when [`MIRROR_REST_DEAD`]
    /// is on, else in a list by itself). Returns `(Some((groups, pso)), ended_list)`; when `ended_list` is true the caller must reopen
    /// the list and re-run [`Recorder::arguments`].
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`].
    pub(super) unsafe fn mirrors_back(&mut self, pipe: Pipe, made: &Made) -> (Option<([u32; 2], ID3D12PipelineState)>, bool) {
        // SAFETY: the caller's.
        match unsafe { self.puts_hits_back(pipe, made) } {
            Ok((shown, ended_list)) => (Some(shown), ended_list),
            Err((why, ended_list)) => {
                stops(&why);
                (None, ended_list)
            }
        }
    }

    /// # Safety
    /// As [`Self::mirrors_back`].
    unsafe fn puts_hits_back(&mut self, pipe: Pipe, made: &Made) -> Result<(([u32; 2], ID3D12PipelineState), bool), (String, bool)> {
        let ours = if USE_WIDE.load(Acquire) {
            again_wide(&self.shared().device, made).or_else(|| again(&self.shared().device, made))
        } else {
            again(&self.shared().device, made)
        }
        .ok_or_else(|| ("our program belongs to another pipeline".to_owned(), false))?;
        // SAFETY: the caller's.
        let (hits, notes) = unsafe { (self.picture_at(pipe, HITS), self.picture_at(pipe, NOTES)) };
        let (hits, notes) = hits.zip(notes).ok_or_else(|| ("a picture is not found".to_owned(), false))?;
        let from = {
            let kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
            let same = kept.now.as_ref().filter(|aside| plain(&hits) == Some((aside.size, aside.format)));
            same.map(|aside| aside.texture.clone())
                .ok_or_else(|| ("the distances have another size than those that were kept".to_owned(), false))?
        };
        // SAFETY: the caller's; two pictures of one size and format, both at home.
        let ended_list = unsafe { self.copies_hits(&hits, true, |list| list.CopyResource(&hits.resource, &from)) }
            .map_err(|why| (why, true))?;
        // (The program itself stops at the edge of what is drawn.)
        Ok((([notes.title.width as u32, notes.title.height].map(|side| side.div_ceil(8)), ours), ended_list))
    }

    /// Right before the dispatch: our program in the place of the title's, with everything that was put together for that.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`] for the pipeline `ours` stands in for.
    pub(super) unsafe fn mirrors_again(&mut self, list: &ID3D12GraphicsCommandList7, ours: &ID3D12PipelineState) {
        // SAFETY: a list of ours with this signature set; the state lives as long as the renderer, for `FORMS` holds it.
        unsafe { list.SetPipelineState(ours) };
        self.forget_pipeline();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_programs_are_known_and_nothing_is_while_nobody_asks() {
        assert_eq!([LISTS, SHOWS].map(known), [Some(Mirror::Lists), Some(Mirror::Shows)]);
        // Glass' and water's own mixing.
        assert_eq!([0x3499_2f2b_65a7_89a5, 0].map(known), [None; 2]);
        assert_eq!((of(LISTS), of(SHOWS)), (None, None));
        assert!(!ready());
    }

    #[test]
    fn our_programs_are_two() {
        for (program, name) in [(PROGRAM, "rested"), (TABLED, "rested.tabled")] {
            let is_one = program.starts_with(b"DXBC") && u32::from_le_bytes(program[24..28].try_into().unwrap()) as usize == program.len();
            assert!(is_one, "71883e40620a567a.{name}.dxil has to be made from its source");
        }
    }

    /// Each input is read where the list of the form has it: what the refusal of 30 Dec 2026 was about.
    #[test]
    fn the_source_takes_each_input_where_its_list_has_it() {
        const SOURCE: &str = include_str!("../../shaders/programs/71883e40620a567a.rested.compute.hlsl");
        let number = |text: &str| text.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<usize>().ok();
        let forms = SOURCE.split_once("#if TABLED").and_then(|(_, rest)| rest.split_once("#endif")).and_then(|(both, _)| both.split_once("#else"));
        let (tabled, plain) = forms.expect("the registers of the two forms");
        for (form, text) in FORMS.iter().zip([tabled, plain, tabled]) {
            for (name, place) in [("FLAG", (1, 7)), ("CLASS", (0, 56)), ("PAST_NOTE", (1, 5))] {
                let register = text.split_once(&format!("#define {name} t")).and_then(|(_, rest)| number(rest));
                assert_eq!(register.and_then(|n| form.reads(n)), Some(place), "{name}");
            }
            // (These are at one register in both.)
            for (name, place) in [
                ("depthTex", (0, 94)),
                ("pastDepthTex", (1, 9)),
                ("pastNormalTex", (1, 10)),
                ("moveTex", (0, 66)),
                ("hitTex", HITS),
                ("pastColourTex", (1, 8)),
                ("normalTex", (1, 11)),
            ] {
                let register = SOURCE.split_once(&format!(" {name} : register(t")).and_then(|(_, rest)| number(rest));
                assert_eq!(register.and_then(|n| form.reads(n)), Some(place), "{name}");
            }
        }
    }

    #[test]
    fn wide_source_matches_bindings_and_uses_six_rings_without_groupshared() {
        const SOURCE: &str = include_str!("../../shaders/programs/71883e40620a567a.rested.wide.compute.hlsl");
        assert!(SOURCE.contains("#define RINGS 6"));
        assert!(SOURCE.contains("WaveActiveAnyTrue") && SOURCE.contains("WaveReadLaneAt"));
        assert!(
            SOURCE
                .lines()
                .all(|line| { let code = line.split("//").next().unwrap_or(""); !code.contains("groupshared") && !code.contains("GroupMemoryBarrierWithGroupSync") })
        );
        let number = |text: &str| text.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<usize>().ok();
        let forms = SOURCE.split_once("#if TABLED").and_then(|(_, rest)| rest.split_once("#endif")).and_then(|(both, _)| both.split_once("#else"));
        let (tabled, plain) = forms.expect("the registers of the two wide forms");
        for (form, text) in WIDE_FORMS.iter().zip([tabled, plain, tabled]) {
            for (name, place) in [("FLAG", (1, 7)), ("CLASS", (0, 56)), ("PAST_NOTE", (1, 5))] {
                let register = text.split_once(&format!("#define {name} t")).and_then(|(_, rest)| number(rest));
                assert_eq!(register.and_then(|n| form.reads(n)), Some(place), "wide {name}");
            }
            for (name, place) in [
                ("depthTex", (0, 94)),
                ("pastDepthTex", (1, 9)),
                ("pastNormalTex", (1, 10)),
                ("moveTex", (0, 66)),
                ("hitTex", HITS),
                ("pastColourTex", (1, 8)),
                ("normalTex", (1, 11)),
            ] {
                let register = SOURCE.split_once(&format!(" {name} : register(t")).and_then(|(_, rest)| number(rest));
                assert_eq!(register.and_then(|n| form.reads(n)), Some(place), "wide {name}");
            }
        }
        for (program, name) in [(WIDE_PROGRAM, "rested.wide"), (WIDE_TABLED, "rested.wide.tabled")] {
            if !program.is_empty() {
                let is_one = program.starts_with(b"DXBC") && u32::from_le_bytes(program[24..28].try_into().unwrap()) as usize == program.len();
                assert!(is_one, "71883e40620a567a.{name}.dxil has to be a valid DXIL container");
            }
        }
        assert!(!wide_ready());
    }

    #[test]
    fn fast_source_matches_bindings_and_uses_f16_rne_without_barrier_one() {
        const SOURCE: &str = include_str!("../../shaders/programs/71883e40620a567a.fast.compute.hlsl");
        assert!(SOURCE.contains("float16_t") && SOURCE.contains("g_cells[144]") && SOURCE.contains("Nudge(15u)"));
        assert!(SOURCE.contains("c2_dup") && SOURCE.contains("c3_dup") && SOURCE.contains("best_pnm"));
        assert!(SOURCE.contains("if (active)") && !SOURCE.contains("active || (tid == 0u)"), "fast resolve must not run idle tid == 0 through WaveReadLaneAt or set_tile_flag");
        let barriers = SOURCE
            .lines()
            .filter(|line| line.split("//").next().unwrap_or("").contains("GroupMemoryBarrierWithGroupSync"))
            .count();
        assert_eq!(barriers, 2, "fast resolve must use exactly 2 barriers");
        let number = |text: &str| text.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<usize>().ok();
        let forms = SOURCE.split_once("#if TABLED").and_then(|(_, rest)| rest.split_once("#endif")).and_then(|(both, _)| both.split_once("#else"));
        let (tabled, plain) = forms.expect("the registers of the two fast forms");
        for (form, text) in FAST_FORMS.iter().zip([tabled, plain, tabled]) {
            for (name, place) in [("FLAG", (1, 7)), ("CLASS", (0, 56)), ("PAST_NOTE", (1, 5))] {
                let register = text.split_once(&format!("#define {name} t")).and_then(|(_, rest)| number(rest));
                assert_eq!(register.and_then(|n| form.reads(n)), Some(place), "fast {name}");
            }
            for (name, place) in [
                ("colourTex", (1, 13)),
                ("depthTex", (0, 94)),
                ("cellTex", (1, 6)),
                ("pastDepthTex", (1, 9)),
                ("pastNormalTex", (1, 10)),
                ("moveTex", (0, 66)),
                ("toneTex", (0, 86)),
                ("tileBuf", (1, 0)),
                ("hitTex", HITS),
                ("pastColourTex", (1, 8)),
                ("normalTex", (1, 11)),
            ] {
                let register = SOURCE.split_once(&format!(" {name} : register(t")).and_then(|(_, rest)| number(rest));
                assert_eq!(register.and_then(|n| form.reads(n)), Some(place), "fast {name}");
            }
        }
        for (program, name) in [(FAST_PROGRAM, "fast"), (FAST_TABLED, "fast.tabled")] {
            if !program.is_empty() {
                let is_one = program.starts_with(b"DXBC") && u32::from_le_bytes(program[24..28].try_into().unwrap()) as usize == program.len();
                assert!(is_one, "71883e40620a567a.{name}.dxil has to be a valid DXIL container");
            }
        }
        assert_eq!(fast_said(0, 0), None);
        let line = fast_said(300, 1).unwrap();
        assert!(line.contains("300 traced passes") && line.contains("1 with the title's"), "{line}");
        assert!(!resolve_fast_of(SHOWS));
    }

    #[test]
    fn opaque_dead_chain_skips_only_lighting_rested_pre_resolve_behind_clear_ray_bins() {
        assert!(dead_chosen(|| true, || true));
        assert!(!dead_chosen(|| true, || false), "rayless stays on rayless_refl");
        assert!(!dead_chosen(|| false, || unreachable!("off asks nothing of rays")));

        let mut chain = OpaqueChain::Idle;
        // CS_Tiling_Clear runs before tiling.
        assert_eq!(chain.step(Some(LIGHTING_PHASE), 0x3932_709b_61f0_74d0, "CS_Tiling_Clear", true), None);
        // CS_Tiling_Generate_Opaque is skipped and arms SawTiling.
        assert_eq!(chain.step(Some(LIGHTING_PHASE), LISTS, "CS_Tiling_Generate_Opaque", true), Some(DeadKind::Tiling));
        assert_eq!(chain, OpaqueChain::SawTiling);
        // CS_ClearRayBins and CS_ClearShaderBins MUST run to zero shared indirect args.
        assert_eq!(chain.step(Some(LIGHTING_PHASE), CLEAR_RAY_BINS, "CS_ClearRayBins", true), None);
        assert_eq!(chain, OpaqueChain::ClearedRayBins);
        assert_eq!(chain.step(Some(LIGHTING_PHASE), CLEAR_SHADER_BINS, "CS_ClearShaderBins", true), None);
        assert_eq!(chain, OpaqueChain::ClearedRayBins);
        // Prepass, 6 ray-budget/binning passes, and CS_RaytraceVBuffer are skipped; trace resets to Idle.
        assert_eq!(chain.step(Some(LIGHTING_PHASE), 0x7168_dd78_1ca7_efb9, "CS_RayPrePass_Opaque_SSR", false), Some(DeadKind::PrePass));
        for hash in OPAQUE_AFTER_CLEAR {
            assert_eq!(chain.step(Some(LIGHTING_PHASE), hash, "", false), Some(DeadKind::RayBins), "{hash:016x}");
        }
        assert_eq!(
            chain.step(Some(LIGHTING_PHASE), 0x6d7f_e774_5ab9_c6d8, "CS_RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar", false),
            Some(DeadKind::Trace)
        );
        assert_eq!(chain, OpaqueChain::Idle);
        // Screen probes' trace is never skipped.
        assert_eq!(chain.step(Some(LIGHTING_PHASE), 0x1234, "CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar", false), None);
        // Second-half dead opaque resolve helpers in lighting are skipped; scene, water (phase 11) is never touched.
        assert_eq!(chain.step(Some(LIGHTING_PHASE), 0, "CS_GenerateShaderBins_Tiled", false), Some(DeadKind::Resolve));
        assert_eq!(chain.step(Some(LIGHTING_PHASE), 0, "CS_ResolveScreenSpace", false), Some(DeadKind::Resolve));
        assert_eq!(chain.step(Some(11), LISTS, "CS_Tiling_Generate_Opaque", true), None);
        assert_eq!(chain.step(Some(11), 0, "CS_GenerateShaderBins_Tiled", false), None);
        assert_eq!(chain.step(Some(11), 0, "CS_ResolveScreenSpace", false), None);
        assert_eq!(chain.step(None, 0, "CS_ResolveScreenSpace", false), None);

        // Missing CS_ClearRayBins refuses to skip shared ray binning.
        assert_eq!(chain.step(Some(LIGHTING_PHASE), LISTS, "CS_Tiling_Generate_Opaque", true), Some(DeadKind::Tiling));
        assert_eq!(chain.step(Some(LIGHTING_PHASE), OPAQUE_AFTER_CLEAR[3], "CS_GenerateRayBinOffsets", false), None);
        assert_eq!(chain, OpaqueChain::Idle);

        assert_eq!(dead_said([0; 7]), None);
        let line = dead_said([150, 150, 900, 150, 450, 300, 0]).unwrap();
        assert!(line.contains("1800 passes left out") && line.contains("300 inline, 0 aside"), "{line}");
    }
}