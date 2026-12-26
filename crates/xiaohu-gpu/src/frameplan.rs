//! Things switched at given frames, so that one run compares them on the same
//! scene (`XIAOHU_AT`). In every build: the released one is what is measured.
//!
//! `XIAOHU_AT="7100 stabilise=on, 7200 stabilise=strong, 7300 stabilise=off"`:
//! each step is taken once, at the first present at or after its frame.
//! `7100-9000/250 brain=1|0` stands for a step every 250 frames from 7100 to
//! 9000, the values by turns. `picture=record` starts a recording for the test
//! of the picture inside one run (`crate::refl_record::start_picture`).
//! What a step can set: `stabilise` (off, notch, temporal, on, strong),
//! `fg_hold` (`crate::reflex::hold`: 0 off, 1 on, or a target in ms),
//! `hold_rule` (old, new: how that hold answers a card that stood),
//! `calm` (`crate::refl_calm`: 0 off, 1 on, 2 on but unseen, 3 strong, 4 to 9
//! trials of it), `calm_fast` (0, 1: which set of its passes, the picture is
//! the same), `light` (`crate::gi_fresh`: 0 off, 1 on, 2 for longer),
//! `even_all`, `even_keep`, `even_mvfg`, `even_follow`, `even_missed` and `fg_auto` (on,
//! off: `XIAOHU_FG_EVEN_ALL` and so on, and `XIAOHU_FG_AUTO`,
//! `crate::dlssfg::ask_live`),
//! `mvfg` (0, 1: `crate::mvfg`'s finer form, `XIAOHU_MVFG_FINE`),
//! `mvfg_fewer` (0, 1: its passes put together, `XIAOHU_MVFG_FEWER_PASSES`),
//! `reflections` (record: the menu's Record Reflections,
//! `crate::refl_record`), `record` (on, off: the pass recorder's
//! continuous recording, `crate::passrec`) and `vis_audit` (on, off: the
//! count of draws nobody sees, `crate::vis_audit`, if its switch was set).
//! For `XIAOHU_BRAIN` (`crate::brain`): `brain` and its parts `rest`, `hold`,
//! `gear` and `detail` (0, 1), `three` (2 or 3 pictures shown to a frame, 0 by
//! its rule) and `block` (a block's name: that one alone sits out; `none`).
//! `calm_fast`, `light` and `record`
//! are there in diagnostics builds only; elsewhere the log says `known=false`.
//! Work left out of single frames (`crate::rests`): `rest_sky_cube`,
//! `rest_sky_ambient`, `rest_local_contrast`, `rest_colour_table` (0, 1) and
//! `surface_cells` (`crate::cache_turns`: 24 to 255, 0 off); `litecache`
//! (on, off: `crate::lite_cache`); `let_go_joined` (0, 1: `XIAOHU_LET_GO_JOINED`,
//! `crate::barriers::let_go`); `long_first` (0, 1: `XIAOHU_LONG_FIRST`,
//! `crate::long_first`); `bar_clear` (0, 1: `XIAOHU_CLEAR_BARS_ONLY`,
//! `crate::planes`); `fg_beside` (0, or a list from 2 to 200: `XIAOHU_FG_BESIDE`,
//! `crate::dlssfg`); `small`, `record_first`, `thin_light`, `overlap` and `copy_early` (1,
//! 0: `crate::live_words`), and so `staging_keep`; `bus_beside` (0 to 3), `bus_up` and `bus_down` (0, 1:
//! `XIAOHU_BUS_BESIDE`, `crate::host::bus_beside`); `tex_arena` (0, 1:
//! `XIAOHU_TEX_ARENA_ON_CARD`, `crate::texevents`); `lanes` (0, 1, or lanes by name:
//! `crate::lanes`), `lane_guard` (0, tell, 1: `crate::lane_guard`); `tune` (0, 1:
//! `XIAOHU_TUNE`, `crate::tuner`). For measuring only: `zero_fill` (1, 0:
//! `crate::discard_zero::ask_fill`, the picture may be wrong at 0).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

struct Step {
    frame: u64,
    what: String,
    value: String,
}

/// Steps one repeated part may stand for.
const MOST_REPEATED: usize = 10_000;

fn parse(text: &str) -> Vec<Step> {
    let mut steps: Vec<Step> = text
        .split([',', ';'])
        .filter_map(|part| {
            let (when, rest) = part.trim().split_once(' ')?;
            let (what, value) = rest.trim().split_once('=')?;
            let step = |frame, value: &str| Step { frame, what: what.trim().to_owned(), value: value.trim().to_owned() };
            let Some((from, rest)) = when.split_once('-') else {
                return Some(vec![step(when.parse().ok()?, value)]);
            };
            let (to, every) = rest.split_once('/')?;
            let (from, to, every): (u64, u64, u64) = (from.parse().ok()?, to.parse().ok()?, every.parse().ok()?);
            if every == 0 {
                return None;
            }
            let frames = (from..=to).step_by(usize::try_from(every).ok()?).take(MOST_REPEATED);
            Some(frames.zip(value.split('|').cycle()).map(|(frame, value)| step(frame, value)).collect())
        })
        .flatten()
        .collect();
    // Taken from the end.
    steps.sort_by_key(|s| std::cmp::Reverse(s.frame));
    steps
}

static STEPS: Mutex<Option<Vec<Step>>> = Mutex::new(None);
/// No step is left: a present costs one load.
static DONE: AtomicBool = AtomicBool::new(false);

/// At the title's present of `frame`: the steps due.
pub(crate) fn presented(frame: u64) {
    if DONE.load(Relaxed) {
        return;
    }
    let mut steps = STEPS.lock().unwrap_or_else(|e| e.into_inner());
    let steps = steps.get_or_insert_with(|| parse(&std::env::var("XIAOHU_AT").unwrap_or_default()));
    while steps.last().is_some_and(|s| s.frame <= frame) {
        let Some(step) = steps.pop() else { break };
        let known = take(&step.what, &step.value);
        tracing::info!(frame, asked = step.frame, known, "frame plan (XIAOHU_AT): {}={}", step.what, step.value);
    }
    if steps.is_empty() {
        DONE.store(true, Relaxed);
    }
}

pub(crate) fn take(what: &str, value: &str) -> bool {
    use crate::stabilise::Mode;
    match what {
        "picture" => {
            if value != "record" {
                return false;
            }
            let started = crate::refl_record::start_picture();
            if let Err(why) = &started {
                tracing::warn!("frame plan: {why}");
            }
            started.is_ok()
        }
        "stabilise" => {
            let modes = [Mode::Off, Mode::Notch, Mode::Temporal, Mode::On, Mode::Strong];
            let Some(mode) = modes.into_iter().find(|m| m.name() == value) else { return false };
            crate::stabilise::ask(mode);
            true
        }
        "fg_hold" => crate::reflex::hold::ask(value),
        "hold_rule" => crate::reflex::hold::ask_rule(value),
        "calm" => {
            let Ok(mode @ 0..=9) = value.parse() else { return false };
            crate::refl_calm::ask_number(mode);
            true
        }
        #[cfg(feature = "diagnostics")]
        "calm_fast" => {
            let Ok(quick @ 0..=1) = value.parse::<u8>() else { return false };
            crate::refl_calm::ask_quick(quick != 0);
            true
        }
        #[cfg(feature = "diagnostics")]
        "light" => {
            let Ok(mode @ 0..=2) = value.parse() else { return false };
            crate::gi_fresh::ask(mode);
            true
        }
        "litecache" => {
            crate::lite_cache::ask(matches!(value, "on" | "1"));
            true
        }
        "mvfg" => {
            let Ok(fine @ 0..=1) = value.parse::<u8>() else { return false };
            crate::mvfg::ask_fine(fine != 0);
            true
        }
        "mvfg_fewer" => {
            let Ok(fewer @ 0..=1) = value.parse::<u8>() else { return false };
            crate::mvfg::ask_fewer(fewer != 0);
            true
        }
        "reflections" => {
            let started = crate::refl_record::start();
            if let Err(why) = &started {
                tracing::warn!("frame plan: {why}");
            }
            started.is_ok()
        }
        #[cfg(feature = "diagnostics")]
        "record" => {
            crate::passrec::ask(value == "on");
            true
        }
        "even_all" | "even_keep" | "even_mvfg" | "even_missed" | "even_follow" | "fg_auto" => crate::dlssfg::ask_live(what, value),
        "brain" | "rest" | "hold" | "gear" | "detail" | "unseen" | "tight" | "three" | "block" | "neural" => {
            crate::brain::ask_word(what, value)
        }
        "vis_audit" => crate::vis_audit::ask(value == "on"),
        "unseen_check" | "unseen_where" => crate::unseen::ask_word(what, value),
        "tight_check" | "tight_where" => crate::tight_cull::ask_word(what, value),
        "surface_cells" => {
            let Ok(cells) = value.parse() else { return false };
            crate::cache_turns::ask_surface_cells(cells)
        }
        "gi_fast" => value.parse().is_ok_and(crate::gi_fill::ask),
        "let_go_joined" => crate::barriers::let_go::ask(value),
        "long_first" => crate::long_first::ask(value),
        "bar_clear" => {
            let Ok(bars @ 0..=1) = value.parse::<u8>() else { return false };
            crate::planes::ask_bars_only(bars != 0);
            true
        }
        "empty_interface" => {
            let Ok(left @ 0..=1) = value.parse::<u8>() else { return false };
            crate::planes::ask_empty_left(left != 0);
            true
        }
        "zero_fill" => crate::discard_zero::ask_fill(value),
        "queue_beside" | "queue_sends" | "queue_title" | "queue_empty" | "queue_ranges" | "queue_one" => {
            crate::queue_beside::ask(what, value)
        }
        "lanes" => crate::lanes::ask(value),
        "lane_guard" => crate::lane_guard::ask(value),
        "fg_beside" => crate::dlssfg::ask_live(what, value),
        "bus_beside" | "bus_up" | "bus_down" => crate::host::bus_beside::ask(what, value),
        "tex_arena" => crate::texevents::ask_arena(value),
        "group_vote" => crate::group_vote::ask(value),
        "tune" => crate::tuner::ask_word(value),
        "small" | "record_first" | "thin_light" | "overlap" | "copy_early" | "staging_keep" => {
            crate::live_words::ask(what, value)
        }
        "fuse_groups" => crate::fuse_groups::ask(value),
        "fill_waits" => crate::fill_waits::ask(value),
        _ => crate::rests::ask_by_word(what, value) || crate::twin_late::ask_live(what, value),
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn steps_come_off_the_end_in_frame_order() {
        let mut steps = parse("7200 stabilise=strong, 7100 stabilise=on;bad, 7300 record=off ,");
        let next = |steps: &mut Vec<super::Step>| steps.pop().map(|s| (s.frame, s.what, s.value));
        assert_eq!(next(&mut steps), Some((7100, "stabilise".into(), "on".into())));
        assert_eq!(next(&mut steps), Some((7200, "stabilise".into(), "strong".into())));
        assert_eq!(next(&mut steps), Some((7300, "record".into(), "off".into())));
        assert_eq!(next(&mut steps), None);
    }

    #[test]
    fn a_repeated_step_goes_by_turns() {
        let steps = |text: &str| -> Vec<(u64, String)> {
            parse(text).into_iter().rev().map(|s| (s.frame, format!("{}={}", s.what, s.value))).collect()
        };
        let got = steps("100-700/250 brain=1|0, 200 picture=record");
        let want = [(100, "brain=1"), (200, "picture=record"), (350, "brain=0"), (600, "brain=1")];
        assert_eq!(got, want.map(|(frame, step)| (frame, step.to_owned())));
        assert_eq!(steps("5-7/1 three=2|3|0").iter().map(|s| s.1.as_str()).collect::<Vec<_>>(), ["three=2", "three=3", "three=0"]);
        // One value: said again and again. Nonsense: left out, without an end to nothing.
        assert_eq!(steps("10-20/10 rest=1").len(), 2);
        for bad in ["10-20 rest=1", "10-20/0 rest=1", "10-x/5 rest=1", "-20/5 rest=1"] {
            assert!(steps(bad).is_empty(), "{bad}");
        }
        assert_eq!(steps("1-999999999/1 rest=1|0").len(), super::MOST_REPEATED);
    }
}
