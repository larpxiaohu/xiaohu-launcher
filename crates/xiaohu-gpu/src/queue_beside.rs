//! `XIAOHU_QUEUE_BESIDE=1`: the title's compute beside its draws, without the
//! waits between the two host queues that are the layer's own.
//!
//! The switch takes the title's async compute (`xiaohu_core::queue_beside`)
//! and the native compute queue (`crate::queues::native_compute_queue`), and
//! leaves out three kinds of waits ([`PARTS`]):
//!
//! - [`SENDS`]: a send of the layer's on the graphics queue waited for every
//!   compute flight in the air; now for those that name what it writes
//!   (`crate::queues::narrow_sends`), and for all only where it moves a texture
//!   that programs may read already;
//! - [`TITLE`]: a texture of the title's that both queues use, one writing it:
//!   the title orders those by its fences, which the layer keeps, as on the
//!   console. The layer waited besides, for a later point than the title asked
//!   (`crate::host` `meet`). Every reason of the layer's own still orders, and
//!   so do its own textures;
//! - [`BRIDGES`]: a compute submission whose last list had to run on the
//!   graphics queue ends in a signal of the compute queue, behind a wait for
//!   the graphics queue. The graphics queue waited for that signal with
//!   nothing left to run, to and fro ([`Covers`]).
//!
//! A fourth, [`RANGES`], does for ranges of host copies what [`TITLE`] does for
//! textures. It is only taken when asked for: what the lists read there may be
//! a refresh of the layer's own.
//!
//! The parts are thrown while the game runs by `queue_beside=` in `XIAOHU_AT`:
//! `0` to `15` (the sum of the parts) or `one`, where the title's compute runs
//! on the graphics queue in the order it is submitted: the same lists and the
//! same draws without the second queue.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};

pub(crate) const SENDS: u8 = 1;
pub(crate) const TITLE: u8 = 2;
pub(crate) const BRIDGES: u8 = 4;
pub(crate) const RANGES: u8 = 8;
/// What `XIAOHU_QUEUE_BESIDE=1` begins with.
const PARTS: u8 = SENDS | TITLE | BRIDGES;
const ALL: u8 = PARTS | RANGES;
/// Everything on the graphics queue.
const ONE: u8 = 16;

static NOW: AtomicU8 = AtomicU8::new(PARTS);
/// How many submissions from now on go behind everything of the other queue:
/// the title's compute has changed its queue, and its own order must hold
/// across the change.
static JOINS: AtomicU32 = AtomicU32::new(0);
const JOINED: u32 = 64;

/// The native compute queue is there by this switch.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::queue_beside::asked().is_some() && crate::queues::native_compute_queue()
    })
}

pub(crate) fn part(part: u8) -> bool {
    on() && has(NOW.load(Relaxed), part)
}

fn has(now: u8, part: u8) -> bool {
    now & ONE == 0 && now & part != 0
}

/// The title's compute goes to the graphics queue now.
pub(crate) fn one() -> bool {
    on() && NOW.load(SeqCst) & ONE != 0
}

fn word(value: &str) -> Option<u8> {
    match value {
        "one" => Some(ONE),
        _ => value.parse::<u8>().ok().filter(|v| *v <= ALL),
    }
}

/// `now` with what `what=value` of `XIAOHU_AT` asks; `None`: not a value of it.
fn asked(now: u8, what: &str, value: &str) -> Option<u8> {
    let bit = match what {
        "queue_beside" => return word(value),
        "queue_sends" => SENDS,
        "queue_title" => TITLE,
        "queue_empty" => BRIDGES,
        "queue_ranges" => RANGES,
        "queue_one" => ONE,
        _ => return None,
    };
    match value {
        "1" => Some(now | bit),
        "0" => Some(now & !bit),
        _ => None,
    }
}

/// `queue_beside=` of `XIAOHU_AT`, or one part alone (`queue_sends`, `queue_title`,
/// `queue_empty`, `queue_ranges`) or `queue_one`, each `1` or `0`.
pub(crate) fn ask(what: &str, value: &str) -> bool {
    let Some(now) = asked(NOW.load(SeqCst), what, value).filter(|_| on()) else {
        return false;
    };
    // Before the word: a submission that sees the new queue sees the joins.
    JOINS.store(JOINED, SeqCst);
    NOW.store(now, SeqCst);
    true
}

/// Whether this submission goes behind everything of the other queue.
pub(crate) fn join() -> bool {
    on() && JOINS
        .fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

/// Which work the values of the compute queue's fence stand for. A value
/// signalled with nothing but waits since the one before stands for no work of
/// its own: who is behind the work, and behind what those waits were for, is
/// behind the value.
#[derive(Default)]
pub(crate) struct Covers {
    /// Work went to the queue, or a wait for something other than the graphics
    /// queue or the copy queue, since the last signal.
    worked: bool,
    /// The value behind the last work.
    last: u64,
    /// Values that stand for no work, with the one that does.
    empty: VecDeque<(u64, u64)>,
}

impl Covers {
    const KEPT: usize = 64;

    pub(crate) fn worked(&mut self) {
        self.worked = true;
    }

    pub(crate) fn signalled(&mut self, value: u64) {
        if std::mem::take(&mut self.worked) {
            self.last = value;
            return;
        }
        if self.empty.len() == Self::KEPT {
            self.empty.pop_front();
        }
        self.empty.push_back((value, self.last));
    }

    /// The value the graphics queue has to wait for to be behind `value`.
    pub(crate) fn needed(&self, value: u64) -> u64 {
        self.empty
            .iter()
            .rev()
            .find(|(v, _)| *v == value)
            .map_or(value, |(_, last)| *last)
    }
}

const WHYS: usize = crate::queues::WHY_HANDOFF + 1;
static WAITS: [[AtomicU64; WHYS]; 2] = [const { [const { AtomicU64::new(0) }; WHYS] }; 2];
/// Waits left out by [`Covers`].
static SPARED: AtomicU64 = AtomicU64::new(0);
/// Calls with lists of a compute submission, by the queue they ran on.
static CALLS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(crate) fn waited(queue: usize, why: usize) {
    if crate::queues::native_compute_queue() {
        WAITS[queue][why].fetch_add(1, Relaxed);
    }
}

pub(crate) fn spared() {
    SPARED.fetch_add(1, Relaxed);
}

pub(crate) fn ran(queue: usize) {
    CALLS[queue].fetch_add(1, Relaxed);
}

/// What the queues waited for since the last line, over `frames`, where the
/// title's compute may run on a compute queue.
pub(crate) fn line(frames: usize) -> Option<String> {
    use crate::queues::{COMPUTE, GRAPHICS};
    if !crate::queues::native_compute_queue() || frames == 0 {
        return None;
    }
    let per = |n: &AtomicU64| n.swap(0, Relaxed) as f64 / frames as f64;
    let waits = |queue: usize| {
        [
            "title",
            "shared",
            "send",
            "untold",
            "setup",
            "fetch",
            "list type",
        ]
        .iter()
        .zip(&WAITS[queue])
        .map(|(name, n)| format!("{name} {:.2}", per(n)))
        .collect::<Vec<_>>()
        .join(", ")
    };
    let how = match NOW.load(Relaxed) {
        _ if !on() => "off".to_owned(),
        now if now & ONE != 0 => "one".to_owned(),
        parts => parts.to_string(),
    };
    Some(format!(
        "host queues: waits per frame over {frames} frames (XIAOHU_QUEUE_BESIDE {how}): graphics for compute: {}; compute \
         for graphics: {}; waits for an empty stretch left out {:.2}; calls with a compute submission's lists: on the \
         compute queue {:.2}, on the graphics queue {:.2}",
        waits(GRAPHICS),
        waits(COMPUTE),
        per(&SPARED),
        per(&CALLS[COMPUTE]),
        per(&CALLS[GRAPHICS]),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_unless_asked() {
        assert!(!on() && !one() && !join() && !part(SENDS));
        assert!(!ask("queue_beside", "7"));
        assert!(line(100).is_none());
    }

    #[test]
    fn words_are_the_parts_or_one_queue() {
        assert_eq!(word("0"), Some(0));
        assert_eq!(word("7"), Some(PARTS));
        assert_eq!(word("one"), Some(ONE));
        assert_eq!(word("15"), Some(ALL));
        assert_eq!(word("16"), None);
        assert_eq!(word("on"), None);
        assert!(has(PARTS, SENDS) && has(PARTS, TITLE) && has(PARTS, BRIDGES));
        assert!(has(TITLE, TITLE) && !has(TITLE, BRIDGES) && !has(0, SENDS));
        assert!(!has(ONE | PARTS, SENDS) && !has(PARTS, RANGES));
    }

    #[test]
    fn one_part_is_thrown_alone() {
        assert_eq!(asked(PARTS, "queue_title", "0"), Some(SENDS | BRIDGES));
        assert_eq!(asked(PARTS, "queue_one", "1"), Some(PARTS | ONE));
        assert_eq!(asked(PARTS | ONE, "queue_one", "0"), Some(PARTS));
        assert_eq!(asked(0, "queue_ranges", "1"), Some(RANGES));
        assert_eq!(asked(0, "queue_ranges", "2"), None);
        assert_eq!(asked(0, "queue", "1"), None);
    }

    #[test]
    fn a_signal_behind_waits_alone_stands_for_the_work_before_it() {
        let mut c = Covers::default();
        // Nothing sent at all: nothing to wait for.
        c.signalled(1);
        assert_eq!(c.needed(1), 0);
        c.worked();
        c.signalled(2);
        assert_eq!(c.needed(2), 2);
        // The way back from the graphics queue, twice.
        c.signalled(3);
        c.signalled(4);
        assert_eq!((c.needed(3), c.needed(4)), (2, 2));
        c.worked();
        c.signalled(5);
        assert_eq!((c.needed(4), c.needed(5)), (2, 5));
        // Values too old to be known are waited for as they are.
        for value in 6..6 + Covers::KEPT as u64 {
            c.signalled(value);
        }
        assert_eq!((c.needed(4), c.needed(6)), (4, 5));
    }
}
