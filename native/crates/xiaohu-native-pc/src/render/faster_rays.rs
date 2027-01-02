//! One word for five things that make ray tracing cheaper on an NVIDIA card (`XIAOHU_NATIVE_FASTER_RAYS=1`; F1's row "Faster ray tracing on
//! NVIDIA (beta)", from the next start on, which is on where nobody chose: `panels/f1/base/begin.rs`, `by_itself`): [`PARTS`].
//! Each has a switch of its own, which goes first whatever it says.
//!
//! With another maker's card it asks for nothing, nor without rays, though three of the five would do something there too: the row promises it so.
//!
//! The sun's program, the closer test and the programs of the light are other programs, so other pipelines. The process that compiles them before play
//! reads the same row (`panels/f1/base/begin.rs`, `before_compiling`), and `apps/start` looks for what is missing when it is turned on
//! (`native/prepare.rs`, `Job::faster_rays`).
use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use xiaohu_native_core::switch;

use super::driver_profile::NVIDIA;

pub(crate) const SWITCH: &str = "XIAOHU_NATIVE_FASTER_RAYS";
/// The sun's shadow through what lets light through in a colour ([`super::renewed`]).
pub(crate) const SUN: &str = "XIAOHU_NATIVE_FAST_SUN_ALPHA";

/// The five: the sun's program; the closer test for single things ([`super::nvidia`], and `engine/parts.rs`, `CLOSER_THINGS`); the programs of the light
/// ([`super::nvidia`]); the probes' light for every other point ([`super::half_gather`]); rays that rest between the console's frames (`engine/parts.rs`).
pub(crate) const PARTS: [&str; 5] =
    [SUN, "XIAOHU_NATIVE_SKIP_HIDDEN", "XIAOHU_NATIVE_LIGHT_FORMS", "XIAOHU_NATIVE_GI_HALF_GATHER", "XIAOHU_NATIVE_RT_FASTER"];

/// `XIAOHU_NATIVE_FASTER_RAYLESS=1` (off by itself until a run has shown it): without rays, on an NVIDIA card, the two of the five that trace none. The sun's program
/// reads the sun's shadow maps, and the programs of the light are its tiles and the shimmering air. The passes of the shadows took 0.63 ms a frame without rays
/// and 0.46 with them, where the two are on (1 Jan 2027, RTX 4070, 1704x960, twelve looks each on one road).
pub(crate) const RAYLESS: &str = "XIAOHU_NATIVE_FASTER_RAYLESS";
const TRACE_NOTHING: [&str; 2] = [SUN, "XIAOHU_NATIVE_LIGHT_FORMS"];
/// Whether that is asked for and has the card, and no rays.
static RAYLESS_ON: OnceLock<bool> = OnceLock::new();
/// Whether this is one of NVIDIA's cards, whether it is an RTX, and whether rays find anything. (Not known before [`drawn_with`].)
static CARD: OnceLock<[bool; 3]> = OnceLock::new();

/// Whether it is asked for and has a card and rays. (Not known before [`drawn_with`]; none of the five is asked for earlier.)
static ON: OnceLock<bool> = OnceLock::new();
/// The process that only compiles has read that the game will have no rays. (It has no settings that would say so.)
static WITHOUT_RAYS: AtomicBool = AtomicBool::new(false);

pub(crate) fn without_rays() {
    WITHOUT_RAYS.store(true, Relaxed);
}

/// Why it does nothing here, if so.
fn refuses(maker: u32, rays: bool) -> Option<&'static str> {
    if maker != NVIDIA {
        Some("it is for NVIDIA's cards alone")
    } else if !rays {
        Some("ray tracing is off")
    } else {
        None
    }
}

/// The maker of the renderer's card is known, and whether rays will find anything. Before anybody asks for one of the five.
pub(super) fn drawn_with(maker: u32, name: &str, rays: bool) {
    let asked = switch::on(SWITCH);
    let rays = rays && !WITHOUT_RAYS.load(Relaxed);
    let nvidia = maker == NVIDIA;
    let _ = CARD.set([nvidia, nvidia && is_rtx(name), rays]);
    let bare = goes_without(maker, rays);
    let without = bare && rayless_wanted(std::env::var(RAYLESS).ok().as_deref(), || crate::engine::parts::saving_asked(RAYLESS));
    let _ = RAYLESS_ON.set(without);
    if without {
        tracing::info!(
            "PC renderer: no rays, and {} are asked for all the same ({RAYLESS}=0: not; {}=0: none)",
            TRACE_NOTHING.join(" and "),
            crate::engine::parts::SAVINGS_SWITCH
        );
    }
    let why = refuses(maker, rays);
    let _ = ON.set(asked && why.is_none());
    if let Some(why) = why.filter(|_| asked) {
        tracing::info!("PC renderer: faster ray tracing does nothing here: {why} ({SWITCH}=1)");
    }
}

/// Whether [`RAYLESS`] is wanted: its own switch goes first, else `by_itself` (`engine/parts.rs`'s `SAVINGS`).
fn rayless_wanted(said: Option<&str>, by_itself: impl FnOnce() -> bool) -> bool {
    match said.map(str::trim).filter(|s| !s.is_empty()) {
        Some(word) => matches!(word.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"),
        None => by_itself(),
    }
}

/// Whether [`RAYLESS`] is for this PC.
fn goes_without(maker: u32, rays: bool) -> bool {
    maker == NVIDIA && !rays
}

/// An RTX 20, 30, 40 or 50 by its name: the cards on which the rests are on by themselves with rays too, and whose pack has the programs they stand in for.
fn is_rtx(name: &str) -> bool {
    super::older_rtx(name).is_some() || super::is_rtx_40_or_50(name)
}

/// Whether the game runs on an NVIDIA card, whether that is an RTX, and whether rays find anything: what `engine/parts.rs` (`SAVINGS`, `RAYLESS_LEAN`) goes by.
/// `None` until [`drawn_with`] has run.
pub(crate) fn card_and_rays() -> Option<[bool; 3]> {
    CARD.get().copied()
}

fn is_on() -> bool {
    ON.get().copied().unwrap_or(false)
}

/// Whether this one word asks for the part with this switch, whose own says nothing.
pub(crate) fn asks(switch: &str) -> bool {
    let without = || TRACE_NOTHING.contains(&switch) && RAYLESS_ON.get().copied().unwrap_or(false);
    (is_on() || without()) && asks_for(switch, std::env::var_os(switch).as_deref())
}

/// The same where it is on. `says`: what the switch of its own says.
pub(super) fn asks_for(switch: &str, says: Option<&OsStr>) -> bool {
    PARTS.contains(&switch) && says.is_none_or(|said| said.to_string_lossy().trim().is_empty())
}

/// Which of the five are on, for the log. `sun`: the sun's program is, which some drivers make wrong.
pub(super) fn say(sun: bool) {
    if !is_on() {
        return;
    }
    let own = |switch: &str| std::env::var(switch).is_ok_and(|said| !matches!(&*said.trim().to_ascii_lowercase(), "" | "0" | "off" | "false" | "no"));
    let (on, off): (Vec<&str>, Vec<&str>) = PARTS.into_iter().partition(|&switch| if switch == SUN { sun } else { asks(switch) || own(switch) });
    let not = if off.is_empty() { String::new() } else { format!("; not {} (its own switch says so, or this driver makes it wrong)", off.join(", ")) };
    tracing::info!("PC renderer: faster ray tracing: {} of {} are on: {}{not} ({SWITCH}=1)", on.len(), PARTS.len(), on.join(", "));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_of_its_own_goes_first() {
        for part in PARTS {
            assert!(asks_for(part, None) && asks_for(part, Some(OsStr::new(" "))), "{part}");
            assert!(["0", "off", "1", "turns"].iter().all(|said| !asks_for(part, Some(OsStr::new(said)))), "{part}");
        }
        assert!(!asks_for(SWITCH, None) && !asks_for("XIAOHU_NATIVE_SKIP_HIDDEN_PLANTS", None));
    }

    #[test]
    fn it_is_for_an_nvidia_card_with_rays() {
        assert_eq!(refuses(NVIDIA, true), None);
        assert!(refuses(NVIDIA, false).is_some());
        assert!([0x1002, 0x8086, 0].iter().all(|&maker| refuses(maker, true).is_some()));
    }

    #[test]
    fn without_rays_two_of_the_five_are_left() {
        assert!(goes_without(NVIDIA, false) && !goes_without(NVIDIA, true) && !goes_without(0x1002, false));
        // (They are of the five, so a word of their own goes first here too.)
        assert!(TRACE_NOTHING.iter().all(|part| PARTS.contains(part) && asks_for(part, None) && !asks_for(part, Some(OsStr::new("0")))));
    }

    #[test]
    fn what_rests_without_rays_by_itself_is_for_an_rtx() {
        for name in ["NVIDIA GeForce RTX 2060", "NVIDIA GeForce RTX 3060 Ti", "NVIDIA GeForce RTX 4070", "NVIDIA GeForce RTX 5070"] {
            assert!(is_rtx(name), "{name}");
        }
        for name in ["NVIDIA GeForce GTX 1660 Ti", "NVIDIA GeForce GTX 1080 Ti", "AMD Radeon RX 7800 XT", "Intel(R) Arc(TM) B580 Graphics", ""] {
            assert!(!is_rtx(name), "{name}");
        }
    }

    #[test]
    fn off_by_itself() {
        if std::env::var_os(SWITCH).is_none() {
            assert!(!is_on() && PARTS.iter().all(|part| !asks(part)));
        }
    }

    #[test]
    fn rayless_saving_respects_own_switch() {
        assert_eq!([true, false].map(|by| rayless_wanted(None, || by)), [true, false]);
        assert_eq!([true, false].map(|by| rayless_wanted(Some(" "), || by)), [true, false]);
        for off in ["0", "off", "false", "no"] {
            assert!(!rayless_wanted(Some(off), || unreachable!()), "{off}");
        }
        for on in ["1", " On ", "true", "yes"] {
            assert!(rayless_wanted(Some(on), || unreachable!()), "{on}");
        }
    }
}
