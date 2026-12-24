//! Diagnostics: things switched at given frames, so that one run compares
//! them on the same scene (`XIAOHU_AT`).
//!
//! `XIAOHU_AT="7100 stabilise=on, 7200 stabilise=strong, 7300 stabilise=off"`:
//! each step is taken once, at the first present at or after its frame.
//! What a step can set: `stabilise` (off, notch, temporal, on, strong),
//! `calm` (`crate::refl_calm`: 0 off, 1 on, 2 on but unseen, 3 strong, 4 to 9
//! trials of it), `calm_fast` (0, 1: which set of its passes, the picture is
//! the same), `light` (`crate::gi_fresh`: 0 off, 1 on, 2 for longer),
//! `reflections` (record: the menu's Record Reflections,
//! `crate::refl_record`) and `record` (on, off: the pass recorder's
//! continuous recording, `crate::passrec`).

use std::sync::Mutex;

struct Step {
    frame: u64,
    what: String,
    value: String,
}

fn parse(text: &str) -> Vec<Step> {
    let mut steps: Vec<Step> = text
        .split([',', ';'])
        .filter_map(|part| {
            let (frame, rest) = part.trim().split_once(' ')?;
            let (what, value) = rest.trim().split_once('=')?;
            Some(Step { frame: frame.trim().parse().ok()?, what: what.trim().to_owned(), value: value.trim().to_owned() })
        })
        .collect();
    // Taken from the end.
    steps.sort_by_key(|s| std::cmp::Reverse(s.frame));
    steps
}

static STEPS: Mutex<Option<Vec<Step>>> = Mutex::new(None);

/// At the title's present of `frame`: the steps due.
pub(crate) fn presented(frame: u64) {
    let mut steps = STEPS.lock().unwrap_or_else(|e| e.into_inner());
    let steps = steps.get_or_insert_with(|| parse(&std::env::var("XIAOHU_AT").unwrap_or_default()));
    while steps.last().is_some_and(|s| s.frame <= frame) {
        let Some(step) = steps.pop() else { break };
        let known = take(&step.what, &step.value);
        tracing::info!(frame, asked = step.frame, known, "frame plan (XIAOHU_AT): {}={}", step.what, step.value);
    }
}

fn take(what: &str, value: &str) -> bool {
    use crate::stabilise::Mode;
    match what {
        "stabilise" => {
            let modes = [Mode::Off, Mode::Notch, Mode::Temporal, Mode::On, Mode::Strong];
            let Some(mode) = modes.into_iter().find(|m| m.name() == value) else { return false };
            crate::stabilise::ask(mode);
            true
        }
        "calm" => {
            let Ok(mode @ 0..=9) = value.parse() else { return false };
            crate::refl_calm::ask_number(mode);
            true
        }
        "calm_fast" => {
            let Ok(quick @ 0..=1) = value.parse::<u8>() else { return false };
            crate::refl_calm::ask_quick(quick != 0);
            true
        }
        "light" => {
            let Ok(mode @ 0..=2) = value.parse() else { return false };
            crate::gi_fresh::ask(mode);
            true
        }
        "reflections" => {
            let started = crate::refl_record::start();
            if let Err(why) = &started {
                tracing::warn!("frame plan: {why}");
            }
            started.is_ok()
        }
        "record" => {
            crate::passrec::ask(value == "on");
            true
        }
        _ => false,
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
}
