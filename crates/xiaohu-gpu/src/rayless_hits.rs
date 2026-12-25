//! With ray tracing off, the programs that shade what a ray hit are left out
//! (`XIAOHU_RAYLESS_HITS_SKIP`, on for Intel, off elsewhere; alias
//! `VICTORY_RAYLESS_HITS_SKIP`).
//!
//! The title sorts the hits of its reflection and probe rays into bins, one
//! for each kind of surface, and runs one compute program a bin over the hits
//! in it: `CS_RaytracingResolve_*`, 1,000 of the 2,711 compute programs of
//! this build. With hardware ray tracing off every node test answers a miss
//! ([`xiaohu_shader::emit::bvh_miss`]), so no bin should ever hold a hit and
//! each of these dispatches should run over nothing (read in the programs; the
//! switch stays off until the pictures were compared). They are made all the
//! same, and they are among the slowest to compile: they and 56 other
//! ray-tracing programs took 43 % of the processor time of the slow programs
//! (over a second each) of the first tier in a preparation measured on an
//! RTX 4070.
//!
//! What a ray that hits nothing needs has other names and stays:
//! `CS_RayMiss`, `CS_ScreenProbe_RayMiss`, `CS_ResolveScreenSpace` (what the
//! ray found on the screen), `CS_DummyResolve`, and the programs that count
//! and sort the bins.
//!
//! The name is read from the container, so another build of the title needs
//! no new list.

use std::sync::OnceLock;

/// Whether the compute program of this name shades what a ray hit.
fn shades_a_hit(name: &str) -> bool {
    name.starts_with("CS_RaytracingResolve_")
}

/// Whether this container is one of the programs left out, whatever the state
/// of ray tracing. Read once, when the container is first seen, and not at all
/// without the switch.
pub(crate) fn of_container(stage: &str, container: &[u8]) -> bool {
    asked() && stage == "compute" && crate::cullfirst::program_name(container).is_some_and(shades_a_hit)
}

/// The switch, whatever the state of ray tracing.
fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_RAYLESS_HITS_SKIP", "VICTORY_RAYLESS_HITS_SKIP")
            .unwrap_or_else(crate::intelgen::is_intel_host)
    })
}

/// The rule: only with the switch on, ray tracing off, and node tests that
/// answer a miss (with `XIAOHU_BVH_MISS=0` they read memory nothing built, and
/// may find anything).
fn leaves_out_for(asked: bool, hw_rt: bool, bvh_miss: bool) -> bool {
    asked && !hw_rt && bvh_miss
}

/// Whether the programs that shade what a ray hit are left out in this run.
/// Said once, when it is so.
pub(crate) fn leaves_out() -> bool {
    let out = leaves_out_for(asked(), xiaohu_shader::emit::hw_rt(), xiaohu_shader::emit::bvh_miss());
    if out {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                "pipelines: ray tracing is off, the programs that shade what a ray hit are neither made nor run \
                 (XIAOHU_RAYLESS_HITS_SKIP)"
            );
        });
    }
    out
}

/// What the key of prepared shaders adds for this switch: nothing where this card does what it
/// does with nothing set, so that the key of every PC stays as it was. Else what is unusual
/// there, so that turning the switch round prepares what was left out.
#[must_use]
pub fn key_part(xiaohu: Option<&str>, victory: Option<&str>, hw_rt: bool, bvh_miss: bool) -> Option<&'static str> {
    // Whether the switch is on where it is not set, as [`asked`] has it: the key is also made
    // before there is a device, so by the card the game will take.
    let intel = crate::intelgen::is_intel_host_for(
        crate::dxgi::selected_adapter().is_some_and(|a| a.vendor_id == crate::intelgen::PCI_VENDOR_INTEL),
        crate::host::on_wine(),
        crate::intelgen::test_vendor_intel(),
    );
    key_part_for(xiaohu, victory, intel, hw_rt, bvh_miss)
}

/// [`key_part`] with the card's default given.
fn key_part_for(
    xiaohu: Option<&str>,
    victory: Option<&str>,
    intel: bool,
    hw_rt: bool,
    bvh_miss: bool,
) -> Option<&'static str> {
    let asked = xiaohu_core::switch::asked_either_in(
        "XIAOHU_RAYLESS_HITS_SKIP",
        xiaohu.map(std::ffi::OsStr::new),
        "VICTORY_RAYLESS_HITS_SKIP",
        victory.map(std::ffi::OsStr::new),
    )
    .unwrap_or(intel);
    let usual = leaves_out_for(intel, hw_rt, bvh_miss);
    match leaves_out_for(asked, hw_rt, bvh_miss) {
        out if out == usual => None,
        true => Some("rayless_hits=out\n"),
        false => Some("rayless_hits=in\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_shades_a_hit_is_named() {
        for name in ["CS_RaytracingResolve_ae7b7f3c", "CS_RaytracingResolve_b1139868"] {
            assert!(shades_a_hit(name), "{name}");
        }
        for name in [
            "CS_RayMiss_de6b91a6",
            "CS_RayMiss_Volumetrics_3c5d8c00",
            "CS_ScreenProbe_RayMiss_80a88544",
            "CS_ResolveScreenSpace_ed816b5d",
            "CS_ResolveScreenSpace_GBufferSSR_ed816b5d",
            "CS_DummyResolve_14a87528",
            "CS_GenerateShaderBins_bbdac3af",
            "CS_GenerateShaderBinOffsets_84edd24c",
            "CS_ClearShaderBins_6dd69c54",
            "CS_TemporalResolve2_Opaque_FrameStatistics_357e0818",
            "CS_ProjDecalResolve_00000000",
        ] {
            assert!(!shades_a_hit(name), "{name}");
        }
    }

    #[test]
    fn nothing_is_left_out_while_a_ray_may_hit() {
        assert!(leaves_out_for(true, false, true));
        assert!(!leaves_out_for(false, false, true), "the switch is off");
        assert!(!leaves_out_for(true, true, true), "ray tracing is on");
        assert!(!leaves_out_for(true, false, false), "node tests read memory");
    }

    #[test]
    fn the_key_changes_only_where_something_is_left_out() {
        let key = |xiaohu, victory, hw_rt, bvh_miss| key_part_for(xiaohu, victory, false, hw_rt, bvh_miss);
        assert_eq!(key(None, None, false, true), None);
        assert_eq!(key(Some("0"), Some("1"), false, true), None, "the first name wins");
        assert_eq!(key(Some("1"), None, true, true), None);
        assert_eq!(key(Some("1"), None, false, false), None);
        assert_eq!(key(Some("1"), None, false, true), Some("rayless_hits=out\n"));
        assert_eq!(key(Some("on"), None, false, true), key(None, Some("1"), false, true));
    }

    #[test]
    fn an_intel_cards_key_changes_only_where_they_are_kept() {
        let key = |xiaohu, victory, hw_rt, bvh_miss| key_part_for(xiaohu, victory, true, hw_rt, bvh_miss);
        // Left out with nothing set: the key it always had.
        assert_eq!(key(None, None, false, true), None);
        assert_eq!(key(Some("1"), None, false, true), None);
        // Asked back in: another key, so that they are prepared.
        assert_eq!(key(Some("0"), None, false, true), Some("rayless_hits=in\n"));
        assert_eq!(key(None, Some("off"), false, true), Some("rayless_hits=in\n"));
        // With ray tracing on, or node tests that read memory, none is left out either way.
        for (hw_rt, bvh_miss) in [(true, true), (true, false), (false, false)] {
            assert_eq!(key(Some("0"), None, hw_rt, bvh_miss), None);
            assert_eq!(key(None, None, hw_rt, bvh_miss), None);
        }
    }
}
