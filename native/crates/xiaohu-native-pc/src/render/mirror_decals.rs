//! Decal draws inside the mirror reflection pass (`phase 43`), left out while driving fast (`XIAOHU_NATIVE_MIRROR_DECALS_AT_SPEED=1`, off by default;
//! `engine::parts::MIRROR_DECALS_AT_SPEED`).
//!
//! In `phase 43` (`mirror reflection`), the title draws surface decal overlays (dirt, stickers, bullet holes, stains: `PS_MirrorReflectionDeferredDecalTextured*`,
//! `MS_VS_MirrorReflectionTransformDecalsD*`, `VS_MirrorReflectionTransformSkinDecalsD*`) on top of already-drawn opaque geometry. While driving fast
//! (`samplers::is_fast()`), these small overlays inside rear-view and planar mirrors are unseen; skipping them leaves car outlines, paint, wheels, lights,
//! roads, and buildings in mirrors whole while saving both CPU draw recording and GPU draw work on every card.
//!
//! Shares V04's camera-speed estimate (`render/samplers.rs`), so standing, walking, parked, camera orbit, cuts, pauses, Photo Mode (`PHOTO_PARTS`),
//! aiming, narrow rifle scopes, and cutscenes keep every mirror decal intact.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::engine::parts::MIRROR_DECALS_AT_SPEED;

/// The engine's mirror reflection render phase (`render/purpose.rs`).
const MIRROR_PHASE: u32 = 43;

/// Mirror-reflection decal draws seen while the part is in place, and those left out, since the last log line.
static SEEN: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);

/// Whether a draw with pipeline `title` in `phase` is a decal overlay inside the mirror reflection pass.
/// Never matches opaque mirror draws (`MirrorReflectionTextured`, `MirrorReflectionDeferredTextured`) or main-view G-buffer decals (phase 74).
pub(super) fn is_mirror_decal(title: &str, phase: Option<u32>) -> bool {
    phase == Some(MIRROR_PHASE) && title.contains("MirrorReflection") && title.contains("Decal")
}

/// Whether an eligible mirror decal draw is skipped given part state, shared speed state, and cutscene state.
#[inline]
fn should_skip(on: bool, fast: bool, cutscene: bool) -> bool {
    on && fast && !cutscene
}

/// What the list of draws says of this draw if it is left out; `None`: drawn as usual.
#[inline]
pub(super) fn left_out(title: &str) -> Option<&'static str> {
    let on = MIRROR_DECALS_AT_SPEED.on();
    if !(on || MIRROR_DECALS_AT_SPEED.is_in_place()) {
        return None;
    }
    if !is_mirror_decal(title, crate::engine::order::phase()) {
        return None;
    }
    SEEN.fetch_add(1, Relaxed);
    should_skip(on, super::samplers::is_fast(), crate::script_watch::cutscene_plays()).then(|| {
        LEFT.fetch_add(1, Relaxed);
        "LEFT OUT (a mirror reflection decal at speed)"
    })
}

fn said(seen: u64, left: u64, on: bool, fast: bool, speed_mps: f32) -> String {
    let state = match (on, fast) {
        (false, _) => "held off just now",
        (true, true) => "skipping at speed",
        (true, false) => "idle (slow)",
    };
    format!(
        "mirror reflection decals at speed: {seen} mirror decal draws seen since the last line, {left} left out ({state}, {speed_mps:.1} m/s; XIAOHU_NATIVE_MIRROR_DECALS_AT_SPEED, mirror_decals_at_speed)"
    )
}

/// For the periodic log, while the part is in place.
pub(super) fn line() -> Option<String> {
    if !MIRROR_DECALS_AT_SPEED.is_in_place() {
        return None;
    }
    Some(said(
        SEEN.swap(0, Relaxed),
        LEFT.swap(0, Relaxed),
        MIRROR_DECALS_AT_SPEED.on(),
        super::samplers::is_fast(),
        super::samplers::camera_speed_mps(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIRROR_DECALS: [&str; 4] = [
        "PS_MirrorReflectionDeferredDecalTextured",
        "MS_VS_MirrorReflectionTransformDecalsD",
        "VS_MirrorReflectionTransformSkinDecalsD",
        "PS_MirrorReflectionDeferredDecalTextured_f0a15084",
    ];

    const KEPT: [&str; 7] = [
        "PS_MirrorReflectionTextured_Eight",
        "PS_MirrorReflectionDeferredTextured",
        "MS_VS_MirrorReflectionTransform",
        "VS_MirrorReflectionTransformSkin",
        "PS_VehicleLiveryOffOnlyDeferred",
        "PS_DeferredDecalTextured",
        "",
    ];

    #[test]
    fn matches_mirror_reflection_decals_in_phase_43_alone() {
        for title in MIRROR_DECALS {
            assert!(is_mirror_decal(title, Some(43)), "{title}");
            for phase in [None, Some(18), Some(25), Some(42), Some(67), Some(74)] {
                assert!(!is_mirror_decal(title, phase), "{title} in {phase:?}");
            }
        }
        for title in KEPT {
            assert!(!is_mirror_decal(title, Some(43)), "{title}");
        }
    }

    #[test]
    fn skips_only_when_on_fast_and_not_in_cutscene() {
        assert!(should_skip(true, true, false));
        assert!(!should_skip(false, true, false));
        assert!(!should_skip(true, false, false));
        assert!(!should_skip(true, true, true));
        assert!(!should_skip(false, false, false));
    }

    #[test]
    fn log_line_reports_counts_state_and_speed() {
        let active = said(42, 30, true, true, 24.6);
        assert!(active.contains("42 mirror decal draws seen") && active.contains("30 left out (skipping at speed, 24.6 m/s;"), "{active}");
        assert!(said(10, 0, true, false, 1.2).contains("idle (slow), 1.2 m/s"));
        assert!(said(10, 0, false, true, 20.0).contains("held off just now, 20.0 m/s"));
    }
}
