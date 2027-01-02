//! GI/probes-scoped compute barriers and deferred memory waits across provably independent GI dispatches
//! (`XIAOHU_NATIVE_PC_GI_BARRIERS=1`, `gi_barriers` among the parts that take turns; off until measured).
//!
//! By default (`EXACT_WAITS` and `COMPUTE_WAITS` off), every `Said::Memory` and write-to-read `Said::Texture`
//! inside `lighting | cs | gi/probes` emits `Wait::FULL` (`SYNC_ALL -> SYNC_ALL`), draining the entire GPU
//! pipeline between consecutive compute dispatches — including pairs that share zero buffers, zero textures,
//! and zero indirect-argument buffers.
//!
//! With `gi_barriers` on (graphics queue only, bit-exact):
//! 1. Inside `gi/probes` (`purpose::compute_pass(title, phase) == "gi/probes"`), `Said::Memory` and
//!    `written_to_home_reads` texture waits use compute-scoped [`super::waits::Wait::said_for_compute`] instead
//!    of `Wait::FULL`, without changing barriers anywhere outside `gi/probes`.
//! 2. Between verified 1-hop pairwise-disjoint GI dispatches (e.g., `CS_ScreenProbes_TraceRays` ->
//!    `CS_ScreenSpaceBentConesCheckerboard`, `CS_FinalGather_1` -> `CS_ScreenSpaceBentCones_DisocclusionDilate`,
//!    and 6 world-cache pairs audited on recorded RT frames), incoming `Said::Memory` waits are **deferred**
//!    (never dropped) past the independent dispatch so the two dispatches overlap on the GPU, then
//!    unconditionally flushed and merged into the next barrier before any subsequent dispatch, draw, copy,
//!    clear, query, or list end (at most 1 hop per chain, so no transitive dependency can ever be reordered).
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::engine::parts::GI_BARRIERS;

/// Verified pairwise-disjoint consecutive GI dispatch pairs `(prev_hash, next_hash)` audited on recorded
/// day (`street-wet-0-now_a`) and night (`front-night-0-now_a`) RT frames: zero shared UAV/SRV/CBV/indirect
/// buffers or textures, and `next` reads zero heap-indexed outputs of `prev`.
const DISJOINT_PAIRS: [(u64, u64); 8] = [
    // CS_ScreenProbes_TraceRays (RT/L2-bound, ~0.38 ms) -> CS_ScreenSpaceBentConesCheckerboard (SM/ALU-bound, ~0.19 ms, slot_views=0)
    (0xf22a_76fc_b967_ee59, 0x1171_43a2_78e9_a631),
    // CS_IrradianceCache_InsideGeometryCheck -> CS_IrradianceCache_ClearShadingChangeSignals
    (0xefc2_4eb5_fd16_cf7a, 0x6200_a2bc_2cf0_e9e8),
    // CS_IrradianceCache_ClearShadingChangeSignals -> CS_IrradianceCache_GenerateShadeArgs
    (0x6200_a2bc_2cf0_e9e8, 0xe127_e346_9993_ae80),
    // CS_IrradianceCache_IntegrateIrradianceSH -> CS_IrradianceCache_PropagateProbeShadingSignal
    (0x0a5d_4f90_47b3_dce4, 0x93fb_87bd_c729_5d2b),
    // CS_Primary_ClearShadingChangeSignals -> CS_Primary_GenerateShadeArgs
    (0xad20_c49d_82b0_501b, 0x8463_df89_f38d_eca1),
    // CS_Primary_EstimateProbeShadingChange -> CS_Primary_PropagateProbeShadingSignal
    (0x76c3_5de1_c244_4e67, 0x3506_a565_e0d3_a428),
    // CS_FinalGather_1_1_1_0 (~0.23 ms) -> CS_ScreenSpaceBentCones_DisocclusionDilate (reads tex407 written ~650 dispatches earlier)
    (0x940c_2635_dc13_12f4, 0x3811_b073_4e38_9cd6),
    // CS_ClearShaderBins -> CS_ScreenProbes_DownsampleDepthCoordMinMaxBuff
    (0x570f_1473_f464_1b30, 0xaf70_2fa3_ced4_e6be),
];

static SCOPED: AtomicU64 = AtomicU64::new(0);
static DEFERRED: AtomicU64 = AtomicU64::new(0);
static FLUSHED: AtomicU64 = AtomicU64::new(0);

fn is_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| {
        if !GI_BARRIERS.wanted() {
            return false;
        }
        GI_BARRIERS.is_there("gi/probes uses compute-scoped waits and defers memory barriers across disjoint dispatch pairs");
        true
    })
}

/// Whether `gi_barriers` is active just now.
#[inline]
pub(super) fn active() -> bool {
    is_there() && GI_BARRIERS.works()
}

/// Whether this dispatch belongs to `gi/probes` (screen probes, bent cones, or world-space light caches).
#[inline]
pub(super) fn is_gi_dispatch(title: &str, phase: Option<u32>) -> bool {
    super::purpose::compute_pass(title, phase) == "gi/probes"
}

/// Whether `(prev_hash, next_hash)` is an audited pairwise-disjoint GI dispatch pair.
#[inline]
pub(super) fn is_disjoint_pair(prev: u64, next: u64) -> bool {
    DISJOINT_PAIRS.contains(&(prev, next))
}

#[inline]
pub(super) fn note_scoped() {
    SCOPED.fetch_add(1, Relaxed);
}

#[inline]
pub(super) fn note_deferred() {
    DEFERRED.fetch_add(1, Relaxed);
}

#[inline]
pub(super) fn note_flushed(n: u64) {
    if n > 0 {
        FLUSHED.fetch_add(n, Relaxed);
    }
}

fn format_line(scoped: u64, deferred: u64, flushed: u64) -> Option<String> {
    (scoped + deferred + flushed > 0).then(|| {
        format!(
            "gi_barriers: scoped {scoped} GI waits, deferred {deferred} memory barriers across disjoint pairs, flushed {flushed} (XIAOHU_NATIVE_PC_GI_BARRIERS=0: off)"
        )
    })
}

/// Summary line for the periodic report (`render/hooks.rs`).
pub(super) fn line() -> Option<String> {
    format_line(SCOPED.swap(0, Relaxed), DEFERRED.swap(0, Relaxed), FLUSHED.swap(0, Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disjoint_pairs_are_unique_and_directional() {
        for (i, &(a, b)) in DISJOINT_PAIRS.iter().enumerate() {
            assert_ne!(a, b);
            assert!(is_disjoint_pair(a, b));
            assert!(!is_disjoint_pair(b, a), "pair {i} must not match in reverse");
            assert!(DISJOINT_PAIRS[..i].iter().all(|&p| p != (a, b)), "duplicate pair {i}");
        }
        // Dependent pairs must never match (e.g. Inject -> SpatialFilter, Schedule -> Shade).
        assert!(!is_disjoint_pair(0x6bb4_93a3_9685_ddcc, 0x8cb2_7ccf_2d50_c606));
        assert!(!is_disjoint_pair(0x29cb_081b_31c4_db70, 0xa53a_7977_fe76_2268));
    }

    #[test]
    fn gi_dispatch_matches_gi_probes_subpass_only() {
        assert!(is_gi_dispatch("CS_ScreenSpaceBentConesCheckerboard", Some(1)));
        assert!(is_gi_dispatch("CS_ScreenProbes_RadianceSpatialFilter", Some(1)));
        assert!(is_gi_dispatch("CS_IrradianceCache_Shade", Some(1)));
        assert!(is_gi_dispatch("CS_Primary_Shade", Some(1)));
        assert!(!is_gi_dispatch("CS_ShadowRenderTiledCascades", Some(1)));
        assert!(!is_gi_dispatch("CS_BloomDownsampleKaris", Some(15)));
    }

    #[test]
    fn format_line_reports_counts_and_omits_zero() {
        assert_eq!(format_line(0, 0, 0), None);
        let s = format_line(900, 120, 120).unwrap();
        assert!(s.contains("scoped 900") && s.contains("deferred 120") && s.contains("flushed 120"), "{s}");
    }

    #[test]
    fn inactive_when_unasked() {
        if std::env::var_os("XIAOHU_NATIVE_PC_GI_BARRIERS").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert!(!active());
        }
    }
}
