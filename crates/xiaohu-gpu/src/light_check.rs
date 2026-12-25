//! How often the title looks for changed light in its two world-space light
//! caches (`XIAOHU_LIGHT_CHECK_HZ`, off: every frame, as the title does).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! The title keeps the light of cells around the camera in two caches: one for
//! the points its rays hit, one for the surfaces seen. Once a frame a check
//! (`CS_IrradCache_ShadeVerify`, `5a51983c7d66607b`, and its like for the
//! surfaces, `ba8d7e9186d13c60`) shades one stored hit of every cell in use,
//! picked at random. If the light there is no longer the stored one, the cell
//! goes on the list of cells to shade in this frame. On the console that is 30
//! looks a second at each cell; here it is as many as the frame rate.
//!
//! What the check writes (read in both programs): for a changed cell only, one
//! more on the counter of the cells to shade, the cell on that list, and its
//! own entry struck off the list of cells in use. For every other cell
//! nothing. So a check that is left out is a check that found no change: the
//! passes before and after it do their work as always (tracing and shading by
//! turns, and every new cell). Each cache keeps one value a cell and does not
//! blend it, so nothing can fade or swing between two values.
//!
//! With a rate set, a check runs at most that often a second. At or below that
//! frame rate no check is left out, and neither is one in a frame in which
//! something else rests (`crate::turns`).

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Checks a second, if a rate is in force: the one asked for, or a lower one
/// of the load governor's.
fn hz() -> Option<u32> {
    crate::load_governor::rate(crate::load_governor::Work::LightCheck, asked_hz())
}

/// Checks a second, if a rate is asked for.
fn asked_hz() -> Option<u32> {
    static HZ: OnceLock<Option<u32>> = OnceLock::new();
    *HZ.get_or_init(|| {
        let names = ["XIAOHU_LIGHT_CHECK_HZ", "VICTORY_LIGHT_CHECK_HZ"];
        let hz = xiaohu_core::console_pace::said(&names, xiaohu_core::console_pace::HZ).and_then(|v| parse_hz(&v));
        if let Some(hz) = hz {
            tracing::info!(hz, "light caches: looked over for changed light at most this often a second (XIAOHU_LIGHT_CHECK_HZ)");
        }
        hz
    })
}

/// Reads the switch: 10 to 120 a second. Anything else leaves the title as it
/// is.
fn parse_hz(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|hz| (10..=120).contains(hz))
}

/// Which cache's check the program is.
fn cache_of(hash: &str) -> Option<usize> {
    match hash {
        "5a51983c7d66607b" => Some(0),
        "ba8d7e9186d13c60" => Some(1),
        _ => None,
    }
}

/// A check may come this much early, so that a frame rate at or just above the
/// rate asked for does not lose checks to a few microseconds.
const EARLY_US: u64 = 1_500;

/// When a check is due next.
#[derive(Debug)]
struct Rate {
    due_us: u64,
}

impl Rate {
    const fn new() -> Self {
        Self { due_us: 0 }
    }

    /// [`Self::runs_now_in_turn`] with every frame its own.
    #[cfg(test)]
    fn runs_now(&mut self, now_us: u64, period_us: u64) -> bool {
        self.runs_now_in_turn(now_us, period_us, || true)
    }

    /// Whether the check runs at `now_us`, at one in `period_us` on average.
    /// One that is not due runs all the same where it `may_rest` not.
    fn runs_now_in_turn(&mut self, now_us: u64, period_us: u64, may_rest: impl FnOnce() -> bool) -> bool {
        if now_us + EARLY_US < self.due_us && may_rest() {
            return false;
        }
        // The next one counts from when this one was due, so the average is
        // the rate asked for; behind by a whole period, it counts from now.
        let next = self.due_us + period_us;
        // One that ran early does not put the next one off by more than that.
        self.due_us = if next <= now_us { now_us + period_us } else { next.min(now_us + period_us + EARLY_US) };
        true
    }
}

/// Whether the indirect dispatch of the program `hash` is a check that is not
/// due yet and is left out.
pub(crate) fn left_out(hash: &str) -> bool {
    let Some(hz) = hz() else { return false };
    let Some(cache) = cache_of(hash) else { return false };
    // Half of its cells already rest, in every frame.
    if crate::lite_cache::on() {
        return false;
    }
    static START: OnceLock<Instant> = OnceLock::new();
    static RATES: [Mutex<Rate>; 2] = [const { Mutex::new(Rate::new()) }; 2];
    let now_us = START.get_or_init(Instant::now).elapsed().as_micros() as u64;
    let out = !RATES[cache]
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .runs_now_in_turn(now_us, 1_000_000 / u64::from(hz), || crate::turns::may_rest(crate::turns::Rest::LightCheck));
    if out {
        static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
        SAID[cache].call_once(|| tracing::info!(program = hash, "light caches: a check not due was left out (first time)"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(frame_us: u64, frames: u64, hz: u64) -> Vec<bool> {
        let mut rate = Rate::new();
        (0..frames).map(|i| rate.runs_now(i * frame_us, 1_000_000 / hz)).collect()
    }

    #[test]
    fn the_switch_takes_a_rate_only() {
        assert_eq!(parse_hz(" 30 "), Some(30));
        for off in ["", "0", "off", "1", "9", "121", "-30", "30.5"] {
            assert_eq!(parse_hz(off), None, "{off}");
        }
    }

    #[test]
    fn only_the_two_checks_are_known() {
        assert_eq!(cache_of("5a51983c7d66607b"), Some(0));
        assert_eq!(cache_of("ba8d7e9186d13c60"), Some(1));
        // The shading of the cells the check found is never left out.
        assert_eq!(cache_of("a53a7977fe762268"), None);
        assert_eq!(cache_of("2fe078146e7045ff"), None);
    }

    #[test]
    fn at_45_frames_two_of_three_run_and_never_two_are_left_out() {
        let ran = runs(22_222, 900, 30);
        let n = ran.iter().filter(|r| **r).count();
        assert!((595..=610).contains(&n), "{n}");
        assert!(ran.windows(2).all(|w| w[0] || w[1]));
    }

    #[test]
    fn at_the_consoles_rate_and_below_every_frame_runs() {
        assert!(runs(33_333, 300, 30).iter().all(|r| *r));
        assert!(runs(40_000, 300, 30).iter().all(|r| *r));
    }

    #[test]
    fn half_the_frames_run_at_60_for_30() {
        let n = runs(16_667, 600, 30).iter().filter(|r| **r).count();
        assert!((295..=310).contains(&n), "{n}");
    }

    #[test]
    fn refused_its_turn_a_check_runs_and_is_never_older_than_its_period() {
        let mut rate = Rate::new();
        let (mut ran_us, mut rested) = (0, 0);
        for i in 0..900u64 {
            // Every second frame belongs to something else.
            let now = i * 21_300;
            if rate.runs_now_in_turn(now, 33_333, || i % 2 == 0) {
                ran_us = now;
            } else {
                assert_eq!(i % 2, 0);
                assert!(now - ran_us < 33_333 + EARLY_US);
                rested += 1;
            }
        }
        assert!(rested > 250, "{rested}");
    }

    #[test]
    fn after_a_pause_the_check_runs_at_once_and_does_not_catch_up() {
        let mut rate = Rate::new();
        assert!(rate.runs_now(0, 33_333));
        assert!(rate.runs_now(5_000_000, 33_333));
        assert!(!rate.runs_now(5_010_000, 33_333));
        assert!(!rate.runs_now(5_020_000, 33_333));
        assert!(rate.runs_now(5_033_000, 33_333));
    }
}
