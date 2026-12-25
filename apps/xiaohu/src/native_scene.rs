//! Opt-in native 1:1 scene scale for 16:9 outputs up to 4K when no layer
//! upscaler is active (`XIAOHU_NATIVE_SCENE=1`, alias `VICTORY_NATIVE_SCENE`).
//!
//! On Series X retail build 1.0.2.1, the title's temporal anti-aliasing pass
//! multiplies the output size by a static `f32` scale factor (`2.0 / 3.0`) at
//! RVA `0x028F_1E7E`. With the upscaler off, that leaves the internal scene at
//! two thirds of the output (e.g. `1707x960` at `2560x1440`, `2560x1440` at
//! `3840x2160`).
//!
//! Overriding the title's render/resolve sizes via runtime detours crashes at
//! `title+0xbfb84c` because the title's own TAA2 buffers were sized for 2/3.
//! Patching `0x028F_1E7E` to `1.0` before the title runs — the same constant
//! [`crate::hooks::ultrawide_output`] already updates for native ultrawide
//! modes — lets the title allocate full-size buffers from the start and keeps
//! its temporal pass as native anti-aliasing.

use std::sync::OnceLock;

/// RVA of the title's temporal pass scene scale (`f32`) in retail build 1.0.2.1.
const TEMPORAL_SCALE_RVA: usize = 0x028F_1E7E;
/// Stock scale factor stored at [`TEMPORAL_SCALE_RVA`].
const STOCK_SCALE: f32 = 2.0 / 3.0;
/// Full-resolution scale factor written when native scene rendering is enabled.
const NATIVE_SCALE: f32 = 1.0;
/// Largest 16:9 output covered by this patch (`3840x2160`, Series X default).
const MAX_OUTPUT: (u32, u32) = (3840, 2160);

/// Whether an output size outside the title's own five
/// ([`crate::hooks::ultrawide_output`]) also has the title's own upscaler render
/// the whole of it, instead of two thirds.
///
/// The constant is that upscaler's alone (its object's slot 0x48 stores it, slot
/// 0x50 multiplies the output by it), so it counts only with the upscaler off or
/// not ready; DLSS, FSR and XeSS render at the size of `xiaohu_hle::dlss`. A
/// Series S has no room for a scene as large as its output: at 1920x1080 a
/// render target finds its heap full at the start (title+0x2219650, 0x882000
/// bytes). [`decide`] and the clamp of the render scale keep it from that; an
/// output of 1920x1200, 2560x1600 or 3440x1440 went past both.
/// `XIAOHU_SERIES_S_SCENE_GUARD=0`: the whole of it, as until 3.5.2.
pub fn whole_scene_at(series_s: bool) -> bool {
    static GUARD: OnceLock<bool> = OnceLock::new();
    whole_scene_for(series_s, || {
        *GUARD.get_or_init(|| {
            xiaohu_core::switch::asked_either(
                "XIAOHU_SERIES_S_SCENE_GUARD",
                "VICTORY_SERIES_S_SCENE_GUARD",
            )
            .unwrap_or(true)
        })
    })
}

fn whole_scene_for(series_s: bool, guard: impl FnOnce() -> bool) -> bool {
    !series_s || !guard()
}

/// Inputs evaluated at startup before any title thread runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Context {
    enabled: bool,
    retail_build: bool,
    series_x: bool,
    requested_output: Option<(u32, u32)>,
    already_ultrawide: bool,
    layer_upscaler_active: bool,
}

/// Startup decision produced by [`decide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Off,
    Patch { output: (u32, u32) },
    Skip(&'static str),
}

/// Parses `XIAOHU_NATIVE_SCENE` (alias `VICTORY_NATIVE_SCENE`; `XIAOHU_` takes
/// precedence), default off. Returns `(enabled, invalid)`.
fn parse_switch(primary: Option<&str>, alias: Option<&str>) -> (bool, Option<String>) {
    let raw = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    let Some(val) = raw else {
        return (false, None);
    };
    let lower = val.to_ascii_lowercase();
    match lower.as_str() {
        "1" | "on" | "true" | "yes" => (true, None),
        "0" | "off" | "false" | "no" => (false, None),
        _ => (false, Some(val.to_owned())),
    }
}

/// Reads and logs `XIAOHU_NATIVE_SCENE` once per process.
fn requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var("XIAOHU_NATIVE_SCENE").ok();
        let alias = std::env::var("VICTORY_NATIVE_SCENE").ok();
        let (on, invalid) = parse_switch(primary.as_deref(), alias.as_deref());
        if let Some(bad) = invalid {
            tracing::warn!(
                value = %bad,
                "XIAOHU_NATIVE_SCENE: unrecognized value (expected 0/off or 1/on), keeping default off"
            );
        } else {
            tracing::info!(
                enabled = on,
                "display: native 16:9 scene scale with upscaler off (XIAOHU_NATIVE_SCENE): {}",
                if on { "on" } else { "off" }
            );
        }
        on
    })
}

/// True for non-zero 16:9 outputs up to `3840x2160`.
fn is_supported_16_9((w, h): (u32, u32)) -> bool {
    w > 0
        && h > 0
        && w <= MAX_OUTPUT.0
        && h <= MAX_OUTPUT.1
        && u64::from(w) * 9 == u64::from(h) * 16
}

fn decide(ctx: Context) -> Decision {
    if !ctx.enabled {
        return Decision::Off;
    }
    if !ctx.retail_build {
        return Decision::Skip("unsupported title build");
    }
    if !ctx.series_x {
        return Decision::Skip("Series S keeps two thirds (full-size scene crashes at startup)");
    }
    if ctx.layer_upscaler_active {
        return Decision::Skip(
            "a layer upscaler (DLSS/FSR/XeSS) is active; use XIAOHU_UPSCALER_SCALE=native instead",
        );
    }
    if ctx.already_ultrawide {
        return Decision::Skip("native ultrawide profile already renders at full output size");
    }
    let output = ctx.requested_output.unwrap_or(MAX_OUTPUT);
    if !is_supported_16_9(output) {
        return Decision::Skip("output must be 16:9 and no larger than 3840x2160");
    }
    Decision::Patch { output }
}

/// Checks `expected` against `current` and returns the patched scale bytes.
fn rewrite_scale(current: [u8; 4]) -> Result<[u8; 4], [u8; 4]> {
    if current == STOCK_SCALE.to_le_bytes() {
        Ok(NATIVE_SCALE.to_le_bytes())
    } else {
        Err(current)
    }
}

/// Applies the opt-in native scene scale patch to the mapped retail image at
/// `base` before title threads start.
///
/// # Safety
/// `base` must point to the live mapped title image identified by `hash`, and
/// no title thread may be running yet.
pub unsafe fn apply(
    hash: &str,
    base: usize,
    series_s: bool,
    requested_output: Option<(u32, u32)>,
    already_ultrawide: bool,
) {
    let ctx = Context {
        enabled: requested(),
        retail_build: hash == crate::hooks::RETAIL_BUILD,
        series_x: !series_s,
        requested_output,
        already_ultrawide,
        layer_upscaler_active: xiaohu_hle::dlss::on(),
    };
    match decide(ctx) {
        Decision::Off => {}
        Decision::Skip(why) => {
            tracing::info!(reason = why, "display: XIAOHU_NATIVE_SCENE skipped");
            crate::outln!("resolution     native scene skipped: {why}");
        }
        Decision::Patch { output } => {
            let addr = base + TEMPORAL_SCALE_RVA;
            // SAFETY: caller guarantees `base` is the mapped retail build image.
            let current = unsafe { (addr as *const [u8; 4]).read_unaligned() };
            let Ok(replacement) = rewrite_scale(current) else {
                tracing::warn!(
                    rva = format_args!("{TEMPORAL_SCALE_RVA:#x}"),
                    actual = ?current,
                    "display: XIAOHU_NATIVE_SCENE left untouched (unexpected temporal scale bytes)"
                );
                return;
            };
            // SAFETY: verified retail build hash and exact stock 2/3 bytes before patching.
            match unsafe { xiaohu_loader::patch(addr, &STOCK_SCALE.to_le_bytes(), &replacement) } {
                Ok(()) => {
                    xiaohu_gpu::enable_native_scene_fallback();
                    tracing::info!(
                        width = output.0,
                        height = output.1,
                        rva = format_args!("{TEMPORAL_SCALE_RVA:#x}"),
                        "display: patched temporal scene scale from 2/3 to 1.0 (XIAOHU_NATIVE_SCENE=1)"
                    );
                    crate::outln!(
                        "resolution     native scene {}x{} with upscaler off (XIAOHU_NATIVE_SCENE=1)",
                        output.0,
                        output.1
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        rva = format_args!("{TEMPORAL_SCALE_RVA:#x}"),
                        error = %e,
                        "display: XIAOHU_NATIVE_SCENE patch failed; keeping two thirds"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Context, Decision, MAX_OUTPUT, NATIVE_SCALE, STOCK_SCALE, decide, is_supported_16_9,
        parse_switch, rewrite_scale, whole_scene_for,
    };

    fn base_ctx() -> Context {
        Context {
            enabled: true,
            retail_build: true,
            series_x: true,
            requested_output: Some((2560, 1440)),
            already_ultrawide: false,
            layer_upscaler_active: false,
        }
    }

    #[test]
    fn a_series_s_keeps_two_thirds_at_every_output_size() {
        // As `XIAOHU_NATIVE_SCENE` has it at the title's own sizes.
        assert!(!whole_scene_for(true, || true));
        assert!(matches!(
            decide(Context {
                series_x: false,
                ..base_ctx()
            }),
            Decision::Skip(_)
        ));
        // The switch, and a Series X, which is not asked.
        assert!(whole_scene_for(true, || false));
        assert!(whole_scene_for(false, || panic!(
            "a Series X renders the whole of it"
        )));
    }

    #[test]
    fn switch_defaults_off_and_xiaohu_wins_over_victory() {
        assert_eq!(parse_switch(None, None), (false, None));
        for on in ["1", " on ", "TRUE", "yes"] {
            assert_eq!(parse_switch(Some(on), None), (true, None), "{on:?}");
        }
        for off in ["0", " off ", "FALSE", "no"] {
            assert_eq!(parse_switch(Some(off), None), (false, None), "{off:?}");
        }
        assert_eq!(parse_switch(Some("0"), Some("1")), (false, None));
        assert_eq!(parse_switch(Some("1"), Some("0")), (true, None));
        assert_eq!(parse_switch(Some("  "), Some("1")), (true, None));
        assert_eq!(
            parse_switch(Some("native"), None),
            (false, Some("native".to_owned()))
        );
    }

    #[test]
    fn patches_every_16_9_output_up_to_4k_when_enabled_and_upscaler_off() {
        for output in [
            (3840, 2160),
            (3200, 1800),
            (2560, 1440),
            (1920, 1080),
            (1664, 936),
            (1280, 720),
        ] {
            assert!(is_supported_16_9(output), "{output:?}");
            assert_eq!(
                decide(Context {
                    requested_output: Some(output),
                    ..base_ctx()
                }),
                Decision::Patch { output },
                "{output:?}"
            );
        }
        // Unset resolution on Series X targets the stock 4K output.
        assert_eq!(
            decide(Context {
                requested_output: None,
                ..base_ctx()
            }),
            Decision::Patch { output: MAX_OUTPUT }
        );
    }

    #[test]
    fn skips_when_off_series_s_layer_upscaler_ultrawide_or_out_of_range() {
        assert_eq!(
            decide(Context {
                enabled: false,
                ..base_ctx()
            }),
            Decision::Off
        );
        assert!(matches!(
            decide(Context {
                retail_build: false,
                ..base_ctx()
            }),
            Decision::Skip(_)
        ));
        assert!(matches!(
            decide(Context {
                series_x: false,
                ..base_ctx()
            }),
            Decision::Skip(_)
        ));
        assert!(matches!(
            decide(Context {
                layer_upscaler_active: true,
                ..base_ctx()
            }),
            Decision::Skip(_)
        ));
        assert!(matches!(
            decide(Context {
                already_ultrawide: true,
                requested_output: Some((3440, 1440)),
                ..base_ctx()
            }),
            Decision::Skip(_)
        ));
        for unsupported in [
            (5120, 2880),
            (7680, 4320),
            (3440, 1440),
            (1920, 1200),
            (0, 0),
        ] {
            assert!(!is_supported_16_9(unsupported), "{unsupported:?}");
            assert!(
                matches!(
                    decide(Context {
                        requested_output: Some(unsupported),
                        ..base_ctx()
                    }),
                    Decision::Skip(_)
                ),
                "{unsupported:?}"
            );
        }
    }

    #[test]
    fn rewrite_requires_exact_stock_two_thirds_bytes() {
        assert_eq!(
            rewrite_scale(STOCK_SCALE.to_le_bytes()),
            Ok(NATIVE_SCALE.to_le_bytes())
        );
        assert!(rewrite_scale(NATIVE_SCALE.to_le_bytes()).is_err());
        assert!(rewrite_scale([0; 4]).is_err());
    }
}
