//! Caps volumetric raymarch quality at native/high drawn resolutions (`XIAOHU_NATIVE_PC_FOG_NATIVE_CAP=1`, off by itself).
//!
//! **Why.** The title sizes its volumetric picture (`3/8`), raymarch (`3/16`), and froxel grid (`ceil(W/16) x ceil(H/16) x 68`) directly from the drawn
//! resolution (`volumetrics_raymarch_resolution_unclamped` `+0x5e8` is already `off` on console). Moving from DLSS Quality (`1707x960`, `1.64M` drawn px)
//! to native `2560x1440` (`3.69M` drawn px) grows the fog froxel and raymarch pixel counts by `2.25x` (`scene, water | cs | volumetrics/sky`: `0.580 ms`
//! -> `0.994 ms`, `+0.414 ms/f`).
//!
//! **What this does.** Where the player chose nothing for `volumetrics_raymarch_quality` (`+0x5e4`, `When::Reset`, Series X default `2 = high`) and did not
//! write `= own`, caps it from `high (2)` to `medium (1)` only when effective drawn pixels exceed `1,800,000` (strictly above DLSS Quality `1707x960`).
//! Because the title's own matched depth classification and bilateral reconstruction (`CS_Gather_Classified_*` -> `CS_ReconstructRaymarchClassifiedNoAlpha`)
//! stays resolution-matched, light beams and smoke avoid mismatched-resolution edges. DLSS Quality `1707x960` and below are untouched, and `optimised=1`'s
//! `low (0)` or any player choice always wins.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use crate::engine::parts::FOG_NATIVE_CAP;

/// Engine setting key in `xiaohu_native_game::settings::SETTINGS` (`+0x5e4`, `Kind::I32`, `When::Reset`).
pub(super) const KEY: &str = "volumetrics_raymarch_quality";

/// Drawn-pixel ceiling above which native/high drawn resolutions cap raymarch quality from `high (2)` to `medium (1)`.
/// Strictly above DLSS Quality at 1440p (`1707 * 960 = 1,638,720`); triggers at native 1440p (`3,686,400`), 3440x1440, and 4K Quality/DLAA.
const MAX_DRAWN_PIXELS: u64 = 1_800_000;

/// Medium volumetric raymarch quality (`0 = low`, `1 = medium`, `2 = high`).
const CAP_VALUE: f64 = 1.0;

/// Telemetry for [`line`]: `[applied_count, last_drawn_w, last_drawn_h]`.
static STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Registers [`FOG_NATIVE_CAP`] at startup when requested.
pub(super) fn install() {
    if FOG_NATIVE_CAP.wanted() {
        FOG_NATIVE_CAP.is_there("holds volumetrics_raymarch_quality at medium above 1707x960 drawn pixels so native fog march stays closer to DLSS Quality cost");
    }
}

/// Whether the cap is active right now.
pub(super) fn enabled() -> bool {
    FOG_NATIVE_CAP.is_in_place() && FOG_NATIVE_CAP.works()
}

/// Effective drawn `(width, height)` for output size `(out_w, out_h)` and render scale `scale`.
pub(super) fn drawn_size((out_w, out_h): (u32, u32), scale: f64) -> (u32, u32) {
    let s = if scale.is_finite() { scale.clamp(0.2, 1.5) } else { 1.0 };
    (((f64::from(out_w) * s).round().max(0.0)) as u32, ((f64::from(out_h) * s).round().max(0.0)) as u32)
}

/// Effective drawn pixel count for output size `(out_w, out_h)` and render scale `scale`.
pub(super) fn drawn_pixels(output: (u32, u32), scale: f64) -> u64 {
    let (w, h) = drawn_size(output, scale);
    u64::from(w) * u64::from(h)
}

/// Pure cap decision for `key`, given player choice `chosen`, `alone` (`= own`), title default `own`, settled `output`, effective render `scale`, and `on`.
pub(super) fn held_with(
    key: &str,
    chosen: Option<f64>,
    alone: bool,
    own: f64,
    output: Option<(u32, u32)>,
    scale: f64,
    on: bool,
) -> Option<f64> {
    if !on || key != KEY || chosen.is_some() || alone || own <= CAP_VALUE {
        return None;
    }
    let size = output?;
    (drawn_pixels(size, scale) > MAX_DRAWN_PIXELS).then_some(CAP_VALUE)
}

/// Expected engine value for drift checks and F1 display (no logging).
pub(super) fn expected(key: &str, chosen: Option<f64>, alone: bool, own: f64, output: Option<(u32, u32)>, scale: f64) -> Option<f64> {
    held_with(key, chosen, alone, own, output, scale, enabled())
}

/// Value to write into the engine's settings block, logging once when the cap lowers `high` to `medium`.
pub(super) fn for_engine(key: &str, chosen: Option<f64>, alone: bool, own: f64, output: Option<(u32, u32)>, scale: f64) -> Option<f64> {
    let res = expected(key, chosen, alone, own, output, scale);
    if res.is_some()
        && let Some(size) = output
    {
        let (dw, dh) = drawn_size(size, scale);
        STATS[0].fetch_add(1, Relaxed);
        STATS[1].store(u64::from(dw), Relaxed);
        STATS[2].store(u64::from(dh), Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                "settings: {KEY} is held at medium (from {own}) for drawn {dw}x{dh} (output {}x{}; XIAOHU_NATIVE_PC_FOG_NATIVE_CAP=0 leaves it alone)",
                size.0,
                size.1
            );
        }
    }
    res
}

/// Periodic status line for the renderer report.
pub(crate) fn line() -> Option<String> {
    format_line(FOG_NATIVE_CAP.is_in_place(), STATS[0].load(Relaxed), STATS[1].load(Relaxed), STATS[2].load(Relaxed))
}

fn format_line(in_place: bool, applied: u64, dw: u64, dh: u64) -> Option<String> {
    if !in_place || applied == 0 {
        return None;
    }
    Some(format!(
        "fog march at native size: {KEY} held at medium for drawn {dw}x{dh} ({applied} applied; XIAOHU_NATIVE_PC_FOG_NATIVE_CAP)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xiaohu_native_game::settings::{Kind, SETTINGS, Target, When};

    #[test]
    fn key_matches_verified_settings_offset_and_reset_timing() {
        let def = SETTINGS.iter().find(|d| d.key == KEY).expect("volumetrics_raymarch_quality missing");
        assert_eq!(def.target, Target::Field { at: 0x5e4, kind: Kind::I32 });
        assert!(matches!(def.when, When::Reset));
    }

    #[test]
    fn caps_only_above_dlss_quality_1440p_and_respects_player_and_own() {
        let q = 2.0 / 3.0;
        // 1488x832, 1080p Quality, and 1440p DLSS Quality (1707x960) stay untouched at high (2.0).
        for (size, scale) in [((2560, 1440), 0.58), ((2560, 1440), q), ((1920, 1080), q), ((1280, 720), 1.0)] {
            assert_eq!(held_with(KEY, None, false, 2.0, Some(size), scale, true), None, "{size:?} @ {scale}");
        }
        // Native 1440p (2560x1440), ultrawide 3440x1440, 4K Quality (2560x1440 drawn), and 4K DLAA cap high -> medium (1.0).
        for (size, scale) in [((2560, 1440), 1.0), ((3440, 1440), 1.0), ((3840, 2160), q), ((3840, 2160), 1.0)] {
            assert_eq!(held_with(KEY, None, false, 2.0, Some(size), scale, true), Some(1.0), "{size:?} @ {scale}");
        }
        // Off, player choice, `= own`, lower title default, other keys, or unknown output leave it alone.
        assert_eq!(held_with(KEY, None, false, 2.0, Some((2560, 1440)), 1.0, false), None);
        assert_eq!(held_with(KEY, Some(2.0), false, 2.0, Some((2560, 1440)), 1.0, true), None);
        assert_eq!(held_with(KEY, Some(0.0), false, 2.0, Some((2560, 1440)), 1.0, true), None);
        assert_eq!(held_with(KEY, None, true, 2.0, Some((2560, 1440)), 1.0, true), None);
        assert_eq!(held_with(KEY, None, false, 1.0, Some((2560, 1440)), 1.0, true), None);
        assert_eq!(held_with(KEY, None, false, 0.0, Some((2560, 1440)), 1.0, true), None);
        assert_eq!(held_with("volumetrics_lighting_quality", None, false, 2.0, Some((2560, 1440)), 1.0, true), None);
        assert_eq!(held_with(KEY, None, false, 2.0, None, 1.0, true), None);
    }

    #[test]
    fn line_reports_only_when_in_place_and_applied() {
        assert_eq!(format_line(false, 1, 2560, 1440), None);
        assert_eq!(format_line(true, 0, 2560, 1440), None);
        let s = format_line(true, 2, 2560, 1440).unwrap();
        assert!(s.contains("2560x1440") && s.contains("2 applied") && s.contains("XIAOHU_NATIVE_PC_FOG_NATIVE_CAP"), "{s}");
    }
}
