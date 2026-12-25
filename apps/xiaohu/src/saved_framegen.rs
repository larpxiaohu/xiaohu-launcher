//! A saved Frame Generation of 3x or more, as the game starts with it.
//!
//! While playing, 3x and more are made at once by whoever can: NVIDIA's DLSS on
//! cards that have it so, else the layer's own MVFG, since FSR makes 2x at most.
//! At a start, 3x can come from a file of another version or another card, where
//! nobody sees it being chosen. So it is held to what the PC has for it, by one
//! rule here and in the launcher (`Resolve-FrameGenTimes` in
//! `scripts/launch-checks.ps1`); the table of the tests is in both:
//! - DLSS: 2x on cards of less than 8.5 GB.
//! - FSR, by name: 2x.
//! - MVFG: its 4x takes less of the card than DLSS's 2x (`takes` in
//!   `fgroom.rs`). It stays, but for cards of less than 6 GB.
//! - MVFG because the generator is on automatic, on a card without DLSS: also no
//!   more than leaves 30 drawn frames a second on this screen. Chosen by name it
//!   is the player's word.
//!
//! What the process environment names for this start is never touched.
//! All of it with `XIAOHU_FG_SAVED_X=1` alone. Until it was seen in a run the rule is
//! that of 3.6: 2x on every card of less than 8.5 GB, whoever generates.

use std::collections::{BTreeMap, BTreeSet};

/// Below this DLSS stays at 2x, in MB of the card's own memory.
const DLSS_FROM_MB: u64 = 8_704;
/// Below this nobody makes more than 2x: a 6 GB card has 5,632 at the least.
const MVFG_FROM_MB: u64 = 5_632;
/// Drawn frames a second that are to be left on the player's screen.
const DRAWN_LEAST: u32 = 30;

const COUNT: &str = "XIAOHU_FRAME_GENERATION";

/// Who generates, as chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    Automatic,
    Dlss,
    Fsr,
    Mvfg,
}

/// Why a count is held lower than saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Memory,
    Screen,
    Fsr,
}

/// The count to start with of `times` saved. `dlss`: the card has it; `own_mb`:
/// the card's memory, 0 where it is not known or not to count; `hz`: the screen's
/// rate, 0 where it is not known.
fn times_at_start(
    times: u32,
    by: By,
    dlss: bool,
    own_mb: u64,
    hz: impl FnOnce() -> u32,
) -> (u32, Option<Held>) {
    let less_than = |mb: u64| own_mb != 0 && own_mb < mb;
    if times <= 2 {
        return (times, None);
    }
    match by {
        By::Fsr => (2, Some(Held::Fsr)),
        By::Dlss if !dlss => (2, Some(Held::Fsr)),
        By::Dlss | By::Automatic if dlss => {
            if less_than(DLSS_FROM_MB) {
                (2, Some(Held::Memory))
            } else {
                (times, None)
            }
        }
        _ if less_than(MVFG_FROM_MB) => (2, Some(Held::Memory)),
        By::Mvfg => (times, None),
        _ => {
            // (59.94 and 119.88 are read as 59 and 119.)
            let most = ((hz() + 1) / DRAWN_LEAST).max(2);
            if times > most {
                (most, Some(Held::Screen))
            } else {
                (times, None)
            }
        }
    }
}

/// `name`'s value or its older name's, as it was typed but for blanks.
fn said<'a>(env: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    [format!("XIAOHU_{name}"), format!("VICTORY_{name}")]
        .iter()
        .filter_map(|key| env.get(key).map(|v| v.trim()))
        .find(|v| !v.is_empty())
}

fn is_on(value: &str) -> bool {
    matches!(
        xiaohu_core::switch::unquoted(value).to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "yes"
    )
}

/// What `XIAOHU_FRAME_GENERATION` is to be for this start, and what the player is
/// told; `None`: as it is. `env`: the environment with the settings file read into
/// it; `named`: what the process environment had before.
pub fn hold(
    env: &BTreeMap<String, String>,
    named: &BTreeSet<String>,
    dlss: bool,
    own_mb: u64,
    hz: impl FnOnce() -> u32,
) -> Option<(String, String)> {
    if named.contains(COUNT) || named.contains("VICTORY_FRAMEGEN_X") {
        return None;
    }
    let saved = env.get(COUNT)?.trim().to_ascii_lowercase();
    let times: u32 = saved.strip_suffix('x').unwrap_or(&saved).parse().ok()?;
    let own_mb = if said(env, "FG_NO_8GB_CAP") == Some("1") {
        0
    } else {
        own_mb
    };
    if !(3..=6).contains(&times) {
        return None;
    }
    let (kept, why) = if !said(env, "FG_SAVED_X").is_some_and(is_on) {
        if own_mb != 0 && own_mb < DLSS_FROM_MB {
            (2, Some(Held::Memory))
        } else {
            (times, None)
        }
    } else {
        let by = match said(env, "FRAME_GENERATOR")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("dlss" | "1") => By::Dlss,
            Some("fsr" | "fsr3" | "fsr4" | "2") => By::Fsr,
            Some("mvfg" | "vfg" | "3") => By::Mvfg,
            _ => By::Automatic,
        };
        times_at_start(times, by, dlss, own_mb, hz)
    };
    let because = match why? {
        Held::Memory => {
            format!("the card has {own_mb} MB of its own (XIAOHU_FG_NO_8GB_CAP=1 lifts that)")
        }
        Held::Screen => format!(
            "at {times}x this screen's rate leaves fewer than {DRAWN_LEAST} drawn frames a second (MVFG chosen as the \
             frame generator has it all the same)"
        ),
        Held::Fsr => "FSR makes 2x at most".to_owned(),
    };
    Some((
        format!("{kept}x"),
        format!("saved as {times}x, starts at {kept}x: {because}"),
    ))
}

/// [`hold`] for the card named `card` and the main screen.
pub fn hold_here(
    env: &BTreeMap<String, String>,
    named: &BTreeSet<String>,
    card: Option<&str>,
    own_mb: u64,
) -> Option<(String, String)> {
    hold(
        env,
        named,
        xiaohu_gpu::gtx::may_have_dlss(card),
        own_mb,
        xiaohu_gpu::main_screen_hz,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The launcher's self test has the same rows (`$timesRows` in `scripts/launcher-gui.ps1`).
    #[test]
    fn a_saved_count_starts_as_the_pc_can_have_it() {
        use By::{Automatic, Dlss, Fsr, Mvfg};
        for (times, by, dlss, own_mb, hz, kept, why) in [
            (3, Automatic, false, 16_128, 144, 3, None),
            (4, Automatic, false, 8_176, 119, 4, None),
            (4, Automatic, false, 6_144, 144, 4, None),
            (4, Automatic, false, 16_128, 100, 3, Some(Held::Screen)),
            (3, Automatic, false, 16_128, 75, 2, Some(Held::Screen)),
            (3, Automatic, false, 16_128, 60, 2, Some(Held::Screen)),
            (3, Automatic, false, 16_128, 0, 2, Some(Held::Screen)),
            (4, Automatic, false, 4_096, 144, 2, Some(Held::Memory)),
            (4, Automatic, false, 0, 144, 4, None),
            (2, Automatic, false, 4_096, 60, 2, None),
            (4, Mvfg, false, 8_176, 60, 4, None),
            (4, Mvfg, true, 8_151, 60, 4, None),
            (3, Mvfg, false, 4_096, 144, 2, Some(Held::Memory)),
            (3, Fsr, false, 16_128, 144, 2, Some(Held::Fsr)),
            (4, Dlss, false, 16_128, 144, 2, Some(Held::Fsr)),
            (3, Automatic, true, 8_151, 144, 2, Some(Held::Memory)),
            (3, Dlss, true, 8_151, 144, 2, Some(Held::Memory)),
            (4, Automatic, true, 12_282, 60, 4, None),
            (4, Dlss, true, 12_282, 60, 4, None),
        ] {
            let got = times_at_start(times, by, dlss, own_mb, || hz);
            assert_eq!(
                got,
                (kept, why),
                "{times}x {by:?} dlss={dlss} {own_mb} MB {hz} Hz"
            );
        }
    }

    fn env(lines: &[(&str, &str)]) -> BTreeMap<String, String> {
        lines
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    /// With the switch on, unless `lines` say something else of it.
    fn held(lines: &[(&str, &str)], dlss: bool, own_mb: u64, hz: u32) -> Option<String> {
        let mut env = env(lines);
        if !env.contains_key("VICTORY_FG_SAVED_X") {
            env.insert("XIAOHU_FG_SAVED_X".to_owned(), "1".to_owned());
        }
        hold(&env, &BTreeSet::new(), dlss, own_mb, || hz).map(|(count, _)| count)
    }

    /// Nothing asked for: the rule of 3.6, whatever the screen and the generator.
    #[test]
    fn unasked_a_saved_count_is_held_to_2x_below_8_5_gb_alone() {
        let hz = || -> u32 { panic!("the screen does not count") };
        for by in ["", "fsr", "mvfg", "dlss"] {
            for dlss in [false, true] {
                let env = env(&[(COUNT, "4x"), ("XIAOHU_FRAME_GENERATOR", by)]);
                let of = |mb| hold(&env, &BTreeSet::new(), dlss, mb, hz).map(|(count, _)| count);
                for small in [4_096, 6_144, 8_151] {
                    assert_eq!(of(small).as_deref(), Some("2x"), "{by} {small}");
                }
                assert_eq!((of(12_282), of(0)), (None, None), "{by}");
            }
        }
    }

    #[test]
    fn it_is_read_from_the_settings_and_never_over_the_process_environment() {
        let saved = (COUNT, "4x");
        // An 8 GB card of AMD: as through the launcher.
        assert_eq!(held(&[saved], false, 8_176, 144), None);
        assert_eq!(held(&[saved], false, 8_176, 60).as_deref(), Some("2x"));
        assert_eq!(
            held(
                &[saved, ("VICTORY_FRAME_GENERATOR", "fsr4")],
                false,
                8_176,
                144
            )
            .as_deref(),
            Some("2x")
        );
        assert_eq!(
            held(
                &[saved, ("XIAOHU_FRAME_GENERATOR", "mvfg")],
                true,
                8_151,
                60
            ),
            None
        );
        // NVIDIA's from 8.5 GB on: nothing is asked and nothing changes.
        let asked = || -> u32 { panic!("the screen does not count") };
        assert_eq!(
            hold(&env(&[saved]), &BTreeSet::new(), true, 12_282, asked),
            None
        );
        // The two switches.
        assert_eq!(
            held(&[saved, ("XIAOHU_FG_NO_8GB_CAP", "1")], true, 8_151, 144),
            None
        );
        let as_before = ("VICTORY_FG_SAVED_X", "off");
        assert_eq!(
            held(&[saved, as_before], false, 8_176, 144).as_deref(),
            Some("2x")
        );
        assert_eq!(held(&[saved, as_before], false, 16_128, 60), None);
        // Named for this start.
        for name in [COUNT, "VICTORY_FRAMEGEN_X"] {
            let named = BTreeSet::from([name.to_owned()]);
            assert_eq!(
                hold(&env(&[saved]), &named, false, 4_096, || 60),
                None,
                "{name}"
            );
        }
        for other in ["2x", "off", "", "7x", "many"] {
            assert_eq!(held(&[(COUNT, other)], false, 4_096, 60), None, "{other:?}");
        }
    }
}
