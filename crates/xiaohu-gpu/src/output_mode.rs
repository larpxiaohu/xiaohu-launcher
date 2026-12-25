//! The output mode and the sizes of the display planes composited into it
//! are independent. In particular a 1080p scene can carry a 4K UI plane.
use std::sync::OnceLock;

type Size = (u32, u32);
static SELECTED: OnceLock<Size> = OnceLock::new();
static MAX_IMPLICIT: OnceLock<Size> = OnceLock::new();

/// The output sizes the title's resolution setting offers (its choices,
/// `XIAOHU_RESOLUTION`'s and the menu row's), set once at launch by the
/// settings: what a message may tell a player to pick.
static OFFERED: OnceLock<Vec<Size>> = OnceLock::new();

/// Sets the sizes the resolution setting takes (once; later calls change
/// nothing).
pub fn set_output_sizes(sizes: &[(u32, u32)]) {
    let _ = OFFERED.set(sizes.to_vec());
}

/// The sizes the resolution setting takes; empty until the settings set
/// them.
pub(crate) fn output_sizes() -> &'static [Size] {
    OFFERED.get().map_or(&[], Vec::as_slice)
}

/// Set at launch only; the title's resolution setting requires a restart.
pub fn set_present_size(width: u32, height: u32) {
    if width != 0 && height != 0 {
        let _ = SELECTED.set((width, height));
    }
}

/// Caps implicit swapchain sizing (used when no explicit resolution was requested)
/// so a high-res UI overlay plane does not inflate a default Series S swapchain to 4K.
pub fn set_default_present_cap(width: u32, height: u32) {
    if width != 0 && height != 0 {
        let _ = MAX_IMPLICIT.set((width, height));
    }
}

/// Whether the display is exactly the selected size even where a plane of
/// the title's is larger: with a native ultrawide mode (the title presents
/// that size itself), or on request (`XIAOHU_EXACT_OUTPUT=1` /
/// `VICTORY_EXACT_OUTPUT=1`). Otherwise a selected size smaller than the
/// title's largest plane leaves the display at that plane's size, as it was
/// before the size could be selected: the interface plane (4K) is then shown
/// with all its pixels instead of scaled down into a 1080p display.
fn exact() -> bool {
    static EXACT: OnceLock<bool> = OnceLock::new();
    *EXACT.get_or_init(|| {
        let asked = ["XIAOHU_EXACT_OUTPUT", "VICTORY_EXACT_OUTPUT"]
            .into_iter()
            .any(|k| std::env::var(k).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true")));
        let native = xiaohu_core::NATIVE_OUTPUT.get().is_some();
        tracing::info!(
            asked,
            native,
            "display: a selected size smaller than the title's largest plane is kept exactly only on request \
             (XIAOHU_EXACT_OUTPUT=1) or in a native ultrawide mode"
        );
        asked || native
    })
}

/// Whether a display that would be larger than the monitor is brought inside
/// it (`XIAOHU_FIT_MONITOR=0` / `VICTORY_FIT_MONITOR=0`: the planes' size as
/// before). A window buffer larger than the monitor is presented without
/// "tearing allowed" (`crate::host`: some screens lose the signal otherwise),
/// and without it variable refresh (G-Sync, FreeSync) does not engage in a
/// window: on a 3440x1440 screen the 4K interface plane made every frame
/// wait for a fixed refresh, and frames came unevenly (about 11 and 55 ms in
/// turn at 30 a second).
fn fit_monitor() -> bool {
    static FIT: OnceLock<bool> = OnceLock::new();
    *FIT.get_or_init(|| {
        !["XIAOHU_FIT_MONITOR", "VICTORY_FIT_MONITOR"]
            .into_iter()
            .any(|k| std::env::var(k).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false")))
    })
}

/// The size in pixels of the monitor the title's window is on, the primary one before there is a
/// window; `None` where it is not known.
pub fn screen_pixels() -> Option<(u32, u32)> {
    crate::host::monitor_pixels()
}

pub(crate) fn for_planes(scene: Size, overlays: impl Iterator<Item = Size>) -> Size {
    let selected = SELECTED.get().copied();
    let monitor = if fit_monitor() { crate::host::monitor_pixels() } else { None };
    let size = resolve(selected, MAX_IMPLICIT.get().copied(), monitor, scene, overlays, selected.is_some() && exact());
    if let (Some(s), Some(m)) = (selected, monitor)
        && size != s
        && (size.0 == m.0 || size.1 == m.1)
    {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                width = size.0,
                height = size.1,
                monitor_width = m.0,
                monitor_height = m.1,
                "display: the title's largest plane is larger than the monitor; the display is the largest of its shape \
                 the monitor holds, so presents keep tearing allowed and variable refresh works (XIAOHU_FIT_MONITOR=0: the \
                 plane's size)"
            );
        });
    }
    size
}

/// `planes` brought inside `monitor` with its shape kept (even numbers), never
/// below `floor` (the selected size); `planes` itself where the monitor holds
/// it or is not known.
fn fit((w, h): Size, monitor: Option<Size>, floor: Size) -> Size {
    let Some((mw, mh)) = monitor else {
        return (w, h);
    };
    if mw == 0 || mh == 0 || w == 0 || h == 0 || (w <= mw && h <= mh) {
        return (w, h);
    }
    let (fw, fh) = if u64::from(mw) * u64::from(h) <= u64::from(mh) * u64::from(w) {
        // The width binds.
        (mw, (u64::from(mw) * u64::from(h) / u64::from(w)) as u32)
    } else {
        ((u64::from(mh) * u64::from(w) / u64::from(h)) as u32, mh)
    };
    let (fw, fh) = (fw & !1, fh & !1);
    if fw < floor.0 || fh < floor.1 { floor } else { (fw, fh) }
}

fn resolve(
    selected: Option<Size>,
    cap: Option<Size>,
    monitor: Option<Size>,
    scene: Size,
    overlays: impl Iterator<Item = Size>,
    exact: bool,
) -> Size {
    let (w, h) = overlays.fold(scene, |(w, h), (x, y)| (w.max(x), h.max(y)));
    match selected {
        // The selected size, where it is asked for exactly or holds every plane.
        Some(s) if exact || (s.0 >= w && s.1 >= h) => s,
        // A selected size smaller than a plane: the planes' size, as before,
        // brought inside the monitor where it is larger than that.
        Some(s) => fit((w, h), monitor, s),
        None => match cap {
            Some((cw, ch)) => (w.min(cw), h.min(ch)),
            None => (w, h),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plane_larger_than_the_monitor_is_shown_at_the_largest_size_of_its_shape_the_monitor_holds() {
        let hd = (1920, 1080);
        let uhd = (3840, 2160);
        // An ultrawide 1440p monitor: 16:9 at its full height.
        assert_eq!(resolve(Some(hd), None, Some((3440, 1440)), hd, [uhd].into_iter(), false), (2560, 1440));
        // A 1440p and a 1080p monitor: their own size (never below the selected one).
        assert_eq!(resolve(Some(hd), None, Some((2560, 1440)), hd, [uhd].into_iter(), false), (2560, 1440));
        assert_eq!(resolve(Some(hd), None, Some((1920, 1080)), hd, [uhd].into_iter(), false), hd);
        assert_eq!(resolve(Some(hd), None, Some((1366, 768)), hd, [uhd].into_iter(), false), hd);
        // A 4K monitor, a larger one, and an unknown one: the plane's size as before.
        assert_eq!(resolve(Some(hd), None, Some(uhd), hd, [uhd].into_iter(), false), uhd);
        assert_eq!(resolve(Some(hd), None, Some((5120, 2880)), hd, [uhd].into_iter(), false), uhd);
        assert_eq!(resolve(Some(hd), None, None, hd, [uhd].into_iter(), false), uhd);
        // A portrait monitor: the width binds.
        assert_eq!(resolve(Some((1280, 720)), None, Some((1440, 2560)), (1280, 720), [uhd].into_iter(), false), (1440, 810));
        // An exact output and a selected size that holds every plane are untouched.
        assert_eq!(resolve(Some(hd), None, Some((3440, 1440)), hd, [uhd].into_iter(), true), hd);
        assert_eq!(resolve(Some(uhd), None, Some((3440, 1440)), hd, [uhd].into_iter(), false), uhd);
    }

    #[test]
    fn menus_gameplay_and_hud_toggles_do_not_resize_an_exact_output() {
        let hd = (1920, 1080);
        let uhd = (3840, 2160);
        for output in [hd, (2560, 1440), (3840, 1200), uhd] {
            for (scene, planes) in [(uhd, &[][..]), (hd, &[uhd][..]), (hd, &[][..]), (output, &[uhd][..])] {
                assert_eq!(resolve(Some(output), None, None, scene, planes.iter().copied(), true), output);
            }
        }
    }

    #[test]
    fn a_selected_size_smaller_than_a_plane_leaves_the_display_at_the_planes_size_unless_exact() {
        let hd = (1920, 1080);
        let uhd = (3840, 2160);
        // The small-console default of the launcher: a 1080p scene under the 4K interface.
        assert_eq!(resolve(Some(hd), None, None, hd, [uhd].into_iter(), false), uhd);
        assert_eq!(resolve(Some(hd), None, None, hd, [uhd].into_iter(), true), hd);
        // A selected size that holds every plane is kept either way.
        assert_eq!(resolve(Some(uhd), None, None, hd, [uhd].into_iter(), false), uhd);
        assert_eq!(resolve(Some((2560, 1440)), None, None, hd, [].into_iter(), false), (2560, 1440));
    }

    #[test]
    fn without_a_mode_the_title_still_sizes_the_display_with_all_its_planes() {
        assert_eq!(resolve(None, None, None, (1280, 720), [].into_iter(), false), (1280, 720));
        assert_eq!(resolve(None, None, None, (1920, 1080), [(3840, 2160)].into_iter(), false), (3840, 2160));
        assert_eq!(resolve(None, None, None, (1920, 1200), [(2560, 1080)].into_iter(), false), (2560, 1200));
    }

    #[test]
    fn series_s_default_cap_prevents_4k_ui_overlay_from_inflating_swapchain_but_preserves_explicit_mode() {
        let cap = Some((1920, 1080));
        assert_eq!(resolve(None, cap, None, (1920, 1080), [(3840, 2160)].into_iter(), false), (1920, 1080));
        assert_eq!(resolve(None, cap, None, (1280, 720), [].into_iter(), false), (1280, 720));
        assert_eq!(resolve(Some((2560, 1440)), cap, None, (2560, 1440), [(3840, 2160)].into_iter(), true), (2560, 1440));
    }
}
