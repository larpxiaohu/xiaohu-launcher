//! What this engine does to the picture by itself, where the title on a Series X does it otherwise: the one table of it ([`ALL`]), with what each costs the
//! card and what one sees of it.
//!
//! `XIAOHU_NATIVE_OWN_DEFAULTS=lean` (off by itself, until whole drives have shown it): where nobody chose, what costs 0.1 ms of a frame or more and is hardly
//! seen goes back towards the title's own way, or to a cheaper form of the same ([`Then::Back`]). NVIDIA's cards alone: nothing of it was run on another.
//!
//! It is the last to speak (`who.rs`, `Voice::Itself`): a variable from outside, "60 fps", a row the player set and "Extra fps" all go before it, and
//! a switch any of them gave a value is left alone. It shares no switch with "Extra fps": that one caps the samples by `ANISO_CAP`, and the lower of both counts.
//!
//! **Not in the table, for they are not ours by themselves**: how fine the textures are read (the title's own rule for an upscaler, `log2(drawn / output) - 1`:
//! `crate::render`'s `samplers.rs`, `for_its_upscaler`; `CALM_MIP` is coarser than the title), and what is off until somebody asks: `SHARP_SHADOWS`,
//! `CRISP_SHADOWS`, `LOD_GRADIENT`, `FAR_DETAIL`, `FARTHER`, `SHARP_AT_SPEED`, `CALM_REFLECTIONS`, `RAYLESS_LIGHT`, `RT_OFF_LOOK`.
use std::path::Path;
use std::sync::OnceLock;

pub(super) const SWITCH: &str = "XIAOHU_NATIVE_OWN_DEFAULTS";
/// What [`super::begin`] says beside each variable it gives.
pub(super) const WHY: &str = "our own defaults are lean";
const SAMPLES: &str = "XIAOHU_NATIVE_ANISO";

/// How a number is known. All are of an RTX 4070 at 2560x1440, DLSS Quality, Series X.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Known {
    Run,
    Reckoned,
    Guessed,
}
use Known::{Guessed, Reckoned, Run};

#[derive(Clone, Copy, Debug)]
enum Then {
    /// It stays as it is.
    Stays,
    /// What lean says in its place, and what that saves: in ms with rays and without.
    Back { gives: &'static [(&'static str, &'static str)], saves: [f32; 2], known: Known },
}
use Then::{Back, Stays};

struct Own {
    /// Its word in the log.
    word: &'static str,
    /// What turns it off or says how much of it there is.
    switch: &'static str,
    /// What it costs the card in ms with rays and without; less than nothing: it saves that.
    costs: [f32; 2],
    known: Known,
    /// What one sees of it.
    sees: &'static str,
    then: Then,
}

/// The table. (Where each is, when it came and why stands above its line.)
#[rustfmt::skip]
const ALL: &[Own] = &[
    // render/samplers.rs, `finer`, `sharpened`; 28 Dec 2026, from Classic's row for it. The title asks for one sample in the samplers it describes (those built
    // into its programs have 2 to 8 and stay so). Not back to one: the ground and writing at a slant are a smear then. 8 against 16: some 0.17 ms less, a
    // quarter of what 16 cost against one (reckoned; the 0.42 that stood here was of a drive whose turns never reached the samplers).
    Own { word: "slant", switch: SAMPLES, costs: [0.64, 0.64], known: Run, sees: "streets, walls and writing are sharp at a slant",
        then: Back { gives: &[(SAMPLES, "8")], saves: [0.17, 0.17], known: Reckoned } },
    // render/estimate.rs, `resolve_parts`; 28 Dec 2026. The title on the console always has its rays; without them rooms are dark or have the sky's light.
    Own { word: "light_around", switch: "XIAOHU_NATIVE_AMBIENT", costs: [0.0, 0.71], known: Run, sees: "rooms and shade have light without rays",
        then: Back { gives: &[("XIAOHU_NATIVE_ESTIMATE_HALF", "1"), ("XIAOHU_NATIVE_ESTIMATE_SHARED", "1")], saves: [0.0, 0.29], known: Reckoned } },
    // render/estimate.rs, `hold_shine`; 30 Dec 2026. Lean asks once what the picture is like, and not in each of 51,000 groups: the same picture.
    Own { word: "room_shine", switch: "XIAOHU_NATIVE_ROOM_SHINE", costs: [0.0, 0.22], known: Run, sees: "no white doors and faces in rooms without rays",
        then: Back { gives: &[("XIAOHU_NATIVE_SHINE_ONCE", "1")], saves: [0.0, 0.15], known: Guessed } },
    // render/dlss.rs, `default_preset_for_quality`; 29 Dec 2026. Against model E. By the card already: RTX 20 and the small RTX 30 have E.
    Own { word: "model", switch: "XIAOHU_NATIVE_DLSS_PRESET", costs: [0.66, 0.66], known: Run, sees: "K is steadier and sharper than E", then: Stays },
    // render/sharpen.rs, `USUAL`, and render/sharpen_last.rs; 28 and 29 Dec 2026. 0.11 ms as a pass of its own; since 31 Dec in the window's last draw.
    Own { word: "sharpening", switch: "XIAOHU_NATIVE_SHARPENING", costs: [0.04, 0.04], known: Guessed, sees: "a little sharper (0.2)", then: Stays },
    // render/recorder.rs, `clock::HOME`; 28 Dec 2026. What the layouts between our lists cost, and no picture of ours. Nothing
    // saves of it: `PC_WRITTEN_LATE` was to, and had frames 0.08 ms longer, give or take 0.03 (parking, in turns), and no shorter ones in the city (1 Jan 2027).
    Own { word: "layouts", switch: "XIAOHU_NATIVE_PC_WRITTEN_LATE", costs: [0.19, 0.06], known: Run, sees: "nothing", then: Stays },
    // settings/flare_floor.rs, `held_with`; 29 Dec 2026. Coarser than the title has it, for its flares are made for 1080 lines.
    Own { word: "flares", switch: "XIAOHU_NATIVE_FLARE_FLOOR", costs: [0.0, 0.0], known: Guessed, sees: "small flares at night, as on the console", then: Stays },
    // settings/optimised.rs, the second set; by itself since 31 Dec 2026 (4.2.4). Less than the title draws, where a tester levels all ports it is off.
    // (1.3 in a run with the cars simpler too. They no longer are, which costs 0.23 in the city.)
    Own { word: "far_things", switch: "XIAOHU_NATIVE_OPTIMISED", costs: [-1.1, -1.1], known: Reckoned, sees: "small and far things go sooner", then: Stays },
    // settings/mod.rs, `unblurred`: rows of the settings, with no variable. The title has both on; without them it draws a little less.
    Own { word: "blurs", switch: "motion_blur, depth_of_field", costs: [0.0, 0.0], known: Guessed, sees: "nothing blurs in motion or out of focus", then: Stays },
    // render/faster_rays.rs, `PARTS`; by itself since 31 Dec 2026 (4.2.3). What the five are worth together no drive could tell from its error.
    Own { word: "rays_rest", switch: "XIAOHU_NATIVE_FASTER_RAYS", costs: [0.0, 0.0], known: Guessed, sees: "bounced light may be a frame late", then: Stays },
    // engine/parts.rs, `RAYLESS_LEAN`; 1 Jan 2027 (4.3.2), on an RTX alone. Its parts were measured in turns, each by itself, and add up to this.
    Own { word: "rayless_rest", switch: "XIAOHU_NATIVE_RAYLESS_LEAN", costs: [0.0, -0.78], known: Run, sees: "without rays, shine may be a frame late", then: Stays },
    // render/hair.rs, emit/strands.rs; 2 Jan 2027 (4.3.3), NVIDIA pack 9+ with DLSS. Measured 0 ms and cleaner strands.
    Own { word: "fine_hair", switch: "XIAOHU_NATIVE_FINE_HAIR", costs: [0.0, 0.0], known: Run, sees: "finer hair strands on NVIDIA with DLSS", then: Stays },
    // engine/mends/{hair_sun,first_move,water_glass}.rs; 29 Dec 2026. Mistakes of the title's that show.
    Own { word: "mends", switch: "XIAOHU_NATIVE_HAIR_SUN_SHADOWS", costs: [0.0, 0.0], known: Guessed, sees: "hair, new things' shadows and glass under water are right", then: Stays },
    // engine/parts.rs, `SAVINGS`; 2 Jan 2027 (4.3.2), on NVIDIA/RTX alone (one list; strike any loser).
    Own { word: "savings_432", switch: crate::engine::parts::SAVINGS_SWITCH, costs: [0.0, 0.0], known: Guessed, sees: "nothing seen; rests and culling on NVIDIA cards", then: Stays },
];

fn is_lean(said: Option<&str>) -> bool {
    said.is_some_and(|said| ["lean", "1", "on", "true", "yes"].contains(&said.trim().to_ascii_lowercase().as_str()))
}

fn lean() -> bool {
    static LEAN: OnceLock<bool> = OnceLock::new();
    *LEAN.get_or_init(|| is_lean(std::env::var(SWITCH).ok().as_deref()))
}

fn is_nvidias(card: &str) -> bool {
    ["NVIDIA", "GeForce"].iter().any(|word| card.contains(word))
}

/// What lean says on a card with rays or without, but for the samples: those are the row's own value ([`samples`]).
fn gives(rays: bool) -> impl Iterator<Item = (&'static str, &'static str)> {
    let here = usize::from(!rays);
    ALL.iter()
        .filter_map(move |own| match own.then {
            Back { gives, saves, .. } if saves[here] > 0.0 => Some(gives),
            _ => None,
        })
        .flatten()
        .copied()
        .filter(|(variable, _)| *variable != SAMPLES)
}

fn samples_on(lean: bool, card: &str) -> Option<&'static str> {
    let of = |own: &Own| match own.then {
        Back { gives, .. } => gives.iter().find(|(variable, _)| *variable == SAMPLES).map(|(_, value)| *value),
        Stays => None,
    };
    (lean && is_nvidias(card)).then(|| ALL.iter().find_map(of)).flatten()
}

/// The samples on slanted surfaces where nobody chose F1's row, for [`super::begin::aniso_by_itself`], so that the row shows them.
pub(super) fn samples(card: &str) -> Option<&'static str> {
    samples_on(lean(), card)
}

/// One line of the table for the log.
fn line(own: &Own, rays: bool) -> String {
    let here = usize::from(!rays);
    let then = match own.then {
        Back { gives, saves, known } if saves[here] > 0.0 => format!("{gives:?} in its place saves {:.2} ms ({known:?})", saves[here]),
        _ => "stays".to_owned(),
    };
    format!("{} ({}): {:.2} ms ({:?}); {}; {then}", own.word, own.switch, own.costs[here], own.known, own.sees)
}

/// Before the settings are read, behind everybody else who says something of these switches.
pub(super) fn at_the_start(settings: &Path) -> Vec<(&'static str, &'static str)> {
    if !lean() {
        return Vec::new();
    }
    let there = crate::settings::before_load(settings, |_| false);
    if !there.card.as_deref().is_some_and(is_nvidias) {
        tracing::info!("menu: {SWITCH}=lean does nothing here: it is for NVIDIA's cards alone");
        return Vec::new();
    }
    for own in ALL {
        tracing::info!("menu: by itself: {}", line(own, there.rays));
    }
    gives(there.rays).filter(|(variable, _)| std::env::var_os(variable).is_none_or(|said| said.is_empty())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_off_by_itself_and_for_nvidias_cards() {
        assert_eq!([None, Some(""), Some("0"), Some("full"), Some("lean"), Some(" Lean "), Some("1")].map(is_lean), [false, false, false, false, true, true, true]);
        assert_eq!(samples_on(true, "NVIDIA GeForce RTX 4070"), Some("8"));
        assert_eq!(samples_on(false, "NVIDIA GeForce RTX 4070"), None);
        assert_eq!(samples_on(true, "AMD Radeon RX 7800 XT"), None);
    }

    /// With rays only the row's own value is another. Without them the three cheaper forms of our light come besides.
    #[test]
    fn what_is_for_a_picture_without_rays_stays_away_with_them() {
        assert_eq!(gives(true).count(), 0);
        let without: Vec<_> = gives(false).collect();
        assert_eq!(without, [("XIAOHU_NATIVE_ESTIMATE_HALF", "1"), ("XIAOHU_NATIVE_ESTIMATE_SHARED", "1"), ("XIAOHU_NATIVE_SHINE_ONCE", "1")]);
    }

    /// The rule of the table: what goes back saves 0.1 ms or more somewhere, and never more than the thing costs.
    #[test]
    fn nothing_goes_back_for_less_than_a_tenth_of_a_millisecond() {
        for own in ALL {
            assert!(!own.switch.is_empty() && !own.sees.is_empty(), "{}", own.word);
            if let Back { gives, saves, .. } = own.then {
                assert!(!gives.is_empty() && saves.iter().any(|&ms| ms >= 0.1), "{}", own.word);
                assert!(saves.iter().zip(own.costs).all(|(&saved, cost)| saved <= cost), "{}", own.word);
            }
        }
        for (i, own) in ALL.iter().enumerate() {
            assert!(ALL[..i].iter().all(|other| other.word != own.word && other.switch != own.switch), "{}", own.word);
        }
    }

    /// "Extra fps" and this say no switch both.
    #[test]
    fn nothing_here_is_said_by_extra_fps_too() {
        let extra = super::super::extra_fps::variables();
        assert!(gives(false).chain(gives(true)).map(|(variable, _)| variable).chain([SAMPLES]).all(|variable| !extra.contains(&variable)));
    }

    #[test]
    fn the_log_says_what_goes_back() {
        assert!(line(&ALL[0], true).contains("0.64 ms (Run)") && line(&ALL[0], true).contains("saves 0.17 ms (Reckoned)"));
        assert!(line(&ALL[1], true).ends_with("stays") && line(&ALL[1], false).contains("saves 0.29 ms (Reckoned)"));
    }
}
