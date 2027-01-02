//! Rests the alpha/smoke bounced-light volume chain: without ray tracing in the frames in which
//! [`super::gather_rest`] rests (`XIAOHU_NATIVE_PC_ALPHA_GI_REST=1`), and with ray tracing in phase
//! with [`crate::engine::probe_rest`] (`XIAOHU_NATIVE_PC_ALPHA_GI_RAYS=1`; both off by default).
//!
//! Even with ray tracing off and `probe_rest` resting the two opaque light caches at 30 Hz, the title still
//! runs a six-pass compute chain every frame for the 32x16x32 camera-frustum bounced-light volume read by
//! particles, smoke, glass, water and fog:
//!
//! 1. `CS_Alpha_Schedule` (`aab1b3c7248ee5de`, 8x4x32 groups)
//! 2. `CS_Alpha_GenerateArgs` (`5b659025dbf3781d`, 1x1x1)
//! 3. `CS_GatherAlphaVBuffer_WithFar` (`36f04a4ed0ad1d9b`, indirect 109–868 groups; traces 4 rays/thread into an empty TLAS)
//! 4. `CS_ShadeAlpha` (`b80cd30e37e3fa05`, 8x4x32 groups; in `lighting | cs | particles/alpha`)
//! 5. `CS_VarianceFilterAlpha` (`5964b734c70b91eb`, 8x4x16 groups; reads previous and current ping-pong volumes)
//! 6. `CS_SpatialFilterAlpha` (`0b922bb75dab88ed`, 8x4x16 groups; writes current ping-pong volumes, followed by
//!    `render/estimate.rs` `Role::Transparent` `clear_air`)
//!
//! In a frame in which [`super::gather_rest::rests`] is true (30 Hz while steady; never on cuts, fast camera
//! turns, or cutscenes), passes 1–4 and 6 (plus `clear_air`) are left out, and pass 5 is replaced by two
//! `CopyResource` copies (128 KiB total) from the previous frame's filtered and clamped 3D volumes (`t1.1`, `t1.4`)
//! into this frame's ping-pong slots (`t1.3`, `t1.2`). The decision is latched once per frame across all
//! recording threads so the six passes always agree, and nothing rests until a full frame has verified all
//! four volume textures.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, PoisonError};

use super::engine::Pipe;
use super::gather_rest::{self, Misses};
use super::light;
use super::rays;
use super::recorder::Recorder;
use super::stand_in::Place;
use super::textures::Tex;
use crate::engine::beats;
use crate::engine::parts::{ALPHA_GI_RAYS, ALPHA_GI_REST};
use crate::engine::probe_rest;

/// Maximum interval between full alpha-GI refreshes (30 Hz console rate, microseconds), so `PROBES_SLOW` (15 Hz) never drags alpha GI below 30 Hz.
const MAX_REST_US: u64 = 33_333;
/// Safety cap when locked 1:1 to `probe_rest` with ray tracing on: avoids ±2 ms scheduling jitter between `update()` and `CS_VarianceFilterAlpha`
/// (and 20 Hz `motion_rest` at speed, or 1-in-2 `rest_slow_even` down to 24 fps = 83 ms + jitter) forcing a trace on a `probe_rest`-rested frame
/// (which lacks the light caches' `(1, 13)` constants).
const MAX_RAYS_REST_US: u64 = 120_000;

/// Which stage of the alpha bounced-light volume chain a compute program belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// `CS_Alpha_Schedule`, `CS_Alpha_GenerateArgs`, `CS_GatherAlphaVBuffer_WithFar`, `CS_Alpha_GenerateShaderBins`.
    RayWork,
    /// `CS_ShadeAlpha`.
    Shade,
    /// `CS_VarianceFilterAlpha`: carries the ping-pong volume pair forward when resting.
    HandsOn,
    /// `CS_SpatialFilterAlpha` (and `estimate.rs` `Role::Transparent` behind it).
    Spatial,
}

const RAY_WORK: [u64; 4] = [
    0xaab1_b3c7_248e_e5de, // CS_Alpha_Schedule
    0x5b65_9025_dbf3_781d, // CS_Alpha_GenerateArgs
    0x36f0_4a4e_d0ad_1d9b, // CS_GatherAlphaVBuffer_WithFar
    0x2781_ba7c_a7d6_8e34, // CS_Alpha_GenerateShaderBins (avoids re-binning stale hits on rested RT frames)
];
const SHADE: u64 = 0xb80c_d30e_37e3_fa05; // CS_ShadeAlpha
const VARIANCE: u64 = 0x5964_b734_c70b_91eb; // CS_VarianceFilterAlpha
const SPATIAL: u64 = 0x0b92_2bb7_5dab_88ed; // CS_SpatialFilterAlpha

/// In `CS_VarianceFilterAlpha`'s table 1: `[previous, current]` 32x16x32 3D volume pairs.
/// Verified invariant across all 13 recorded scenes (`boat-*`, `carpark-*`, `house-under*`, `tunnel-*`)
/// on both even and odd ping-pong frames (`t1.1 -> t1.3` = L0, `t1.4 -> t1.2` = L1).
const PICTURES: [[Place; 2]; 2] = [[(1, 1), (1, 3)], [(1, 4), (1, 2)]];

/// Lock-free per-frame latch packing `(frame << 2) | state` (`0`: none, `1`: runs, `2`: rests).
struct Latch(AtomicU64);

impl Latch {
    const MASK: u64 = 3;
    const RUNS: u64 = 1;
    const RESTS: u64 = 2;

    const fn new() -> Latch {
        Latch(AtomicU64::new(0))
    }

    /// Latches `want()` once for `frame` across all threads and returns the latched decision.
    /// Lists belonging to an older frame than the latest latched never rest.
    fn decide(&self, frame: u64, want: impl FnOnce() -> bool) -> bool {
        let mut cur = self.0.load(Acquire);
        if cur != 0 {
            let latched = cur >> 2;
            if latched == frame {
                return (cur & Self::MASK) == Self::RESTS;
            }
            if latched > frame {
                return false;
            }
        }
        let rests = want();
        let next = (frame << 2) | if rests { Self::RESTS } else { Self::RUNS };
        loop {
            match self.0.compare_exchange_weak(cur, next, AcqRel, Acquire) {
                Ok(_) => return rests,
                Err(seen) => {
                    if seen != 0 {
                        let latched = seen >> 2;
                        if latched == frame {
                            return (seen & Self::MASK) == Self::RESTS;
                        }
                        if latched > frame {
                            return false;
                        }
                    }
                    cur = seen;
                }
            }
        }
    }
}

static LATCH: Latch = Latch::new();
/// A full frame's `CS_VarianceFilterAlpha` verified all four 3D volume textures.
static HANDS_ON: AtomicBool = AtomicBool::new(false);
/// Timestamp (beats microseconds) of the last full `CS_VarianceFilterAlpha` run; 0 = none yet.
static LAST_RAN_US: AtomicU64 = AtomicU64::new(0);
static MISSED: Misses = Misses::new();
/// Since the last log line: `[rayless frames, rayless passes, rays frames, rays passes]`.
static COUNTED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Which step of the alpha bounced-light chain `hash` is, if the part is asked for.
/// Checks the seven known hashes first so unrelated compute dispatches do no atomic loads when off.
#[inline]
pub(super) fn of(hash: u64) -> Option<Step> {
    let step = known(hash)?;
    (ALPHA_GI_REST.is_asked_for() || ALPHA_GI_RAYS.is_asked_for()).then_some(step)
}

fn known(hash: u64) -> Option<Step> {
    match hash {
        SHADE => Some(Step::Shade),
        VARIANCE => Some(Step::HandsOn),
        SPATIAL => Some(Step::Spatial),
        _ => RAY_WORK.contains(&hash).then_some(Step::RayWork),
    }
}

fn within_pace_limit(now_us: u64, last_ran_us: u64, limit_us: u64) -> bool {
    last_ran_us != 0 && now_us.saturating_sub(last_ran_us) < limit_us
}

fn ready(limit_us: u64) -> bool {
    HANDS_ON.load(Acquire) && !MISSED.are_too_many() && within_pace_limit(beats::now_us(), LAST_RAN_US.load(Acquire), limit_us)
}

#[allow(clippy::too_many_arguments)]
fn chosen(
    rayless_on: impl FnOnce() -> bool,
    rays_on: impl FnOnce() -> bool,
    rays: impl FnOnce() -> bool,
    probe_paces: impl FnOnce() -> bool,
    probe_rests: impl FnOnce() -> bool,
    gather_rests: impl FnOnce() -> bool,
    cutscene: impl FnOnce() -> bool,
    is_ready: impl FnOnce(u64) -> bool,
) -> bool {
    if rays() {
        if !rays_on() || cutscene() {
            return false;
        }
        let paces = probe_paces();
        let beat = if paces { probe_rests() } else { gather_rests() };
        beat && is_ready(if paces { MAX_RAYS_REST_US } else { MAX_REST_US })
    } else {
        rayless_on() && gather_rests() && is_ready(MAX_REST_US)
    }
}

/// Whether the six-pass chain rests in `frame` (latched once per frame across all recording threads).
pub(super) fn rests_in(frame: u64) -> bool {
    LATCH.decide(frame, || {
        chosen(|| ALPHA_GI_REST.on(), || ALPHA_GI_RAYS.on(), light::rays, probe_rest::paces, probe_rest::rests, gather_rest::rests, crate::script_watch::cutscene_plays, ready)
    })
}

fn stops(why: &str) {
    HANDS_ON.store(false, Release);
    MISSED.one("the alpha light volume", why);
}

/// Records one left-out dispatch of `RayWork`, `Shade`, or `Spatial`.
#[inline]
pub(super) fn counts_left_out() {
    let base = if light::rays() { 2 } else { 0 };
    COUNTED[base + 1].fetch_add(1, Relaxed);
}

/// Records one rested frame whose two 3D volumes were copied forward in place of `CS_VarianceFilterAlpha`.
#[inline]
pub(super) fn counts_copied() {
    let base = if light::rays() { 2 } else { 0 };
    COUNTED[base].fetch_add(1, Relaxed);
    COUNTED[base + 1].fetch_add(1, Relaxed);
}

/// For the periodic log: counts since the last line, or `None` when nothing rested.
pub(super) fn line() -> Option<String> {
    said(COUNTED.each_ref().map(|c| c.swap(0, Relaxed)))
}

fn said([rayless_frames, rayless_dispatches, rays_frames, rays_dispatches]: [u64; 4]) -> Option<String> {
    let mut out = Vec::new();
    if rayless_frames + rayless_dispatches > 0 {
        out.push(format!(
            "the alpha light volume without rays: rested in {rayless_frames} frames ({rayless_dispatches} passes left out; XIAOHU_NATIVE_PC_ALPHA_GI_REST=0: not)"
        ));
    }
    if rays_frames + rays_dispatches > 0 {
        out.push(format!(
            "the alpha light volume with rays: rested in {rays_frames} frames ({rays_dispatches} passes left out; XIAOHU_NATIVE_PC_ALPHA_GI_RAYS=0: not)"
        ));
    }
    (!out.is_empty()).then(|| out.join("; "))
}

/// Validates that the four texture IDs are distinct and each `[from, to]` pair matches in shape, format, and volume kind.
fn pairs_valid(pairs: &[[(u32, bool, bool, u32, u64, u32, u32, u32); 2]; 2]) -> bool {
    // Tuple: (id, volume, aliased, format, width, height, depth, mips).
    let ids = [pairs[0][0].0, pairs[0][1].0, pairs[1][0].0, pairs[1][1].0];
    let distinct = (0..4).all(|i| ((i + 1)..4).all(|j| ids[i] != ids[j]));
    distinct && pairs.iter().all(|[a, b]| a.1 && b.1 && !a.2 && !b.2 && a.3 == b.3 && a.4 == b.4 && a.5 == b.5 && a.6 == b.6 && a.7 == b.7)
}

impl Recorder {
    /// `CS_VarianceFilterAlpha`, put together but not recorded: verifies the two 3D ping-pong pairs,
    /// and when `rests` copies the previous frame's filtered volumes into this frame's slots.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`]; when `rests`, nothing more comes into its list.
    pub(super) unsafe fn hands_alpha_gi_on(&mut self, pipe: Pipe, rests: bool) -> bool {
        // SAFETY: the caller's.
        let kept = unsafe { self.kept_of_alpha_gi(pipe) };
        if !rests {
            static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
            if kept.is_ok() {
                LAST_RAN_US.store(beats::now_us().max(1), Release);
            }
            HANDS_ON.store(kept.is_ok(), Release);
            if let Err(why) = kept {
                let mut said = SAID.lock().unwrap_or_else(PoisonError::into_inner);
                if said.len() < 6 && !said.contains(&why) {
                    tracing::warn!("the alpha light volume does not rest for now: {why}");
                    said.push(why);
                }
            }
            return false;
        }
        // SAFETY: the caller's.
        match kept.and_then(|pairs| unsafe { self.copy_alpha_gi(&pairs) }) {
            Ok(()) => true,
            Err(why) => {
                stops(&why);
                false
            }
        }
    }

    /// # Safety
    /// As [`Self::hands_alpha_gi_on`].
    unsafe fn kept_of_alpha_gi(&mut self, pipe: Pipe) -> Result<[[Arc<Tex>; 2]; 2], String> {
        if pipe != Pipe::Compute {
            return Err("it is recorded for the second queue".into());
        }
        let mut pairs = Vec::with_capacity(PICTURES.len());
        for places in PICTURES {
            // SAFETY: the caller's.
            let [from, to] = places.map(|place| unsafe { self.picture_said(pipe, place) });
            match (from, to) {
                (Some(from), Some(to)) => pairs.push([from, to]),
                (from, to) => return Err(format!("the volumes at {places:?} are {:?} and {:?}", from.map(|t| t.title), to.map(|t| t.title))),
            }
        }
        let [p0, p1]: [[Arc<Tex>; 2]; 2] = pairs.try_into().map_err(|_| "two volume pairs expected".to_owned())?;
        let key = |t: &Tex| (t.id, t.title.volume(), t.alias_slot.is_some(), t.format, t.title.width, t.title.height, t.title.depth, t.title.mips);
        if !pairs_valid(&[[key(&p0[0]), key(&p0[1])], [key(&p1[0]), key(&p1[1])]]) {
            return Err(format!(
                "volume mismatch: ({}->{}, {}->{})",
                p0[0].id, p0[1].id, p1[0].id, p1[1].id
            ));
        }
        Ok([p0, p1])
    }

    /// # Safety
    /// As [`Self::hands_alpha_gi_on`].
    unsafe fn copy_alpha_gi(&mut self, pairs: &[[Arc<Tex>; 2]; 2]) -> Result<(), String> {
        let all = [pairs[0][0].clone(), pairs[0][1].clone(), pairs[1][0].clone(), pairs[1][1].clone()];
        // SAFETY: the caller's; four distinct 3D textures of matching shape and format, at home, which copies may read and write there.
        let there = unsafe {
            self.aside(&all, |list| {
                rays::barrier(list);
                pairs.iter().for_each(|[from, to]| list.CopyResource(&to.resource, &from.resource));
                rays::barrier(list);
            })
        };
        if there {
            for [_, to] in pairs {
                to.mark_written();
            }
            Ok(())
        } else {
            Err("there was no list for the alpha volumes".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_pass_is_known_once_and_nothing_else_is() {
        let all: std::collections::BTreeSet<u64> = RAY_WORK.into_iter().chain([SHADE, VARIANCE, SPATIAL]).collect();
        assert_eq!(all.len(), 7);
        for hash in RAY_WORK {
            assert_eq!(known(hash), Some(Step::RayWork), "{hash:016x}");
        }
        assert_eq!(known(0x2781_ba7c_a7d6_8e34), Some(Step::RayWork));
        assert_eq!(known(SHADE), Some(Step::Shade));
        assert_eq!(known(VARIANCE), Some(Step::HandsOn));
        assert_eq!(known(SPATIAL), Some(Step::Spatial));
        // Unrelated passes (particles, glass blur, screen probes, reflection resolve) stay untouched.
        for other in [0x6608_1415_3af4_3185, 0x2da4_beb3_8650_9b77, 0x34fb_51b8_a031_2e82, 0x6d7f_e774_5ab9_c6d8, 0] {
            assert_eq!(known(other), None, "{other:016x}");
        }
    }

    #[test]
    fn rests_only_when_wanted_without_rays_while_gather_rests_and_ready() {
        assert!(chosen(|| true, || false, || false, || false, || false, || true, || false, |lim| lim == MAX_REST_US));
        assert!(!chosen(|| false, || false, || false, || false, || false, || unreachable!(), || false, |_| unreachable!()));
        assert!(!chosen(|| true, || false, || true, || unreachable!(), || unreachable!(), || unreachable!(), || false, |_| unreachable!()));
        assert!(!chosen(|| true, || false, || false, || false, || false, || false, || false, |_| unreachable!("gather did not rest")));
        assert!(!chosen(|| true, || false, || false, || false, || false, || true, || false, |_| false));
    }

    #[test]
    fn rests_with_rays_in_phase_with_probe_rest_or_gather_fallback() {
        // With probe_rest pacing, locks 1:1 to probe_rest (ignores gather_rest).
        assert!(chosen(|| false, || true, || true, || true, || true, || false, || false, |lim| lim == MAX_RAYS_REST_US));
        assert!(!chosen(|| false, || true, || true, || true, || false, || true, || false, |_| unreachable!("probe ran")));
        // Without probe_rest pacing, falls back to gather_rest at 30 Hz.
        assert!(chosen(|| false, || true, || true, || false, || false, || true, || false, |lim| lim == MAX_REST_US));
        assert!(!chosen(|| false, || true, || true, || false, || true, || false, || false, |_| unreachable!("gather ran")));
        // Never rests during cutscenes or when rays part is off.
        assert!(!chosen(|| true, || true, || true, || true, || true, || true, || true, |_| unreachable!("cutscene")));
        assert!(!chosen(|| true, || false, || true, || true, || true, || true, || false, |_| unreachable!("off")));
    }

    #[test]
    fn latch_keeps_one_decision_per_frame_and_refuses_older_frames() {
        let latch = Latch::new();
        // Frame 0 runs; repeated calls in frame 0 stay false without re-invoking `want`.
        assert!(!latch.decide(0, || false));
        assert!(!latch.decide(0, || unreachable!("already latched for frame 0")));
        // Frame 1 rests; repeated calls in frame 1 stay true even if readiness flips mid-frame.
        assert!(latch.decide(1, || true));
        assert!(latch.decide(1, || unreachable!("already latched for frame 1")));
        // Older frame 0 arriving late never rests.
        assert!(!latch.decide(0, || unreachable!("older than latched frame")));
        // Frame 2 transitions cleanly back to running.
        assert!(!latch.decide(2, || false));
        assert!(!latch.decide(2, || unreachable!("already latched for frame 2")));
    }

    #[test]
    fn volume_pair_validation_checks_distinct_ids_volume_kind_aliasing_and_shape() {
        let vol = |id| (id, true, false, 26, 32, 16, 32, 1);
        assert!(pairs_valid(&[[vol(566), vol(491)], [vol(568), vol(492)]]));
        // Duplicate ID across or within pairs is rejected.
        assert!(!pairs_valid(&[[vol(491), vol(491)], [vol(568), vol(492)]]));
        assert!(!pairs_valid(&[[vol(566), vol(491)], [vol(491), vol(492)]]));
        // Non-volume or aliased texture is rejected.
        assert!(!pairs_valid(&[[(566, false, false, 26, 32, 16, 32, 1), vol(491)], [vol(568), vol(492)]]));
        assert!(!pairs_valid(&[[(566, true, true, 26, 32, 16, 32, 1), vol(491)], [vol(568), vol(492)]]));
        // Format or dimension mismatch is rejected.
        assert!(!pairs_valid(&[[(566, true, false, 10, 32, 16, 32, 1), vol(491)], [vol(568), vol(492)]]));
        assert!(!pairs_valid(&[[(566, true, false, 26, 64, 16, 32, 1), vol(491)], [vol(568), vol(492)]]));
    }

    #[test]
    fn ping_pong_places_are_four_distinct_table_entries() {
        let all: std::collections::BTreeSet<Place> = PICTURES.iter().flatten().copied().collect();
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn refuses_rest_when_thirty_hz_period_elapsed() {
        assert!(!within_pace_limit(10_000, 0, MAX_REST_US), "no full run yet");
        assert!(within_pace_limit(10_000 + MAX_REST_US - 1, 10_000, MAX_REST_US));
        assert!(!within_pace_limit(10_000 + MAX_REST_US, 10_000, MAX_REST_US), "must refresh at 30 Hz even under PROBES_SLOW");
        assert!(within_pace_limit(10_000 + 55_000, 10_000, MAX_RAYS_REST_US), "20 Hz probe_rest + jitter stays rested");
        assert!(within_pace_limit(10_000 + MAX_RAYS_REST_US - 1, 10_000, MAX_RAYS_REST_US));
        assert!(!within_pace_limit(10_000 + MAX_RAYS_REST_US, 10_000, MAX_RAYS_REST_US));
    }

    #[test]
    fn log_line_appears_only_when_passes_rested() {
        assert_eq!(said([0, 0, 0, 0]), None);
        let text = said([40, 240, 0, 0]).unwrap();
        assert!(text.contains("rested in 40 frames (240 passes left out"), "{text}");
        assert!(text.contains("XIAOHU_NATIVE_PC_ALPHA_GI_REST=0: not"), "{text}");
        let rays_text = said([0, 0, 150, 900]).unwrap();
        assert!(rays_text.contains("with rays: rested in 150 frames (900 passes left out"), "{rays_text}");
        assert!(rays_text.contains("XIAOHU_NATIVE_PC_ALPHA_GI_RAYS=0: not"), "{rays_text}");
    }
}
