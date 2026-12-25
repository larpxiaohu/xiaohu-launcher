//! HDR10 presentation (`VICTORY_HDR=1` / `XIAOHU_HDR=1`): queries the host
//! display's HDR luminance via `IDXGIOutput6::GetDesc1` for
//! `XDisplayTryEnableHdrMode` and configures the swap chain color space
//! (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
//!
//! Includes multi-adapter display discovery so hybrid laptops and desktops
//! whose monitor is attached to an iGPU still detect HDR10 displays.
//! Ported from Darner contributors (`host/hdr.rs`, GPL-3.0-or-later).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_OUTPUT_DESC1, IDXGIFactory1, IDXGIOutput, IDXGIOutput6,
    IDXGISwapChain3,
};
use windows::core::Interface;

// Only one title presenter is active. A winding-down or unconfigured chain
// gets DXGI_COLOR_SPACE_CUSTOM instead of the next presenter's setting.
static MOD_COLOR: std::sync::RwLock<(usize, u32)> = std::sync::RwLock::new((0, u32::MAX));
pub(crate) fn mod_color_space(chain: usize) -> u32 {
    let (active, color) = *MOD_COLOR.read().unwrap();
    if active == chain { color } else { u32::MAX }
}

static HDR_ACTIVE: AtomicBool = AtomicBool::new(false);

/// The value of the first of `XIAOHU_<name>`, `VICTORY_<name>`,
/// `DARNER_<name>` that is set and not blank: the `XIAOHU_` name (the one
/// the F1 menu and the launcher write) decides, so an `XIAOHU_HDR=0` saved
/// from the menu turns HDR off even with an older `VICTORY_HDR=1` around.
fn first_set(name: &str) -> Option<String> {
    first_set_in(name, |k| std::env::var(k).ok())
}

fn first_set_in(name: &str, get: impl Fn(&str) -> Option<String>) -> Option<String> {
    ["XIAOHU_", "VICTORY_", "DARNER_"]
        .iter()
        .find_map(|prefix| get(&format!("{prefix}{name}")).filter(|v| !v.trim().is_empty()))
}

/// Whether HDR10 output was opted in via `XIAOHU_HDR` (or `VICTORY_HDR`,
/// `DARNER_HDR`; the first set of the three decides, [`first_set`]).
/// Accepts the shared switch on-words (`xiaohu_core::switch::explicit_on`: `1`,
/// `on`, `true`, `yes`, any case, surrounding spaces left out).
pub fn hdr_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        first_set("HDR").is_some_and(|v| xiaohu_core::switch::explicit_on(Some(v.as_ref())))
    })
}

/// Whether the swap chain is currently presenting in HDR10 (PQ / BT.2020).
pub fn hdr_active() -> bool {
    HDR_ACTIVE.load(Ordering::Relaxed)
}

/// SDR UI paper white brightness in nits on an HDR10 output
/// (`XIAOHU_HDR_PAPER_WHITE` / `VICTORY_HDR_PAPER_WHITE`, 80..=500, default 150).
pub fn paper_white() -> f32 {
    static NITS: OnceLock<f32> = OnceLock::new();
    *NITS.get_or_init(|| paper_white_of(first_set("HDR_PAPER_WHITE").as_deref()))
}

fn paper_white_of(value: Option<&str>) -> f32 {
    value
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(150.0)
        .clamp(80.0, 500.0)
}

/// A peak brightness asked for (`XIAOHU_HDR_MAX_NITS`), 200..=10000 nits;
/// `None` (the display's own) for unset, `auto` or not a number.
fn max_nits_of(value: Option<&str>) -> Option<f32> {
    value
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map(|n| n.clamp(200.0, 10_000.0))
}

/// What Windows says of the display the game shows on.
#[derive(Clone, Copy)]
struct Display {
    hdr: bool,
    color_space: i32,
    min: f32,
    max: f32,
    max_full: f32,
}

/// An answer of [`display`] and what it holds for.
struct Asked {
    /// The `HMONITOR` the window was on, as a number.
    monitor: isize,
    /// When it was last looked at whether the answer still holds.
    looked: Instant,
    /// The factory the displays were listed with (`None`: none was made).
    factory: Option<Factory>,
    display: Option<Display>,
}

/// A factory kept to ask whether its displays are still those of the system.
struct Factory(IDXGIFactory1);
// SAFETY: DXGI's factories may be used from any thread.
unsafe impl Send for Factory {}

/// How often it is asked at most whether an answer still holds.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// Whether an answer still holds for a window on `monitor`: `same_monitor`, and
/// either it was looked at less than [`LOOK_EVERY`] ago or nothing has changed
/// at the system's displays since (`current`, asked only then).
fn still_holds(same_monitor: bool, age: Duration, current: impl FnOnce() -> bool) -> bool {
    same_monitor && (age < LOOK_EVERY || current())
}

/// The display the game shows on now. The displays are listed again when the
/// window is on another monitor, or when Windows says that the list is out of
/// date: a screen came or went, or HDR was turned on or off.
fn display() -> Option<Display> {
    static ASKED: Mutex<Option<Asked>> = Mutex::new(None);
    let monitor = crate::host::shown_monitor();
    let now = Instant::now();
    if let Some(asked) = ASKED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let age = now.saturating_duration_since(asked.looked);
        let holds = still_holds(asked.monitor == monitor, age, || {
            // SAFETY: a plain question to a live factory.
            asked.factory.as_ref().is_some_and(|f| unsafe { f.0.IsCurrent() }.as_bool())
        });
        if holds {
            if age >= LOOK_EVERY {
                asked.looked = now;
            }
            return asked.display;
        }
    }
    // Not under the lock: this takes some milliseconds.
    let listed = output_desc(monitor);
    let display = listed.as_ref().and_then(|(_, desc)| *desc).map(|d| Display {
        hdr: d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        color_space: d.ColorSpace.0,
        min: d.MinLuminance,
        max: d.MaxLuminance,
        max_full: d.MaxFullFrameLuminance,
    });
    let factory = listed.map(|(factory, _)| Factory(factory));
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Asked { monitor, looked: now, factory, display });
    display
}

/// Whether Windows HDR is on for the display the game shows on now
/// (`Some(false)`: SDR mode, so `XIAOHU_HDR=1` would present SDR; `None`: no
/// display could be asked). For the F1 menu's "unavailable" note, whether or
/// not HDR was asked for.
pub fn windows_hdr_on() -> Option<bool> {
    display().map(|d| d.hdr)
}

/// Whether HDR was asked for at the start and the title was told that there is
/// none: it draws SDR for the rest of the run.
pub fn asked_and_not_there() -> bool {
    hdr_enabled() && matches!(TOLD.get(), Some(None))
}

/// Whether HDR was asked for at the start and the title was told that there is
/// none, while Windows has it on now: the next start would show it.
pub fn waits_for_a_start() -> bool {
    waits_for_a_start_with(hdr_enabled(), TOLD.get().copied(), windows_hdr_on)
}

fn waits_for_a_start_with(
    asked: bool,
    told: Option<Option<[f32; 3]>>,
    windows_on: impl FnOnce() -> Option<bool>,
) -> bool {
    asked && told == Some(None) && windows_on() == Some(true)
}

fn desc1(output: &IDXGIOutput) -> Option<DXGI_OUTPUT_DESC1> {
    // SAFETY: plain query on a live DXGI output.
    unsafe { output.cast::<IDXGIOutput6>().ok()?.GetDesc1().ok() }
}

/// One display of the system, as far as [`pick_output`] looks at it.
#[derive(Clone, Copy)]
struct Shown {
    /// Its `HMONITOR` as a number.
    monitor: isize,
    hdr: bool,
    /// It hangs on the card we draw with.
    own: bool,
}

/// The display the game shows on: the one its window is on (`window`, an `HMONITOR` as a
/// number, 0 if not known). Without a match, as when Windows has just made its displays
/// anew: the first of our card, else the first in HDR10, else the first.
fn pick_output(all: &[Shown], window: isize) -> Option<usize> {
    all.iter()
        .position(|d| window != 0 && d.monitor == window)
        .or_else(|| all.iter().position(|d| d.own))
        .or_else(|| all.iter().position(|d| d.hdr))
        .or((!all.is_empty()).then_some(0))
}

/// `DXGI_OUTPUT_DESC1` of the display the game shows on ([`pick_output`]), whichever
/// adapter it hangs on: with two monitors the first one may be in HDR and the game's
/// not, and a laptop's own screen often hangs on the processor's graphics. With the
/// factory that listed them. `window`: the monitor of the game's window.
fn output_desc(window: isize) -> Option<(IDXGIFactory1, Option<DXGI_OUTPUT_DESC1>)> {
    // SAFETY: DXGI calls on interfaces we own.
    unsafe {
        let own = crate::dxgi::hardware_adapter_with_luid().map(|(_, _, _, luid)| luid);
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut all = Vec::new();
        for a in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(a) else {
                break;
            };
            let ours = own.is_some() && adapter.GetDesc1().ok().map(|d| d.AdapterLuid) == own;
            for o in 0.. {
                let Ok(output) = adapter.EnumOutputs(o) else {
                    break;
                };
                if let Some(d) = desc1(&output) {
                    let shown = Shown {
                        monitor: d.Monitor.0 as isize,
                        hdr: d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
                        own: ours,
                    };
                    all.push((shown, d));
                }
            }
        }
        let displays: Vec<Shown> = all.iter().map(|(shown, _)| *shown).collect();
        let Some(picked) = pick_output(&displays, window) else {
            return Some((factory, None));
        };
        tracing::info!(
            displays = displays.len(),
            in_hdr = displays.iter().filter(|d| d.hdr).count(),
            picked,
            hdr = displays[picked].hdr,
            on_our_card = displays[picked].own,
            the_windows = window != 0 && displays[picked].monitor == window,
            "HDR: the display asked for its light"
        );
        Some((factory, Some(all[picked].1)))
    }
}

/// What the title was told ([`display_info`]); empty before it is asked for.
static TOLD: OnceLock<Option<[f32; 3]>> = OnceLock::new();

/// Host display HDR luminance `[min, max, max_full_frame]` in nits when
/// `VICTORY_HDR=1` / `XIAOHU_HDR=1` and a Windows display is in HDR mode.
///
/// Read once, on purpose: the title makes its pictures in what it was told, for
/// the rest of the run, and the swap chain has to name that and not what the
/// display is in at the moment. HDR10 pictures (PQ) on a display that has gone
/// to SDR are converted by Windows as long as the chain says that they are
/// HDR10; called SDR they would be shown pale and grey.
pub fn display_info() -> Option<[f32; 3]> {
    *TOLD.get_or_init(|| {
        if !hdr_enabled() {
            return None;
        }
        let Some(d) = display() else {
            tracing::warn!("HDR: could not query DXGI output; falling back to SDR");
            return None;
        };
        tracing::info!(
            color_space = d.color_space,
            min_nits = d.min,
            max_nits = d.max,
            max_full_nits = d.max_full,
            "HDR display output queried via DXGI"
        );
        if !d.hdr {
            tracing::warn!(
                color_space = d.color_space,
                "HDR: Windows display is not in HDR mode; falling back to SDR"
            );
            return None;
        }
        let override_max = max_nits_of(first_set("HDR_MAX_NITS").as_deref());
        let min = if d.min > 0.0 && d.min.is_finite() { d.min } else { 0.001 };
        let mut max = if d.max > 100.0 && d.max.is_finite() { d.max } else { 1000.0 };
        let mut max_full = if d.max_full > 100.0 && d.max_full.is_finite() { d.max_full } else { max };
        if let Some(m) = override_max {
            max = m;
            max_full = max_full.min(m);
        }
        Some([min, max, max_full])
    })
}

/// Configures the swap chain color space for HDR10 when `VICTORY_HDR=1` / `XIAOHU_HDR=1`
/// is active and the back buffer is 10-bit (`DXGI_FORMAT_R10G10B10A2_UNORM`).
pub(crate) fn apply_swap_chain(swap_chain: &IDXGISwapChain3, format: DXGI_FORMAT) {
    let want_hdr = display_info().is_some() && format == DXGI_FORMAT_R10G10B10A2_UNORM;
    let cs = if want_hdr {
        DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
    } else {
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
    };
    let ok = unsafe { swap_chain.SetColorSpace1(cs) }.is_ok();
    if *xiaohu_core::mod_api::ENABLED {
        *MOD_COLOR.write().unwrap() = (swap_chain.as_raw() as usize, if ok { cs.0 as u32 } else { u32::MAX });
    }
    HDR_ACTIVE.store(want_hdr && ok, Ordering::Relaxed);
    if want_hdr {
        if ok {
            tracing::info!("swap chain: HDR10 (DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) active");
        } else {
            tracing::warn!("swap chain: SetColorSpace1(HDR10) failed; presenting SDR");
        }
    }
}

/// The display has changed or the PC woke up: a swap chain whose colours could
/// not be named as the title makes them (HDR10 pictures, refused by Windows as
/// the chain was made) is named again. Else nothing: a chain keeps its colour
/// space over such changes.
pub(crate) fn display_changed(swap_chain: &IDXGISwapChain3, format: DXGI_FORMAT) {
    if names_again(TOLD.get().is_some_and(Option::is_some), format, hdr_active()) {
        crate::dlssfg::between_presents(|| apply_swap_chain(swap_chain, format));
    }
}

fn names_again(told_hdr: bool, format: DXGI_FORMAT, active: bool) -> bool {
    told_hdr && format == DXGI_FORMAT_R10G10B10A2_UNORM && !active
}

#[cfg(test)]
mod tests {
    use super::{
        LOOK_EVERY, Shown, first_set_in, max_nits_of, names_again, paper_white_of, pick_output, still_holds,
        waits_for_a_start_with,
    };
    use std::time::Duration;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM};

    #[test]
    fn a_displays_answer_holds_until_the_monitor_or_the_list_changes() {
        let soon = LOOK_EVERY / 2;
        assert!(still_holds(true, soon, || panic!("asked at most once a second")));
        assert!(still_holds(true, LOOK_EVERY, || true));
        assert!(!still_holds(true, LOOK_EVERY, || false), "HDR was turned on or off");
        assert!(!still_holds(false, Duration::ZERO, || panic!("another monitor is asked at once")));
    }

    #[test]
    fn a_start_is_waited_for_only_where_it_would_bring_hdr() {
        let hdr = Some([0.1, 1000.0, 400.0]);
        assert!(waits_for_a_start_with(true, Some(None), || Some(true)));
        assert!(!waits_for_a_start_with(true, Some(None), || Some(false)), "still off in Windows");
        assert!(!waits_for_a_start_with(true, Some(hdr), || panic!("the title has it")));
        assert!(!waits_for_a_start_with(false, Some(None), || panic!("nobody asked for it")));
        assert!(!waits_for_a_start_with(true, None, || panic!("the title has not been told yet")));
    }

    /// The chain follows what the title was told, never the display: one of SDR pictures is
    /// not called HDR10 because the display went there, and the other way round.
    #[test]
    fn only_hdr10_pictures_without_their_name_are_named_again() {
        let ten = DXGI_FORMAT_R10G10B10A2_UNORM;
        assert!(names_again(true, ten, false));
        assert!(!names_again(true, ten, true));
        assert!(!names_again(false, ten, false));
        assert!(!names_again(true, DXGI_FORMAT_R8G8B8A8_UNORM, false));
    }

    #[test]
    fn the_xiaohu_name_decides_over_older_aliases() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| (*v).to_owned())
        };
        // The menu's Off beats an older VICTORY_HDR=1.
        let got = first_set_in("HDR", env(&[("XIAOHU_HDR", "0"), ("VICTORY_HDR", "1")]));
        assert_eq!(got.as_deref(), Some("0"));
        // A blank XIAOHU_ value is as unset: the alias counts.
        let got = first_set_in("HDR", env(&[("XIAOHU_HDR", " "), ("VICTORY_HDR", "1")]));
        assert_eq!(got.as_deref(), Some("1"));
        let got = first_set_in("HDR_MAX_NITS", env(&[("DARNER_HDR_MAX_NITS", "600")]));
        assert_eq!(got.as_deref(), Some("600"));
        assert_eq!(first_set_in("HDR", env(&[])), None);
    }

    #[test]
    fn brightness_values_parse_and_clamp() {
        assert_eq!(paper_white_of(None), 150.0);
        assert_eq!(paper_white_of(Some("200")), 200.0);
        assert_eq!(paper_white_of(Some(" 40 ")), 80.0);
        assert_eq!(paper_white_of(Some("9000")), 500.0);
        assert_eq!(paper_white_of(Some("bright")), 150.0);
        assert_eq!(max_nits_of(None), None);
        assert_eq!(max_nits_of(Some("auto")), None);
        assert_eq!(max_nits_of(Some("1000")), Some(1000.0));
        assert_eq!(max_nits_of(Some("50")), Some(200.0));
        assert_eq!(max_nits_of(Some("20000")), Some(10_000.0));
    }

    #[test]
    fn hdr_is_asked_for_by_1_or_a_switch_on_word() {
        // Through the shared switch reader `hdr_enabled` uses.
        let asked_on = |v: &str| xiaohu_core::switch::explicit_on(Some(v.as_ref()));
        // `set XIAOHU_HDR=1 && victory.exe ...` in cmd leaves `1 `.
        for v in [
            "1", "1 ", " 1", "\t1\r\n", "on", "ON", " on ", "true", "TRUE", " true ", "yes", "YES",
        ] {
            assert!(asked_on(v), "{v:?} asks for HDR");
        }
        for v in [
            "", "0", " 0 ", "10", "2", "off", "OFF", "false", "no", "garbage",
        ] {
            assert!(!asked_on(v), "{v:?} does not");
        }
    }

    #[test]
    fn the_display_asked_is_the_one_the_window_is_on() {
        let d = |monitor, hdr, own| Shown { monitor, hdr, own };
        // Two monitors on one card, the first in HDR, the game on the second, and the
        // other way round: the first one was asked in both cases.
        let two = [d(11, true, true), d(12, false, true)];
        assert_eq!(pick_output(&two, 12), Some(1));
        assert_eq!(pick_output(&two, 11), Some(0));
        // A laptop's own screen on the processor's graphics, a television on the card.
        let laptop = [d(21, false, false), d(22, true, true)];
        assert_eq!(pick_output(&laptop, 21), Some(0));
        // No window's display known, or one that is not listed: our card's first, else
        // one in HDR, else the first.
        assert_eq!(pick_output(&laptop, 0), Some(1));
        assert_eq!(pick_output(&laptop, 99), Some(1));
        assert_eq!(pick_output(&[d(1, false, false), d(2, true, false)], 0), Some(1));
        assert_eq!(pick_output(&[d(1, false, false), d(2, false, false)], 0), Some(0));
        assert_eq!(pick_output(&[], 11), None);
    }
}
