//! Without ray tracing, leaves out reflection and ray-binning compute passes whose results are unread or empty
//! (`XIAOHU_NATIVE_PC_RAYLESS_REFL=1`; off until it is measured and looked at).
//!
//! 1. **Alpha (glass) reflection chain**, while [`GLASS_SEES`] is off: `render/light.rs` already leaves out
//!    `CS_TemporalResolve1_Alpha` (`34992f2b65a789a5`), the sole reader of the alpha reflection textures and
//!    buffers in five recorded frames (`carpark-0`, `carpark-90`, `win_park_def`, `win_street_def`, `night-0`).
//!    Leaving out `CS_Tiling_Generate_Alpha` (`a14c1da4be7b9837`) right behind `CS_Tiling_Clear` leaves the
//!    alpha indirect-argument buffer zeroed across all recording threads, so downstream indirect dispatches run
//!    zero groups; `CS_RayPrePass_Alpha` (`d2b169b82f67ec5b`, `edb8e66237fc38e6`), `CS_DeferredFallbacksAlpha_SkyProbe`
//!    (`b7953a05b189dfc1`), and the full-screen `Part::Nothing` clear for `CS_RayMiss` on layer 1 (`SEEN_THROUGH`)
//!    are left out directly. Same-list ray-budget and ray-binning passes (`c7d7a628`, `03e3e267`/`88def822`,
//!    `9d1d228b`, `50e85445`, `dd411d22`) are left out only after `CS_ClearRayBins` (`f9ed5334`) has run on the
//!    same list behind `CS_Tiling_Generate_Alpha`, keeping the shared ray-trace indirect-argument buffer zeroed.
//! 2. **Empty ray-only dispatches** across all layers: `CS_RaytraceShadows_Mixed` (`0873f80dd84a3c5c`, whose
//!    only two UAV stores in `shaders/replace/0873f80dd84a3c5c.compute.hlsl` require a committed hit and therefore
//!    write nothing against an empty TLAS), and `CS_DummyResolve` (always 0 groups without rays; gated on [`HITS_REST`]).
//! 3. **Unread shader-bin clears and offsets**: `CS_ClearShaderBins` (`u0.1`, 257 groups) for the light caches'
//!    `0x2d20` (`ONLY_HITS`) tables while [`HITS_REST`] and [`SORTS_REST`] are on, and `CS_ClearShaderBins` /
//!    `CS_GenerateShaderBinOffsets` / `CS_ClearShaderBinCoordCounts` (257 groups each) for the screen probes'
//!    `0x2d40` (`PROBES_BINS`) table in frames where [`super::gather_rest::rests`] leaves out all screen-probe ray
//!    and miss passes while [`HITS_REST`] is on.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::gather_rest;
use super::light;
use crate::engine::parts::{GLASS_SEES, HITS_REST, RAYLESS_REFL, SORTS_REST};

/// `CS_Tiling_Generate_Alpha`.
const TILING_ALPHA: u64 = 0xa14c_1da4_be7b_9837;
/// `CS_RayPrePass_Alpha` and `CS_RayPrePass_Alpha_SSR`.
const PREPASS_ALPHA: [u64; 2] = [0xd2b1_69b8_2f67_ec5b, 0xedb8_e662_37fc_38e6];
/// `CS_DeferredFallbacksAlpha_SkyProbe`.
const FALLBACK_ALPHA: u64 = 0xb795_3a05_b189_dfc1;
/// `CS_ClearRayBins` (reflection layers; zeroes shared ray-trace indirect arguments).
const CLEAR_RAY_BINS: u64 = 0xf9ed_5334_3e37_1f47;
/// `CS_ClearShaderBins` (zeroes shared shader-bin indirect arguments).
const CLEAR_SHADER_BINS: u64 = 0x570f_1473_f464_1b30;
/// Same-list ray-budgeting and ray-binning passes behind `CS_ClearRayBins` in the alpha chain:
/// `CS_RayBudgeting_Accumulate`, `CS_RayBudgeting_Cull_RayBinning`, `CS_RayBudgeting_Cull`,
/// `CS_GenerateRayBinOffsets`, `CS_ClearRayCounts`, `CS_GenerateRayBins`.
const ALPHA_AFTER_CLEAR: [u64; 6] = [
    0xc7d7_a628_3fad_3cd6,
    0x03e3_e267_83a5_799b,
    0x88de_f822_f75b_d744,
    0x9d1d_228b_02e5_6a96,
    0x50e8_5445_3343_3879,
    0xdd41_1d22_d78b_3625,
];
/// `CS_RaytraceShadows_Mixed`: every UAV write requires `CommittedStatus() == 1`.
const RAYTRACE_SHADOWS: u64 = 0x0873_f80d_d84a_3c5c;
/// Always 0 groups without rays (`CS_DummyResolve`, three shader variants).
const DUMMY_RESOLVE: &str = "CS_DummyResolve";

/// Program titles for shader-bin clearing, offset prefix-sum, and count clearing.
pub(super) const CLEARS_BINS: &str = "CS_ClearShaderBins";
pub(super) const BIN_OFFSETS: &str = "CS_GenerateShaderBinOffsets";
pub(super) const BIN_EMPTIES: &str = "CS_ClearShaderBinCoordCounts";
/// Where `CS_ClearShaderBins` binds the indirect-arguments buffer (`u0.1`).
pub(super) const CLEAR_DISPATCHES: (u8, u32) = (0, 1);
/// Length of the screen probes' shader-bin indirect-arguments buffer: 362 programs (361 hits + screen-probe misses) * 32 bytes.
pub(super) const PROBES_BINS: u64 = 362 * 32;
/// Layer constant for glass / seen-through reflections in `CS_RayMiss` (`estimate.rs`, `SEEN_THROUGH`).
const SEEN_THROUGH: u32 = 1;

/// Which category of rayless reflection work was left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Alpha,
    RayShadows,
    DummyResolve,
    Bins,
}

impl Kind {
    pub(super) const fn reason(self) -> &'static str {
        match self {
            Self::Alpha => "LEFT OUT (alpha reflections off without rays)",
            Self::RayShadows => "LEFT OUT (ray-traced reflection shadows without rays)",
            Self::DummyResolve => "LEFT OUT (empty dummy resolve without rays)",
            Self::Bins => "LEFT OUT (unread rayless shader bins)",
        }
    }
}

/// Per-recorder state tracking the alpha reflection sequence on a single command list.
/// Reset on [`super::recorder::Recorder::end`] (and therefore [`super::recorder::Recorder::segment`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum AlphaChain {
    #[default]
    Idle,
    /// `CS_Tiling_Generate_Alpha` was skipped on this list; waiting for `CS_ClearRayBins` to run.
    SawTiling,
    /// `CS_ClearRayBins` ran after `CS_Tiling_Generate_Alpha`, so shared ray-trace indirect args are zeroed.
    ClearedRayBins,
}

impl AlphaChain {
    /// Advances the per-list state for a compute dispatch (`hash`, `title`) and returns whether to leave it out.
    pub(super) fn step(&mut self, hash: u64, title: &str, alpha_dead: bool, hits_rest: bool) -> Option<Kind> {
        if hash == RAYTRACE_SHADOWS {
            *self = Self::Idle;
            return Some(Kind::RayShadows);
        }
        if hits_rest && title == DUMMY_RESOLVE {
            *self = Self::Idle;
            return Some(Kind::DummyResolve);
        }
        if !alpha_dead {
            *self = Self::Idle;
            return None;
        }
        if hash == TILING_ALPHA {
            *self = Self::SawTiling;
            return Some(Kind::Alpha);
        }
        if PREPASS_ALPHA.contains(&hash) {
            return Some(Kind::Alpha);
        }
        if hash == FALLBACK_ALPHA {
            *self = Self::Idle;
            return Some(Kind::Alpha);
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
                } else if ALPHA_AFTER_CLEAR.contains(&hash) {
                    Some(Kind::Alpha)
                } else {
                    *self = Self::Idle;
                    None
                }
            }
            Self::Idle => None,
        }
    }
}

/// Counts of left-out dispatches since the last log line: `[Alpha, RayShadows, DummyResolve, Bins]`.
static LEFT_OUT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Whether this part is active now. Asks the part first and `rays()` last so off costs one atomic load.
#[inline]
pub(super) fn rests() -> bool {
    chosen(|| RAYLESS_REFL.on(), light::rays)
}

fn chosen(wanted: impl FnOnce() -> bool, rays: impl FnOnce() -> bool) -> bool {
    wanted() && !rays()
}

/// Whether the alpha (glass) reflection chain has no consumer (`CS_TemporalResolve1_Alpha` is left out).
#[inline]
pub(super) fn alpha_dead() -> bool {
    !GLASS_SEES.on()
}

/// Whether `HITS_REST` is active (required before omitting `CS_DummyResolve` and hit-bin clears/offsets).
#[inline]
pub(super) fn hits_rest() -> bool {
    HITS_REST.on()
}

/// Whether the full-screen `Part::Nothing` clear for `CS_RayMiss` on `layer` can be left out too.
#[inline]
pub(super) fn skips_miss_clear(layer: u32) -> bool {
    skips_miss_clear_for(rests(), alpha_dead(), layer)
}

fn skips_miss_clear_for(on: bool, alpha_dead: bool, layer: u32) -> bool {
    on && alpha_dead && layer == SEEN_THROUGH
}

/// Whether `CS_ClearShaderBins` for an indirect-arguments buffer of `bytes` has no readers on this frame.
#[inline]
pub(super) fn skips_clear_bins(bytes: u64) -> bool {
    skips_clear_bins_for(bytes, HITS_REST.on(), SORTS_REST.on(), gather_rest::rests())
}

fn skips_clear_bins_for(bytes: u64, hits_rest: bool, sorts_rest: bool, gather_rests: bool) -> bool {
    hits_rest && (bytes == light::ONLY_HITS && sorts_rest || bytes == PROBES_BINS && gather_rests)
}

/// Whether `CS_GenerateShaderBinOffsets` (and its paired `CS_ClearShaderBinCoordCounts`) for `PROBES_BINS` has no readers.
#[inline]
pub(super) fn skips_probe_bins(bytes: u64) -> bool {
    skips_probe_bins_for(bytes, HITS_REST.on(), gather_rest::rests())
}

fn skips_probe_bins_for(bytes: u64, hits_rest: bool, gather_rests: bool) -> bool {
    hits_rest && gather_rests && bytes == PROBES_BINS
}

/// Records one left-out dispatch of `kind`.
#[inline]
pub(super) fn counts(kind: Kind) {
    LEFT_OUT[kind as usize].fetch_add(1, Relaxed);
}

/// For the periodic log: counts since the last line, or `None` when nothing was left out.
pub(super) fn line() -> Option<String> {
    said([0, 1, 2, 3].map(|i| LEFT_OUT[i].swap(0, Relaxed)))
}

fn said([alpha, shadows, dummy, bins]: [u64; 4]) -> Option<String> {
    let total = alpha + shadows + dummy + bins;
    (total > 0).then(|| {
        format!(
            "the reflections without rays: {total} passes left out ({alpha} alpha, {shadows} ray shadows, {dummy} dummy resolve, {bins} unread bins; \
             XIAOHU_NATIVE_PC_RAYLESS_REFL=0: not)"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_only_when_wanted_and_without_rays() {
        assert!(chosen(|| true, || false));
        assert!(!chosen(|| true, || true), "rays on");
        assert!(!chosen(|| false, || unreachable!("off asks nothing of rays")));
    }

    #[test]
    fn alpha_chain_skips_dead_passes_only_after_clear_ray_bins_runs() {
        let mut chain = AlphaChain::Idle;
        // CS_Tiling_Clear runs before tiling.
        assert_eq!(chain.step(0x3932_709b_61f0_74d0, "CS_Tiling_Clear", true, true), None);
        assert_eq!(chain, AlphaChain::Idle);
        // CS_Tiling_Generate_Alpha is skipped and enters SawTiling.
        assert_eq!(chain.step(TILING_ALPHA, "CS_Tiling_Generate_Alpha", true, true), Some(Kind::Alpha));
        assert_eq!(chain, AlphaChain::SawTiling);
        // CS_ClearRayBins and CS_ClearShaderBins MUST run to zero shared indirect args.
        assert_eq!(chain.step(CLEAR_RAY_BINS, "CS_ClearRayBins", true, true), None);
        assert_eq!(chain, AlphaChain::ClearedRayBins);
        assert_eq!(chain.step(CLEAR_SHADER_BINS, "CS_ClearShaderBins", true, true), None);
        assert_eq!(chain, AlphaChain::ClearedRayBins);
        // CS_RayPrePass_Alpha and the 5 same-list ray-budget/binning passes are skipped.
        assert_eq!(chain.step(PREPASS_ALPHA[0], "CS_RayPrePass_Alpha", true, true), Some(Kind::Alpha));
        for hash in [0xc7d7_a628_3fad_3cd6, 0x03e3_e267_83a5_799b, 0x9d1d_228b_02e5_6a96, 0x50e8_5445_3343_3879, 0xdd41_1d22_d78b_3625] {
            assert_eq!(chain.step(hash, "", true, true), Some(Kind::Alpha), "{hash:016x}");
        }
        // Downstream CS_RaytraceVBuffer resets state back to Idle (runs 0 groups from zeroed args).
        assert_eq!(chain.step(0x6d7f_e774_5ab9_c6d8, "CS_RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar", true, true), None);
        assert_eq!(chain, AlphaChain::Idle);
        // Alpha fallback on another list is still skipped by its alpha-only hash.
        assert_eq!(chain.step(FALLBACK_ALPHA, "CS_DeferredFallbacksAlpha_SkyProbe", true, true), Some(Kind::Alpha));
    }

    #[test]
    fn missing_clear_ray_bins_refuses_to_skip_shared_ray_binning() {
        let mut chain = AlphaChain::Idle;
        assert_eq!(chain.step(TILING_ALPHA, "CS_Tiling_Generate_Alpha", true, true), Some(Kind::Alpha));
        // Without CLEAR_RAY_BINS in between, shared ray-binning MUST run and reset state to Idle.
        assert_eq!(chain.step(0x9d1d_228b_02e5_6a96, "CS_GenerateRayBinOffsets", true, true), None);
        assert_eq!(chain, AlphaChain::Idle);
        assert_eq!(chain.step(0xdd41_1d22_d78b_3625, "CS_GenerateRayBins", true, true), None);
    }

    #[test]
    fn glass_sees_keeps_entire_alpha_chain_while_keeping_ray_shadow_and_dummy_skips() {
        let mut chain = AlphaChain::Idle;
        for hash in [TILING_ALPHA, PREPASS_ALPHA[0], PREPASS_ALPHA[1], FALLBACK_ALPHA] {
            assert_eq!(chain.step(hash, "", false, true), None, "{hash:016x}");
        }
        assert!(!skips_miss_clear_for(true, false, SEEN_THROUGH));
        assert_eq!(chain.step(RAYTRACE_SHADOWS, "CS_RaytraceShadows_Mixed", false, true), Some(Kind::RayShadows));
        assert_eq!(chain.step(0x38b8_a084_895d_beae, DUMMY_RESOLVE, false, true), Some(Kind::DummyResolve));
        assert_eq!(chain.step(0x38b8_a084_895d_beae, DUMMY_RESOLVE, false, false), None, "requires hits_rest");
    }

    #[test]
    fn opaque_and_water_reflection_passes_stay_untouched() {
        let mut chain = AlphaChain::Idle;
        for hash in [
            0x2cc4_c197_ee29_e291, // CS_Tiling_Generate_Opaque
            0x5e7c_d6d3_557a_6c35, // CS_Tiling_Generate_Water
            0x7168_dd78_1ca7_efb9, // CS_RayPrePass_Opaque_SSR
            0x1127_6d0c_8bbe_180a, // CS_RayPrePass_Water_SSR
            0x8673_2016_6013_5e58, // CS_DeferredFallbacksWater_SkyProbe
            0xc7d7_a628_3fad_3cd6, // CS_RayBudgeting_Accumulate
            0x03e3_e267_83a5_799b, // CS_RayBudgeting_Cull_RayBinning
            0x9d1d_228b_02e5_6a96, // CS_GenerateRayBinOffsets
            0x50e8_5445_3343_3879, // CS_ClearRayCounts
            0xdd41_1d22_d78b_3625, // CS_GenerateRayBins
            0x6d7f_e774_5ab9_c6d8, // CS_RaytraceVBuffer_*
            0x06bb_6e72_8c7c_99bf, // CS_RayMiss
            0x130d_3d04_172e_5456, // CS_ResolveScreenSpace
            0x09a7_3f5b_cb3e_e2e8, // CS_RayBudgeting_Fill
            0x7188_3e40_620a_567a, // CS_TemporalResolve2_Opaque_FrameStatistics
            0x9a33_a94e_2820_9a2f, // CS_TemporalResolve2_Water
        ] {
            assert_eq!(chain.step(hash, "", true, true), None, "{hash:016x}");
        }
        assert!(skips_miss_clear_for(true, true, SEEN_THROUGH));
        assert!(!skips_miss_clear_for(true, true, 0), "opaque keeps Part::Nothing");
        assert!(!skips_miss_clear_for(true, true, 2), "water keeps sky misses");
        assert!(!skips_miss_clear_for(false, true, SEEN_THROUGH), "switch off");
    }

    #[test]
    fn shader_bin_skips_match_only_unread_cache_and_rested_probe_tables() {
        assert_eq!((light::ONLY_HITS, PROBES_BINS), (0x2d20, 0x2d40));
        // Reflection tables (0x2d60) are never skipped by size.
        assert!(!skips_clear_bins_for(0x2d60, true, true, true));
        assert!(!skips_probe_bins_for(0x2d60, true, true));
        // Light caches (0x2d20): only with both hits_rest and sorts_rest.
        assert!(skips_clear_bins_for(0x2d20, true, true, false));
        assert!(!skips_clear_bins_for(0x2d20, true, false, true));
        assert!(!skips_clear_bins_for(0x2d20, false, true, true));
        assert!(!skips_probe_bins_for(0x2d20, true, true));
        // Screen probes (0x2d40): only with both hits_rest and gather_rest resting.
        assert!(skips_clear_bins_for(0x2d40, true, false, true));
        assert!(!skips_clear_bins_for(0x2d40, true, true, false));
        assert!(!skips_clear_bins_for(0x2d40, false, true, true));
        assert!(skips_probe_bins_for(0x2d40, true, true));
        assert!(!skips_probe_bins_for(0x2d40, true, false));
        assert!(!skips_probe_bins_for(0x2d40, false, true));
    }

    #[test]
    fn log_line_appears_only_when_passes_were_left_out() {
        assert_eq!(said([0, 0, 0, 0]), None);
        let text = said([80, 20, 60, 40]).unwrap();
        assert!(text.contains("200 passes left out (80 alpha, 20 ray shadows, 60 dummy resolve, 40 unread bins"), "{text}");
        assert!(text.contains("XIAOHU_NATIVE_PC_RAYLESS_REFL=0: not"), "{text}");
    }
}
