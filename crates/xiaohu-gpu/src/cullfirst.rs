//! Keep the title's dependent culling pipeline chain available before its draws.
//!
//! The title builds a depth pyramid, resets culling counters, and then fills
//! those counters with visibility results consumed by indirect mesh dispatches.
//! If one of those pipelines is skipped or its first draw returns before the
//! host pipeline exists, later draws can consume stale counters from another
//! frame and make trees or objects flicker. Culling-chain pipelines therefore
//! bypass the diagnostic skip lists (`XIAOHU_SKIP_PIPELINES` and `XIAOHU_LEAVE_OUT`)
//! and wait for creation on first use. A matching skip hash is reported once;
//! the AMD breakable-glass prepass and AMD leave-out crash workarounds remain
//! authoritative.
//!
//! `XIAOHU_CULL_FIRST=0` (or `off`/`false`/`no`; alias `VICTORY_CULL_FIRST`)
//! disables this guard for diagnostics.

use std::ffi::OsStr;
use std::sync::OnceLock;

/// The program name embedded in a shader container, without its group or
/// wrapper suffix.
pub(crate) fn program_name(container: &[u8]) -> Option<&str> {
    let name = crate::pipeline::entry_name(container)?.strip_suffix("_Wrapped")?;
    (name.len() >= 4).then_some(name)
}

/// Remove an optional eight-digit hash suffix.
fn bare(name: &str) -> &str {
    match name.rsplit_once('_') {
        Some((head, tail))
            if tail.len() == 8 && tail.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
        {
            head
        }
        _ => name,
    }
}

/// Whether a program builds the depth pyramid, resets culling counts, or
/// produces the visibility results consumed by indirect mesh dispatches.
pub(crate) fn in_chain(name: &str) -> bool {
    let name = bare(name);
    let has = |part: &str| name.contains(part);
    has("DepthPyramid")
        || has("DownsampleMinDepth")
        || has("HiZ")
        || has("Hiz")
        || has("BatchCull")
        || has("CullMeshlets")
        || has("CulledMeshlet")
        || has("BatchCSCull")
        || has("BatchNoCull")
        || has("CullMaskPass")
        || name == "CS_Visibility"
}

/// Whose picture a program that picks buffer views from the view heap by an
/// index spoils when the views are still null (`crate::draw`'s
/// `before_submission`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum IndexUser {
    Other = 0,
    /// Poses a body or draws one. The posing programs (`CS_PedStandardSkinning_*`,
    /// `CS_PosOnlyLodSkinning*`) pick two views for a piece: the mesh (positions,
    /// bone numbers and weights together) and the table that turns the mesh's bone
    /// numbers into the body's. With the table alone null every number reads 0:
    /// the whole piece hangs on one bone, unbent. With the mesh null the
    /// positions and weights are 0 too, and the piece is not seen at all.
    Body = 1,
    /// Decides which objects are drawn: what it reads as 0 is not drawn in
    /// that frame.
    Cull = 2,
}

/// The [`IndexUser`] a program is, by its name.
pub(crate) fn index_user(name: &str) -> IndexUser {
    let name = bare(name);
    let has = |part: &str| name.contains(part);
    if in_chain(name) {
        IndexUser::Cull
    } else if has("PedStandardSkinning")
        || has("ComputeSkinning")
        || has("LodSkinning")
        || has("clothSkinning")
        || has("Morphable")
        || has("PedTransform")
        || has("PreSkin")
    {
        IndexUser::Body
    } else {
        IndexUser::Other
    }
}

/// Where a program finds the first views it picks by index, for the programs
/// where the processor can read it too (read in their code). Which views a
/// culling program picks after these stands in records the card writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnViews {
    /// The index is a root constant: this word of this root parameter.
    RootWord { root: usize, word: usize },
    /// Two indices, `at` bytes into the constant buffer whose view stands
    /// `entry` bytes into the table at this root parameter: the mesh, and the
    /// table of the bone numbers ([`IndexUser::Body`]).
    Constants { root: usize, entry: u64, at: u64 },
}

/// The [`OwnViews`] of a program, by its name.
pub(crate) fn own_views(name: &str) -> Option<OwnViews> {
    if name.starts_with("CS_BatchCullMeshlets") || name.starts_with("CS_BatchCullPreSkinnedMeshlets") {
        Some(OwnViews::RootWord { root: 1, word: 1 })
    } else if name.starts_with("CS_PedStandardSkinning_") {
        Some(OwnViews::Constants { root: 1, entry: 0x100, at: 0x40 })
    } else if name.starts_with("CS_PosOnlyLodSkinning") {
        Some(OwnViews::Constants { root: 1, entry: 0x40, at: 0x40 })
    } else {
        None
    }
}

/// A view a list picks by index, as a bind of [`own_views`]' programs told it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnView {
    /// This slot of the view heap.
    Slot(u32),
    /// The two slots named by the words at this title address, read at the
    /// submission: the title may write them after the bind.
    At(u64),
}

/// Only compute and pixel shaders in the original console container participate.
pub(crate) fn of_container(stage: &str, container: &[u8]) -> bool {
    matches!(stage, "compute" | "pixel") && program_name(container).is_some_and(in_chain)
}

fn enabled_by_default(xiaohu: Option<&OsStr>, victory: Option<&OsStr>) -> bool {
    xiaohu_core::switch::asked_either_in("XIAOHU_CULL_FIRST", xiaohu, "VICTORY_CULL_FIRST", victory)
        .unwrap_or(true)
}

/// Whether the culling-chain guard is active (on by default).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let xiaohu = std::env::var_os("XIAOHU_CULL_FIRST");
        let victory = std::env::var_os("VICTORY_CULL_FIRST");
        let on = enabled_by_default(xiaohu.as_deref(), victory.as_deref());
        tracing::info!(
            on,
            "culling: dependent title pipelines cannot be skipped and wait for creation (XIAOHU_CULL_FIRST)"
        );
        on
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_program_names_from_wrapped_containers() {
        assert_eq!(
            program_name(b"\0\x01billboard_nobump:CS_RaytracingResolve_a56bfb9c_Wrapped\0"),
            Some("CS_RaytracingResolve_a56bfb9c")
        );
        assert_eq!(program_name(b"not a shader container"), None);
        assert_eq!(program_name(b"abc_Wrapped"), None);
    }

    #[test]
    fn recognizes_only_the_dependent_culling_chain() {
        for name in [
            "g:CS_InitDepthPyramid3x3_0123abcd",
            "CS_DepthPyramid4",
            "PS_DownsampleMinDepth",
            "CS_InitBatchCullDispatchArgs",
            "CS_BatchCullInitArgs",
            "CS_InitTotalCulledMeshlets",
            "CS_ClearCulledMeshletOffsets",
            "CS_AllocBatchCSCullOutput",
            "x:CS_BatchCullMeshlets_Prev_deadbeef",
            "CS_Tree_BatchCull",
            "CS_Visibility",
            "CS_CullMaskPass",
        ] {
            assert!(in_chain(name), "{name}");
        }
        for name in [
            "CS_LodBlend",
            "CS_RaytracingResolve",
            "PS_Visibility2",
            "CS_Tonemap_0123abcd",
        ] {
            assert!(!in_chain(name), "{name}");
        }
    }

    #[test]
    fn tells_programs_that_pose_bodies_from_those_that_cull() {
        for name in [
            "CS_PedStandardSkinning_0_15f19d85",
            "CS_PedStandardSkinning_12",
            "CSComputeSkinningPed_1c34db0a",
            "CS_PosOnlyLodSkinningSecmo",
            "clothSkinning_a250f417",
            "CS_MorphableShapeSolve",
            "MSNC_VS_PedTransformSkin_Decals",
            "MS_VS_LinearDepthPreSkin",
        ] {
            assert_eq!(index_user(name), IndexUser::Body, "{name}");
        }
        for name in ["CS_BatchCullPreSkinnedMeshlets", "CS_BatchCullInitArgs", "CS_Visibility"] {
            assert_eq!(index_user(name), IndexUser::Cull, "{name}");
        }
        // Vehicles and foliage are skinned too, in nearly every list.
        for name in ["MSR_VS_TransformSkinD_NoDeform", "MSNC_VS_LinearDepthSkin", "CS_RayMiss"] {
            assert_eq!(index_user(name), IndexUser::Other, "{name}");
        }
    }

    #[test]
    fn knows_where_the_programs_whose_first_views_can_be_read_name_them() {
        let word = Some(OwnViews::RootWord { root: 1, word: 1 });
        assert_eq!(own_views("CS_BatchCullMeshlets_Prev_445ed429"), word);
        assert_eq!(own_views("CS_BatchCullPreSkinnedMeshlets_b589f3cd"), word);
        assert_eq!(own_views("CS_PedStandardSkinning_12"), Some(OwnViews::Constants { root: 1, entry: 0x100, at: 0x40 }));
        assert_eq!(own_views("CS_PosOnlyLodSkinningSecmo"), Some(OwnViews::Constants { root: 1, entry: 0x40, at: 0x40 }));
        // Their indices stand in buffers.
        for name in ["CS_BatchCullBatchCSMeshlets", "CS_Tree_BatchCull", "CSComputeSkinningPed", "CS_BatchCullInitArgs"] {
            assert_eq!(own_views(name), None, "{name}");
        }
    }

    #[test]
    fn guards_only_compute_and_pixel_containers() {
        let bytes = b"a:CS_Tree_BatchCull_0123abcd_Wrapped";
        assert!(of_container("compute", bytes));
        assert!(of_container("pixel", bytes));
        assert!(!of_container("vertex", bytes));
        assert!(!of_container("mesh", bytes));
    }

    #[test]
    fn guard_is_enabled_unless_explicitly_disabled() {
        for value in [
            None,
            Some(""),
            Some("1"),
            Some("true"),
            Some("yes"),
            Some("on"),
            Some("unknown"),
        ] {
            assert!(enabled_by_default(value.map(OsStr::new), None), "{value:?}");
        }
        for value in [
            Some("0"),
            Some("off"),
            Some("false"),
            Some("no"),
            Some(" OFF "),
            Some("\"0\""),
        ] {
            assert!(!enabled_by_default(value.map(OsStr::new), None), "{value:?}");
        }
        // VICTORY_CULL_FIRST fallback when XIAOHU_CULL_FIRST is unset or blank; XIAOHU_ wins.
        assert!(!enabled_by_default(None, Some(OsStr::new("0"))));
        assert!(!enabled_by_default(Some(OsStr::new(" ")), Some(OsStr::new("off"))));
        assert!(enabled_by_default(Some(OsStr::new("1")), Some(OsStr::new("0"))));
        assert!(!enabled_by_default(Some(OsStr::new("0")), Some(OsStr::new("1"))));
    }
}
