//! What the player wants of the engine's light: whether rays find anything, and which of its passes run (`docs/PC_RENDER.md`, "Light the player leaves
//! out").
//!
//! A pass is known by the sums of its programs ([`super::created::hash`]). One that is left out is not recorded, and what it writes stays as it was, so
//! a change counts from the next frame on. Which programs these are, and that a picture goes on without them, is from Xiaohu Native's `lighting_passes.rs` and
//! `rt_mode.rs` (GPL-3.0-or-later).
use std::sync::{Mutex, OnceLock, PoisonError};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}, fence};
use std::time::Instant;

use xiaohu_native_game::settings::Light;

use super::desc::Pipeline;
use crate::engine::parts::{ENLARGED_REST, GLASS_SEES, HITS_REST, POST_REST, SORTS_REST};

/// The light in the water's volume, in tiles.
const WATER: u8 = 1;
/// Shadows of far lights, by rays.
const DISTANT: u8 = 2;
/// The heap's defragmentation and the shimmering air.
const PASSES: u8 = 4;
/// The depth made as large as the output (`CS_DepthUpscale`). No program read it in 23 whole frames that were written down, with depth of field and blur on
/// (30 Dec 2026), so [`ENLARGED_REST`] leaves it out: a part of its own, which can take turns and be held in a scene for two pictures of one moment. (16 is
/// spoken for.)
const ENLARGED: u8 = 32;
pub(super) const ENLARGES: u64 = 0x53bf_43a0_abcc_da0e;
/// How many points each of its groups writes.
pub(super) const ENLARGED_BY: [u32; 3] = [8, 8, 1];
/// How often it was left out since the last line.
static ENLARGED_LEFT_OUT: AtomicU64 = AtomicU64::new(0);
/// How long a reader of the enlarged depth keeps `CS_DepthUpscale` running after it was last seen (1 second).
const ENLARGED_HOLD_US: u64 = 1_000_000;

/// The enlarged depth texture watched for late SRV/DSV readers in a frame where `enlarged_rest` is in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EnlargedTarget {
    pub(super) id: u32,
    pub(super) object: usize,
}

static ENLARGED_WATCH_SEQ: AtomicU64 = AtomicU64::new(0);
static ENLARGED_WATCH_FRAME: AtomicU64 = AtomicU64::new(0);
static ENLARGED_WATCH_TEX: AtomicU32 = AtomicU32::new(0);
static ENLARGED_WATCH_OBJECT: AtomicUsize = AtomicUsize::new(0);
static ENLARGED_HOLD_UNTIL_US: AtomicU64 = AtomicU64::new(0);

struct EnlargedReaders {
    reads: u64,
    who: String,
    phase: Option<u32>,
    kind: &'static str,
}

impl EnlargedReaders {
    const fn new() -> Self {
        Self { reads: 0, who: String::new(), phase: None, kind: "" }
    }

    fn record(&mut self, kind: &'static str, who: &str, phase: Option<u32>) {
        self.reads += 1;
        self.kind = kind;
        self.phase = phase;
        self.who.clear();
        self.who.push_str(who);
    }

    fn take(&mut self) -> (u64, &'static str, String, Option<u32>) {
        let reads = std::mem::take(&mut self.reads);
        let kind = std::mem::take(&mut self.kind);
        let who = std::mem::take(&mut self.who);
        let phase = self.phase.take();
        (reads, kind, who, phase)
    }
}

static ENLARGED_READERS: Mutex<EnlargedReaders> = Mutex::new(EnlargedReaders::new());

fn enlarged_now_us() -> u64 {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    BEGAN.get_or_init(Instant::now).elapsed().as_micros() as u64
}

fn enlarged_hold_active(now_us: u64, until_us: u64) -> bool {
    until_us != 0 && now_us < until_us
}

/// What the frames before had of the layer one sees through: without rays glasses glowed indoors with it. It writes the picture windows take all their
/// reflections from, so without it they show none, not even of what is on the screen. The glow is likely to have been the sky, which rays without a hit
/// left there; those reflect nothing now (`Role::Misses` in `estimate.rs`), so it may stay ([`GLASS_SEES`]).
const GLASS: u8 = 8;
/// What shades the hits of rays. The engine sorts them by the kind of surface and has a program run over each kind: 1,000 of its programs of compute, some
/// hundreds of dispatches a frame. Without rays there are no hits, and each of them runs over nothing ([`HITS_REST`]). What misses need has other names.
const HITS: u8 = 16;
pub(super) const SHADES_HITS: &str = "CS_RaytracingResolve";

/// What sorts the hits of the light caches' rays by that kind, for those programs alone ([`SORTS_REST`]; the sorting of the picture's own rays is for misses and for
/// what the screen shows as well, and goes on).
const SORTS: u8 = 64;
const SORTERS: [&str; 3] = ["CS_IrradianceCache_GenerateShaderBins", "CS_Primary_GenerateShaderBins", "CS_Alpha_GenerateShaderBins"];
/// What goes before each of them says where the hits of each kind begin, then empties the counts. The engine has one program of each for all its sorts
/// ([`before_sorts`]).
const BEGINS: &str = "CS_GenerateShaderBinOffsets";
const EMPTIES: &str = "CS_ClearShaderBinCoordCounts";
/// How long the list of dispatches is that the first of the two writes for a light cache: 32 bytes for each of 361 programs. (Misses and what the screen
/// shows have a place more each in the others.)
pub(super) const ONLY_HITS: u64 = 361 * 32;
/// Where that program has its view.
pub(super) const DISPATCHES: (u8, u32) = (1, 4);

const PARTS: [(u64, u8); 10] = [
    (0x5dc3_b259_8662_2949, WATER),
    (0x6f22_5b64_1c5b_0708, WATER),
    (0xa1b2_0bc4_7e3c_9597, DISTANT),
    (0xe8c9_6235_8d86_2e3f, DISTANT),
    (0x1782_9ac7_1aab_4e8d, DISTANT),
    (0xafee_a48b_bb99_13ad, DISTANT),
    (0x0238_4a60_fda6_f2d0, PASSES),
    (0x731a_3917_1b56_8298, PASSES),
    (0x3499_2f2b_65a7_89a5, GLASS),
    (ENLARGES, ENLARGED),
];

/// Which of them the player leaves out.
static WITHOUT: AtomicU8 = AtomicU8::new(0);
/// Whether he wants rays to find anything.
static RAYS: AtomicBool = AtomicBool::new(true);

/// The player chooses (nothing: as it usually is).
pub(crate) fn set(of: Light, value: Option<f64>) {
    let keep = value != Some(0.0);
    let part = match of {
        Light::Rays => return RAYS.store(keep, Relaxed),
        Light::ShadowLift => return super::laid::set_lift(value.unwrap_or(0.0) as f32),
        Light::Estimate | Light::Neutral | Light::Reflections | Light::Air | Light::Mirror => return super::recorder::estimate::set(of, value),
        Light::RaysBuild | Light::RaysTriangles | Light::RaysCompaction => return,
        Light::DistantShadows => DISTANT,
        Light::Water => WATER,
        Light::Passes => PASSES,
    };
    if keep { WITHOUT.fetch_and(!part, Relaxed) } else { WITHOUT.fetch_or(part, Relaxed) };
}

/// Whether the player wants them, whatever the card can. (Of his settings, once they are read.)
pub(crate) fn wanted() -> bool {
    RAYS.load(Relaxed) && std::env::var("XIAOHU_NATIVE_PC_RENDER_RAYS").map_or(true, |v| v.trim() != "0")
}

/// Whether rays find anything in this run: as it was wanted when somebody first asked. (The engine takes the memory for what they find as it loads it.)
pub(super) fn rays() -> bool {
    static SAID: OnceLock<bool> = OnceLock::new();
    *SAID.get_or_init(|| {
        let traces = super::card::traces();
        let on = traces && wanted();
        if !traces {
            tracing::warn!("PC renderer: this card traces no rays out of ordinary programs (DXR 1.1): the game runs with ray tracing off");
        }
        if !on {
            tracing::info!("PC renderer: ray tracing is off: nothing is built for rays, and they find nothing");
            WITHOUT.fetch_or(GLASS, Relaxed);
        }
        // (A test's, from the start on. Who reads it all the same finds an old one, or nothing.)
        const ASKED: &str = "XIAOHU_NATIVE_DEPTH_ENLARGED";
        if std::env::var_os(ASKED).is_some() && !xiaohu_native_core::switch::on(ASKED) {
            tracing::info!("PC renderer: the depth is not made as large as the output ({ASKED}=0)");
            WITHOUT.fetch_or(ENLARGED, Relaxed);
        }
        on
    })
}

/// Which of the passes a pipeline belongs to. `title`: what the engine calls it ([`super::purpose::title`]).
pub(super) fn part_of(of: &Pipeline, title: &str) -> u8 {
    part([of.compute, of.mesh, of.vertex, of.pixel]) | if title == SHADES_HITS { HITS } else if SORTERS.contains(&title) { SORTS } else { 0 }
}

fn part(programs: [Option<u64>; 4]) -> u8 {
    PARTS.iter().filter(|(hash, _)| programs.contains(&Some(*hash))).fold(0, |all, (_, part)| all | part)
}

/// Whether it is not recorded now.
pub(super) fn left_out(part: u8) -> bool {
    part != 0
        && (part & WITHOUT.load(Relaxed) != 0 && !sees(part, || GLASS_SEES.on())
            || rests(part, rays, || HITS_REST.on())
            || part & SORTS != 0 && sorts_rest()
            || enlarged_skipped(part, || POST_REST.on()))
}

/// Whether the depth is not made as large as the output now ([`ENLARGED_REST`]). The recorder asks it, and not [`left_out`], for the depth's two copies around
/// that one dispatch are to go with it. Not with the engine's own upscaler, and not while something is looked at closely (a scope, the phone's camera, photo mode,
/// one of the title's scenes): there nobody has looked who reads it.
fn enlarged_may_rest(
    wanted: impl FnOnce() -> bool,
    own_upscaler: impl FnOnce() -> bool,
    held: impl FnOnce() -> bool,
    close: impl FnOnce() -> bool,
    aim_or_rain: impl FnOnce() -> bool,
) -> bool {
    wanted() && !own_upscaler() && !held() && !close() && !aim_or_rain()
}

pub(super) fn enlarged_rests() -> bool {
    enlarged_may_rest(
        || ENLARGED_REST.on(),
        super::upscaler::will_be_own,
        || enlarged_hold_active(enlarged_now_us(), ENLARGED_HOLD_UNTIL_US.load(Acquire)),
        crate::engine::is_looked_at_closely,
        crate::engine::is_aiming_or_raining,
    )
}

/// Whether `enlarged_rest` is currently held off by its reader tripwire and should keep watching for the reader in this frame.
pub(super) fn enlarged_watches_hold() -> bool {
    ENLARGED_REST.on()
        && !super::upscaler::will_be_own()
        && enlarged_hold_active(enlarged_now_us(), ENLARGED_HOLD_UNTIL_US.load(Acquire))
}

/// Arms the tripwire for the rest of `frame` (after `CS_DepthUpscale` is skipped, or while held by an active reader).
pub(super) fn enlarged_arm(frame: u64, target: EnlargedTarget) {
    if frame == 0 || target.id == 0 {
        return;
    }
    let seq = ENLARGED_WATCH_SEQ.load(Relaxed);
    // Odd sequence marks an in-progress update so readers never observe a torn (frame, id, object).
    ENLARGED_WATCH_SEQ.store(seq.wrapping_add(1) | 1, Relaxed);
    fence(Release);
    ENLARGED_WATCH_TEX.store(target.id, Relaxed);
    ENLARGED_WATCH_OBJECT.store(target.object, Relaxed);
    ENLARGED_WATCH_FRAME.store(frame, Relaxed);
    fence(Release);
    ENLARGED_WATCH_SEQ.store(seq.wrapping_add(2) & !1, Release);
}

/// Disarms the tripwire when `CS_DepthUpscale` runs unheld (fresh enlarged depth is written).
pub(super) fn enlarged_disarm() {
    if ENLARGED_WATCH_FRAME.load(Relaxed) == 0 {
        return;
    }
    let seq = ENLARGED_WATCH_SEQ.load(Relaxed);
    ENLARGED_WATCH_SEQ.store(seq.wrapping_add(1) | 1, Relaxed);
    fence(Release);
    ENLARGED_WATCH_FRAME.store(0, Relaxed);
    ENLARGED_WATCH_TEX.store(0, Relaxed);
    ENLARGED_WATCH_OBJECT.store(0, Relaxed);
    fence(Release);
    ENLARGED_WATCH_SEQ.store(seq.wrapping_add(2) & !1, Release);
}

#[inline]
fn enlarged_watch_within(frame: impl FnOnce() -> u64, max_ahead: u64) -> Option<EnlargedTarget> {
    let watched = ENLARGED_WATCH_FRAME.load(Acquire);
    if watched == 0 {
        return None;
    }
    let frame = frame();
    if frame == 0 || frame < watched || frame - watched > max_ahead {
        return None;
    }
    let s1 = ENLARGED_WATCH_SEQ.load(Acquire);
    if s1 & 1 != 0 {
        return None;
    }
    let f = ENLARGED_WATCH_FRAME.load(Relaxed);
    let id = ENLARGED_WATCH_TEX.load(Relaxed);
    let object = ENLARGED_WATCH_OBJECT.load(Relaxed);
    fence(Acquire);
    let s2 = ENLARGED_WATCH_SEQ.load(Acquire);
    (s1 == s2 && f != 0 && frame >= f && frame - f <= max_ahead && id != 0).then_some(EnlargedTarget { id, object })
}

/// Returns the watched enlarged depth target only on draws/dispatches recorded after `CS_DepthUpscale` in the same frame.
#[inline]
pub(super) fn enlarged_watch_for(frame: impl FnOnce() -> u64) -> Option<EnlargedTarget> {
    enlarged_watch_within(frame, 0)
}

/// Returns the watched enlarged depth target through the next frame as well (`frame == watched || frame == watched + 1`),
/// for low-frequency paths (`Recorder::aside`, texture copies) that may run before the next `CS_DepthUpscale`.
#[inline]
pub(super) fn enlarged_watch_next(frame: impl FnOnce() -> u64) -> Option<EnlargedTarget> {
    enlarged_watch_within(frame, 1)
}

/// Records a reader of the enlarged depth and holds `CS_DepthUpscale` enabled for [`ENLARGED_HOLD_US`] from now.
pub(super) fn enlarged_was_read(kind: &'static str, who: &str, phase: Option<u32>) {
    let until = enlarged_now_us().saturating_add(ENLARGED_HOLD_US);
    ENLARGED_HOLD_UNTIL_US.fetch_max(until, Release);
    ENLARGED_READERS.lock().unwrap_or_else(PoisonError::into_inner).record(kind, who, phase);
}

/// It was left out of a frame.
pub(super) fn enlarged_is_left_out() {
    counts(ENLARGED);
}

/// A pass of this kind was left out of a frame. (Said once for each, where its pipeline is asked for.)
pub(super) fn counts(part: u8) {
    if part & ENLARGED != 0 {
        ENLARGED_LEFT_OUT.fetch_add(1, Relaxed);
    }
}

fn format_enlarged_line(times: u64, reads: u64, kind: &str, who: &str, phase: Option<u32>) -> Option<String> {
    if reads > 0 {
        let phase = phase.map_or_else(|| "no phase".to_owned(), crate::engine::order::phase_name);
        let who = if who.is_empty() { "unknown" } else { who };
        let prefix = if times > 0 { format!("left out {times} times; ") } else { String::new() };
        return Some(format!("the enlarged depth: {prefix}read {reads} times as {kind} by {who} in {phase} (held made for 1 s)"));
    }
    (times > 0).then(|| {
        format!(
            "the enlarged depth: left out {times} times; no program was seen to read it (XIAOHU_NATIVE_PC_ENLARGED_REST, XIAOHU_NATIVE_PC_POST_REST or \
             XIAOHU_NATIVE_DEPTH_ENLARGED=0)"
        )
    })
}

/// For the log: how often the depth was not made as large as the output since the last time.
pub(super) fn line() -> Option<String> {
    let times = ENLARGED_LEFT_OUT.swap(0, Relaxed);
    let (reads, kind, who, phase) = ENLARGED_READERS.lock().unwrap_or_else(PoisonError::into_inner).take();
    format_enlarged_line(times, reads, kind, &who, phase)
}

/// Whether the light caches' hits are not sorted now: there are none, and nobody would read it.
fn sorts_rest() -> bool {
    !rays() && HITS_REST.on() && SORTS_REST.on()
}

/// What goes before a sort.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Before {
    Begins,
    Empties,
}

/// Which of the two a program is, while the caches' sorts rest.
#[inline]
pub(super) fn before_sorts(title: &str) -> Option<Before> {
    let it = match title {
        BEGINS => Before::Begins,
        EMPTIES => Before::Empties,
        _ => return None,
    };
    sorts_rest().then_some(it)
}

/// Whether it is `CS_DepthUpscale` and `POST_REST` is on. (Of [`ENLARGED_REST`] the recorder asks: [`enlarged_rests`].)
fn enlarged_skipped(part: u8, wanted: impl Fn() -> bool) -> bool {
    part & ENLARGED != 0 && wanted()
}

/// Whether it is the reflections of windows, and they are wanted without rays too. (Asked only where they would be left out.)
fn sees(part: u8, wanted: impl Fn() -> bool) -> bool {
    part == GLASS && wanted()
}

/// Whether it is for hits, and there are none. (Whether that is wanted is asked last: with ray tracing on nobody hears of it.)
fn rests(part: u8, rays: impl Fn() -> bool, wanted: impl Fn() -> bool) -> bool {
    part & HITS != 0 && !rays() && wanted()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_shades_hits_rests_only_without_rays() {
        let of = |title| part_of(&Pipeline { compute: Some(1), mesh: None, vertex: None, pixel: None, graphics: None }, title);
        assert_eq!(of(SHADES_HITS), HITS);
        // What misses need, and what counts and sorts the hits.
        for title in ["", "CS_RayMiss", "CS_ScreenProbe_RayMiss", "CS_ResolveScreenSpace", "CS_ResolveScreenSpace_GBufferSSR", "CS_DummyResolve", "CS_GenerateShaderBinOffsets"] {
            assert_eq!(of(title), 0, "{title}");
        }
        assert!(rests(HITS, || false, || true));
        assert!(!rests(HITS, || false, || false), "nobody asked for it");
        assert!(!rests(HITS, || true, || unreachable!("with rays it is not even asked")));
        assert!(!rests(WATER | GLASS, || false, || true));
    }

    #[test]
    fn what_sorts_for_the_light_caches_alone_is_told_from_the_rest() {
        let of = |title| part_of(&Pipeline { compute: Some(1), mesh: None, vertex: None, pixel: None, graphics: None }, title);
        assert!(SORTERS.iter().all(|title| of(title) == SORTS));
        for title in ["CS_ScreenProbes_GenerateShaderBins", "CS_GenerateShaderBins_Tiled", "CS_ClearShaderBins", BEGINS, EMPTIES] {
            assert_eq!(of(title), 0, "{title}");
        }
        // (The three lengths of the recordings: a light cache's, the probes' on the screen, the picture's.)
        assert_eq!([0x2d20, 0x2d40, 0x2d60].map(|bytes| bytes == ONLY_HITS), [true, false, false]);
        assert!(!rests(SORTS, || false, || true), "a switch of its own");
    }

    #[test]
    fn windows_reflect_without_rays_only_if_it_is_asked_for() {
        let glass = part([Some(0x3499_2f2b_65a7_89a5), None, None, None]);
        assert_eq!(glass, GLASS);
        assert!(sees(glass, || true) && !sees(glass, || false));
        // The others stay as the player has them, and are not asked about it.
        for other in [WATER, DISTANT, PASSES, ENLARGED, HITS, SORTS] {
            assert!(!sees(other, || unreachable!("{other} is no window")));
        }
    }

    #[test]
    fn post_rest_skips_depth_upscale_alone() {
        assert!(enlarged_skipped(ENLARGED, || true));
        assert!(!enlarged_skipped(ENLARGED, || false));
        for other in [WATER, DISTANT, PASSES, GLASS, HITS, SORTS] {
            assert!(!enlarged_skipped(other, || true), "{other}");
        }
    }

    #[test]
    fn only_the_enlarged_depth_is_counted_and_the_line_says_how_often() {
        // (Nobody else counts here: the other tests ask `left_out` alone.)
        assert_eq!(line(), None);
        for other in [0, WATER, DISTANT, PASSES, GLASS, HITS] {
            counts(other);
        }
        assert_eq!(line(), None);
        (0..3).for_each(|_| counts(ENLARGED));
        counts(ENLARGED | PASSES);
        let said = line().unwrap();
        assert!(said.starts_with("the enlarged depth: left out 4 times"), "{said}");
        assert_eq!(line(), None);
    }

    #[test]
    fn enlarged_tripwire_holds_for_a_second_and_reports_reader() {
        // Guards block resting for native upscaler, close view, aiming/rain, or active hold.
        assert!(enlarged_may_rest(|| true, || false, || false, || false, || false));
        assert!(!enlarged_may_rest(|| false, || unreachable!(), || unreachable!(), || unreachable!(), || unreachable!()));
        assert!(!enlarged_may_rest(|| true, || true, || false, || false, || false));
        assert!(!enlarged_may_rest(|| true, || false, || true, || false, || false));
        assert!(!enlarged_may_rest(|| true, || false, || false, || true, || false));
        assert!(!enlarged_may_rest(|| true, || false, || false, || false, || true));
        // Hold lasts ENLARGED_HOLD_US and refreshes while a reader keeps showing up, then expires.
        assert!(!enlarged_hold_active(0, 0));
        let until = 5_000_000u64 + ENLARGED_HOLD_US;
        assert!(enlarged_hold_active(5_000_000, until));
        assert!(enlarged_hold_active(5_999_999, until));
        assert!(!enlarged_hold_active(6_000_000, until));
        let refreshed = 5_500_000u64 + ENLARGED_HOLD_US;
        assert!(enlarged_hold_active(6_499_999, refreshed));
        assert!(!enlarged_hold_active(6_500_000, refreshed));
        // One log line reports reader, phase, kind, and count; unchanged when unread.
        let mut readers = EnlargedReaders::new();
        readers.record("SRV", "PS_CompositeNMB", Some(15));
        readers.record("DSV", "PS_CompositeNMB", Some(15));
        let (reads, kind, who, phase) = readers.take();
        let msg = format_enlarged_line(12, reads, kind, &who, phase).unwrap();
        assert_eq!(msg, "the enlarged depth: left out 12 times; read 2 times as DSV by PS_CompositeNMB in phase 15 (held made for 1 s)");
        assert_eq!(format_enlarged_line(0, 0, "", "", None), None);
    }

    #[test]
    fn enlarged_watch_spans_next_frame_until_disarmed() {
        enlarged_disarm();
        assert_eq!(enlarged_watch_for(|| 100), None);
        assert_eq!(enlarged_watch_next(|| 100), None);

        let target = EnlargedTarget { id: 449, object: 0x1f30_e072_c70 };
        enlarged_arm(100, target);
        assert_eq!(enlarged_watch_for(|| 99), None);
        assert_eq!(enlarged_watch_for(|| 100), Some(target));
        assert_eq!(enlarged_watch_for(|| 101), None);
        assert_eq!(enlarged_watch_next(|| 99), None);
        assert_eq!(enlarged_watch_next(|| 100), Some(target));
        assert_eq!(enlarged_watch_next(|| 101), Some(target));
        assert_eq!(enlarged_watch_next(|| 102), None);

        enlarged_disarm();
        assert_eq!(enlarged_watch_for(|| 100), None);
        assert_eq!(enlarged_watch_next(|| 100), None);
        assert_eq!(enlarged_watch_next(|| 101), None);

        let mut readers = EnlargedReaders::new();
        readers.record("aside", "Recorder::aside", Some(15));
        let (reads, kind, who, phase) = readers.take();
        let msg = format_enlarged_line(3, reads, kind, &who, phase).unwrap();
        assert_eq!(msg, "the enlarged depth: left out 3 times; read 1 times as aside by Recorder::aside in phase 15 (held made for 1 s)");
    }

    #[test]
    fn a_pass_is_left_out_while_the_player_wants_it() {
        let of = |hash| part([Some(hash), None, None, None]);
        let (water, far, other) = (of(PARTS[1].0), of(PARTS[3].0), of(1));
        assert_eq!((water, far, other), (WATER, DISTANT, 0));
        assert_eq!(part([None, None, Some(1), Some(PARTS[7].0)]), PASSES);
        assert_eq!(of(PARTS[9].0), ENLARGED);
        let now = || [water, far, other].map(left_out);
        assert_eq!(now(), [false; 3]);
        set(Light::Water, Some(0.0));
        assert_eq!(now(), [true, false, false]);
        set(Light::DistantShadows, Some(0.0));
        set(Light::Water, None);
        assert_eq!(now(), [false, true, false]);
        set(Light::DistantShadows, Some(1.0));
        assert_eq!(now(), [false; 3]);
    }
}
