//! How many cells of the title's light caches have their turn in a frame
//! (`XIAOHU_LIGHT_CACHE_HZ`, default off).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! What the title does (read from its programs): its two world-space light
//! caches are renewed by turns. A schedule program (`CS_IrradianceCache_Schedule`,
//! `29cb081b31c4db70`, for the points the rays hit; `CS_Primary_Schedule`,
//! `321cc098721d9ca3`, for the surfaces seen) runs twice a frame, once for the
//! cells to trace again and once for those to shade again, and takes the
//! oldest [`BUDGET`] cells of its list. New cells, and cells 255 frames old,
//! are taken besides. The budget is a root constant and the same in every
//! frame: on the console that is 30 times a second, here as often as the
//! frame rate, so at 47 frames the caches turn over 1.6 times as fast as they
//! were made to, and the shading of those cells costs that much more a second.
//!
//! With a rate set, the budget of a frame is the title's times the length of
//! the frame: the cells renewed in a SECOND are those of the title at that
//! frame rate. The programs, their lists and every pass after them are the
//! same. The check that finds changed light still looks at every cell in every
//! frame, so a lamp switched on is seen as soon as before.
//!
//! The surfaces' cache has about 2,100 cells in use, a tenth of the other's,
//! but each holds 256 hits, not 64. Its lists are short (64 entries at most in
//! a recorded frame) and never reach the budget, whatever the rate makes of it.
//! So it has a limit of its own (`XIAOHU_LIGHT_CACHE_SURFACE_CELLS`, default
//! off): at 24 cells of each kind a frame every cell has its turn in about 90
//! frames. What is over the limit waits on the list and is taken outside the
//! budget at the age of 255 frames, by the title's own rule.
//!
//! No frame is lighter than its neighbours for it, so it takes no turn in
//! `crate::turns`; it only follows that module's half second of full rate
//! behind a cut or a load.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The title's budget: cells of one kind of work a frame.
pub(crate) const BUDGET: u32 = 256;
/// Never fewer. The larger cache has about 20,000 cells in use: at 96 a frame
/// each has its turn in about 210 frames, before the title takes it for its
/// age (255) outside the budget.
const LEAST: u32 = 96;
/// Frames of the title's own budget at the start and after a long frame (a
/// load, a cut): the caches fill as they always did.
const SETTLE: u32 = 60;
/// A frame this long is no frame rate.
const LONG_US: u64 = 250_000;

/// The least the surfaces' cache can be limited to: its cells in use come
/// round in well under 255 frames.
pub const LEAST_SURFACES: u32 = 24;

/// The schedule of the surfaces' cache.
const SURFACES: &str = "321cc098721d9ca3";

/// Whether the program chooses the cells whose turn it is.
fn is_schedule(hash: &str) -> bool {
    matches!(hash, "29cb081b31c4db70" | SURFACES)
}

/// Reads the switch: the frame rate whose turnover the caches keep, 20 to 120.
/// Nothing, `0`, `off` or anything else leaves the title as it is.
fn parse_hz(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|hz| (20..=120).contains(hz))
}

/// The rate in force, if any: the one asked for, or a lower one of the load
/// governor's.
fn hz() -> Option<u32> {
    crate::load_governor::rate(crate::load_governor::Work::LightCache, asked_hz())
}

/// The rate asked for, if any. Read once.
fn asked_hz() -> Option<u32> {
    static HZ: OnceLock<Option<u32>> = OnceLock::new();
    *HZ.get_or_init(|| {
        let names = ["XIAOHU_LIGHT_CACHE_HZ", "VICTORY_LIGHT_CACHE_HZ"];
        let hz = xiaohu_core::console_pace::said(&names, xiaohu_core::console_pace::HZ).and_then(|v| parse_hz(&v));
        if let Some(hz) = hz {
            tracing::info!(hz, "light caches: as many cells by turns a second as at this frame rate (XIAOHU_LIGHT_CACHE_HZ)");
        }
        hz
    })
}

/// What the limit's switch says: not read yet, nothing (then as the brain
/// says), off, or the cells.
const UNREAD: u32 = 0;
const UNSAID: u32 = 1;
const OFF: u32 = 2;
static SURFACE_CELLS: AtomicU32 = AtomicU32::new(UNREAD);

fn parse_cells(raw: &str) -> u32 {
    raw.trim().parse::<u32>().ok().filter(|cells| (LEAST_SURFACES..BUDGET).contains(cells)).unwrap_or(OFF)
}

/// Sets the limit of the surfaces' cache, on any frame: [`LEAST_SURFACES`] to
/// 255 cells, 0 off. False for anything else.
pub fn ask_surface_cells(cells: u32) -> bool {
    if cells != 0 && !(LEAST_SURFACES..BUDGET).contains(&cells) {
        return false;
    }
    if cells != 0 {
        crate::moment::want();
    }
    SURFACE_CELLS.store(if cells == 0 { OFF } else { cells }, Relaxed);
    tracing::info!(
        cells,
        "light caches: most cells of the surfaces' cache by turns in a frame, 0: the title's (XIAOHU_LIGHT_CACHE_SURFACE_CELLS)"
    );
    true
}

/// The limit in force, if any.
fn surface_cells() -> Option<u32> {
    let said = match SURFACE_CELLS.load(Relaxed) {
        UNREAD => {
            let raw = ["XIAOHU_LIGHT_CACHE_SURFACE_CELLS", "VICTORY_LIGHT_CACHE_SURFACE_CELLS"]
                .iter()
                .filter_map(|name| std::env::var(name).ok())
                .find(|value| !value.trim().is_empty());
            let read = raw.as_deref().map_or(UNSAID, parse_cells);
            if SURFACE_CELLS.compare_exchange(UNREAD, read, Relaxed, Relaxed).is_ok() && read > OFF {
                crate::moment::want();
                tracing::info!(
                    cells = read,
                    "light caches: most cells of the surfaces' cache by turns in a frame (XIAOHU_LIGHT_CACHE_SURFACE_CELLS)"
                );
            }
            SURFACE_CELLS.load(Relaxed)
        }
        said => said,
    };
    limit_of(said, crate::rests::follows())
}

fn limit_of(said: u32, follows: bool) -> Option<u32> {
    match said {
        UNREAD | OFF => None,
        UNSAID => follows.then_some(LEAST_SURFACES),
        cells => Some(cells),
    }
}

/// Where the budget stands among the root constants: slot and place. The word
/// before it says which list the cells go to, a small number. None unless
/// there is exactly one such place.
pub(crate) fn budget_at<'a>(roots: impl Iterator<Item = &'a [u32]>) -> Option<(u32, u32)> {
    let mut found = None;
    for (slot, words) in roots.enumerate() {
        for (i, pair) in words.windows(2).enumerate() {
            if pair[0] < 32 && pair[1] == BUDGET {
                if found.is_some() {
                    return None;
                }
                found = Some((slot as u32, i as u32 + 1));
            }
        }
    }
    found
}

/// Frames a list may be translated behind the newest one; a count further back
/// has started anew.
const LATE_MOST: u64 = 4;

/// The length of a frame, smoothed.
#[derive(Debug)]
struct Pace {
    /// The last frame seen and when, in microseconds.
    last: Option<(u64, u64)>,
    frame_us: u64,
    /// Frames seen in a row since the start or a long one.
    steady: u32,
}

impl Pace {
    const fn new() -> Self {
        Self { last: None, frame_us: 0, steady: 0 }
    }

    /// The budget for a schedule recorded at `now_us` for `frame`.
    fn budget(&mut self, frame: u64, now_us: u64, hz: u32) -> u32 {
        match self.last {
            Some((last, _)) if last == frame => {}
            // A list translated later than it was recorded: its frame has been
            // measured. (`XIAOHU_THIN_LISTS`; otherwise the count never goes
            // back.)
            Some((last, _)) if frame < last && last - frame <= LATE_MOST => {}
            Some((last, at)) if frame > last => {
                let took = now_us.saturating_sub(at) / (frame - last);
                self.last = Some((frame, now_us));
                if took >= LONG_US {
                    self.frame_us = 0;
                    self.steady = 0;
                } else {
                    self.frame_us = if self.frame_us == 0 { took } else { (self.frame_us * 15 + took) / 16 };
                    self.steady = self.steady.saturating_add(1);
                }
            }
            _ => {
                self.last = Some((frame, now_us));
                self.frame_us = 0;
                self.steady = 0;
            }
        }
        if !self.settled() {
            return BUDGET;
        }
        let cells = (u64::from(BUDGET) * u64::from(hz) * self.frame_us).div_ceil(1_000_000);
        cells.clamp(u64::from(LEAST), u64::from(BUDGET)) as u32
    }

    /// Whether the caches had time to fill.
    fn settled(&self) -> bool {
        self.steady >= SETTLE
    }
}

/// The cells of each kind the program `hash` may choose in a frame recorded
/// now; None if it is no schedule or nothing is asked for.
pub(crate) fn cells_for(hash: &str) -> Option<u32> {
    if !is_schedule(hash) {
        return None;
    }
    let limit = if hash == SURFACES { surface_cells() } else { None };
    match hz() {
        None if limit.is_none() => None,
        hz => Some(budget(hz, limit)),
    }
}

/// A rate no frame is too short for: the title's budget in each.
const EVERY_FRAME: u32 = 1_000_000;

/// The budget for a schedule recorded now.
fn budget(hz: Option<u32>, limit: Option<u32>) -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    static PACE: Mutex<Pace> = Mutex::new(Pace::new());
    let now_us = START.get_or_init(Instant::now).elapsed().as_micros() as u64;
    let mut pace = PACE.lock().unwrap_or_else(|e| e.into_inner());
    let cells = pace.budget(crate::frame::current(), now_us, hz.unwrap_or(EVERY_FRAME));
    let limit = limit.filter(|_| pace.settled());
    drop(pace);
    if crate::turns::full_rate() {
        return BUDGET;
    }
    match limit {
        Some(limit) if crate::rests::open() => cells.min(limit),
        _ => cells,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(frame_us: u64, frames: u64, hz: u32) -> u32 {
        let mut pace = Pace::new();
        (0..frames).fold(BUDGET, |_, i| pace.budget(i, i * frame_us, hz))
    }

    #[test]
    fn the_switch_takes_a_rate_only() {
        assert_eq!(parse_hz(" 30 "), Some(30));
        for off in ["", "0", "off", "1", "19", "121", "-30", "30.5"] {
            assert_eq!(parse_hz(off), None, "{off}");
        }
    }

    #[test]
    fn the_cells_a_second_are_those_of_the_rate() {
        // 47 frames a second: 256 * 30 / 47.
        assert_eq!(after(21_277, 300, 30), 164);
        assert_eq!(after(16_667, 300, 30), 129);
        // At the rate and below it, the title's own.
        assert_eq!(after(33_334, 300, 30), BUDGET);
        assert_eq!(after(45_000, 300, 30), BUDGET);
        // Never so few that cells reach the age of 255 frames.
        assert_eq!(after(5_000, 300, 30), LEAST);
        assert!(20_000 / LEAST < 255);
    }

    #[test]
    fn the_start_and_a_load_have_the_titles_budget() {
        assert_eq!(after(20_000, 60, 30), BUDGET);
        let mut pace = Pace::new();
        for i in 0..100 {
            pace.budget(i, i * 20_000, 30);
        }
        assert!(pace.budget(100, 2_000_000, 30) < BUDGET);
        assert_eq!(pace.budget(101, 2_400_000, 30), BUDGET);
        // A count that went back starts anew.
        assert_eq!(pace.budget(5, 2_420_000, 30), BUDGET);
    }

    #[test]
    fn both_schedules_of_a_frame_get_the_same() {
        let mut pace = Pace::new();
        for i in 0..100 {
            pace.budget(i, i * 20_000, 30);
        }
        let first = pace.budget(100, 2_000_000, 30);
        assert_eq!(pace.budget(100, 2_015_000, 30), first);
    }

    #[test]
    fn a_list_of_the_frame_before_changes_nothing() {
        let mut pace = Pace::new();
        for i in 0..100 {
            pace.budget(i, i * 20_000, 30);
        }
        let now = pace.budget(100, 2_000_000, 30);
        assert!(now < BUDGET);
        assert_eq!(pace.budget(99, 2_001_000, 30), now);
        assert_eq!(pace.budget(100, 2_002_000, 30), now);
        assert_eq!(pace.budget(101, 2_020_000, 30), now, "the next frame is measured from the newest");
    }

    #[test]
    fn the_budget_is_found_only_where_it_is_sure() {
        let find = |roots: &[&[u32]]| budget_at(roots.iter().copied());
        assert_eq!(find(&[&[], &[12, 256, 18, 12, 0]]), Some((1, 1)));
        assert_eq!(find(&[&[7, 9, 17, 256], &[]]), Some((0, 3)));
        // Another budget, nothing before it, or two of them: left alone.
        assert_eq!(find(&[&[12, 128]]), None);
        assert_eq!(find(&[&[256, 1]]), None);
        assert_eq!(find(&[&[4096, 256]]), None);
        assert_eq!(find(&[&[12, 256], &[17, 256]]), None);
    }

    #[test]
    fn without_a_rate_the_budget_is_the_titles() {
        assert_eq!(after(21_277, 300, EVERY_FRAME), BUDGET);
        assert_eq!(after(4_000, 300, EVERY_FRAME), BUDGET);
    }

    #[test]
    fn the_limit_takes_a_number_of_cells_only() {
        assert_eq!(parse_cells(" 24 "), 24);
        assert_eq!(parse_cells("255"), 255);
        for off in ["0", "off", "1", "2", "23", "256", "-24", "many"] {
            assert_eq!(parse_cells(off), OFF, "{off}");
        }
        assert!(!ask_surface_cells(5) && !ask_surface_cells(256));
        // 2,112 cells in use, seen in a recorded frame.
        assert!(2_112 / LEAST_SURFACES < 255);
    }

    #[test]
    fn a_limit_set_by_hand_wins_over_the_brain() {
        assert_eq!([UNSAID, OFF, 48].map(|said| limit_of(said, false)), [None, None, Some(48)]);
        assert_eq!([UNSAID, OFF, 48].map(|said| limit_of(said, true)), [Some(LEAST_SURFACES), None, Some(48)]);
    }

    #[test]
    fn only_the_two_schedules_are_meant() {
        assert!(is_schedule("29cb081b31c4db70") && is_schedule("321cc098721d9ca3"));
        assert!(!is_schedule("a53a7977fe762268"));
    }
}
