//! One long group ahead of the short ones it stands behind
//! (`XIAOHU_LONG_FIRST`, default off, live).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! What the title does: it shades the hits of its probe rays with one indirect
//! dispatch a material, some 130 in a row with no barrier among them, always in
//! the same order. One of them, [`LONG`], stands near the end of the row and is
//! often a single group that runs 90 us, most of that alone: every other core
//! is empty and the barrier behind the row waits for it (75 to 90 us in each
//! frame measured by day, 26 Dec 2026).
//!
//! What this does: at the row's first dispatch ([`HEAD`] straight behind
//! [`BEFORE`]) the title's list goes on in a new host list, as at a wait
//! (`crate::list` `cut`). When [`LONG`] comes, it alone is recorded into one more
//! host list, which is put between the two. So it starts with the row and the
//! row covers it.
//!
//! Why it is the same picture: D3D12 gives dispatches with no barrier between
//! them no order, so the title cannot count on one. The dispatch is moved
//! only if nothing but indirect dispatches was recorded since the row began: no
//! barrier of the title's or of ours, no copy, no draw, no value write, no
//! query. Else it stays where it is. Its bindings are those of its own place.

use crate::twin_late::Live;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `CS_ResolveScreenSpace`: the last dispatch ahead of the row.
const BEFORE: &str = "130d3d04172e5456";
/// The row's first material.
const HEAD: &str = "20117840e7be70c8";
/// The material whose group runs long.
const LONG: &str = "d0130073bb6f7a7d";

/// What a program is to the row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Role {
    #[default]
    Other,
    Before,
    Head,
    Long,
}

pub(crate) fn role(hash: &str) -> Role {
    match hash {
        BEFORE => Role::Before,
        HEAD => Role::Head,
        LONG => Role::Long,
        _ => Role::Other,
    }
}

static ON: Live = Live::new();

/// Once, when the host device is made.
pub(crate) fn init() {
    ON.init(
        "XIAOHU_LONG_FIRST",
        "VICTORY_LONG_FIRST",
        "hit shading: the material whose group runs longest starts first",
    );
}

/// `XIAOHU_AT` (`crate::frameplan`), `long_first`: 0 or 1.
pub(crate) fn ask(value: &str) -> bool {
    let Ok(on @ 0..=1) = value.parse::<u8>() else { return false };
    ON.ask(on == 1);
    true
}

#[inline]
pub(crate) fn on() -> bool {
    ON.on()
}

static MOVED: AtomicU64 = AtomicU64::new(0);
static KEPT: AtomicU64 = AtomicU64::new(0);

/// Counts a long dispatch put first (`moved`) or left in its place, and says
/// so at the first of each and at every doubling.
pub(crate) fn count(moved: bool) {
    let n = if moved { &MOVED } else { &KEPT }.fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::debug!(moved = MOVED.load(Relaxed), kept = KEPT.load(Relaxed), "hit shading: long material first (XIAOHU_LONG_FIRST)");
    }
    if moved && n == 1 {
        tracing::info!("hit shading: the long material starts first (XIAOHU_LONG_FIRST)");
    }
}

/// Where a title list stands in the row.
#[derive(Debug, Default)]
pub(crate) struct Row {
    /// The last indirect dispatch was [`BEFORE`], and only a value write came
    /// since. Not cleared by other work: [`HEAD`] behind it opens the row anyway,
    /// and an open row is what is checked.
    pub(crate) before: bool,
    /// Only indirect dispatches since the row began.
    pub(crate) open: std::sync::atomic::AtomicBool,
    /// The host lists before the row, and the one the row is in.
    pub(crate) at: (usize, usize),
}

impl Row {
    /// Something else is recorded, or the list begins anew.
    #[inline]
    pub(crate) fn end(&self) {
        self.open.store(false, Relaxed);
    }

    /// Whether the row that began behind `earlier` lists in the host list at
    /// `host` is still open.
    pub(crate) fn holds(&self, earlier: usize, host: usize) -> bool {
        self.open.load(Relaxed) && self.at == (earlier, host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_ends_with_other_work_and_with_its_list() {
        let mut row = Row::default();
        assert!(!row.holds(0, 0));
        row.at = (1, 0x40);
        row.open.store(true, Relaxed);
        assert!(row.holds(1, 0x40));
        assert!(!row.holds(2, 0x40), "cut since");
        assert!(!row.holds(1, 0x80), "another host list");
        row.end();
        assert!(!row.holds(1, 0x40));
    }

    #[test]
    fn roles_are_three_different_programs() {
        assert_eq!([BEFORE, HEAD, LONG].map(role), [Role::Before, Role::Head, Role::Long]);
        assert_eq!(role("2bf91065944bcff4"), Role::Other);
    }
}
