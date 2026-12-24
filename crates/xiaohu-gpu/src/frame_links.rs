//! Where a frame's submissions lie between two presents, for the line of
//! [`crate::long_frames`]: until the first of them began, the stands between
//! two, and what came behind the last one. In those stretches the title's
//! threads had nothing to send yet, or the present itself took the time.
//!
//! No clock is read here: the submission path reads one anyway where it takes
//! up and lays down its work (`crate::host`), and gives its times. A wait for
//! the card inside a submission is no stand (the line has it as such).
//!
//! Cost: a few relaxed operations a submission and a present.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// Times are `crate::host::now_us` plus one; 0: none since the last present.
struct Links {
    began: AtomicU64,
    ended: AtomicU64,
    between_us: AtomicU64,
    most_us: AtomicU64,
    /// The thread stood for the card since `ended`.
    card: AtomicBool,
    /// Since the start: from the call of a submission until its lock was held.
    ahead_us: AtomicU64,
}

/// One frame's, and the running total ahead of the lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Taken {
    began: u64,
    ended: u64,
    pub(crate) between_us: u64,
    /// The longest stand between two submissions.
    pub(crate) most_us: u64,
    pub(crate) ahead_us: u64,
}

impl Links {
    const fn new() -> Links {
        Links {
            began: AtomicU64::new(0),
            ended: AtomicU64::new(0),
            between_us: AtomicU64::new(0),
            most_us: AtomicU64::new(0),
            card: AtomicBool::new(false),
            ahead_us: AtomicU64::new(0),
        }
    }

    fn begins(&self, now: u64) {
        let ended = self.ended.load(Relaxed);
        if self.began.load(Relaxed) == 0 {
            self.began.store(now, Relaxed);
        } else if ended != 0 && !self.card.load(Relaxed) {
            let stood = now.saturating_sub(ended);
            self.between_us.fetch_add(stood, Relaxed);
            self.most_us.fetch_max(stood, Relaxed);
        }
        self.card.store(false, Relaxed);
    }

    fn ends(&self, now: u64) {
        self.ended.store(now, Relaxed);
        self.card.store(false, Relaxed);
    }

    fn take(&self) -> Taken {
        Taken {
            began: self.began.swap(0, Relaxed),
            ended: self.ended.swap(0, Relaxed),
            between_us: self.between_us.swap(0, Relaxed),
            most_us: self.most_us.swap(0, Relaxed),
            ahead_us: self.ahead_us.load(Relaxed),
        }
    }
}

impl Taken {
    /// Of the frame that was presented at `at` (`crate::host::now_us`) and took
    /// `took_us`: until its first submission began, and from the end of its
    /// last one to the present's end. 0 in a frame without one.
    pub(crate) fn ends_us(&self, at: u64, took_us: u64) -> (u64, u64) {
        let first = if self.began == 0 { 0 } else { (self.began - 1).saturating_sub(at.saturating_sub(took_us)) };
        let last = if self.ended == 0 { 0 } else { at.saturating_sub(self.ended - 1) };
        (first.min(took_us), last.min(took_us))
    }
}

static LINKS: Links = Links::new();

/// The thread that holds the submission lock takes up its work at `now`.
pub(crate) fn begins(now: u64) {
    LINKS.begins(now);
}

/// It lays it down.
pub(crate) fn ends(now: u64) {
    LINKS.ends(now);
}

/// It stood waiting for the card since.
pub(crate) fn card_stood() {
    LINKS.card.store(true, Relaxed);
}

/// A submission held the lock `us` after it was called (the sweep, if it is
/// made outside the lock, and the wait for the lock).
pub(crate) fn ahead_of_lock(us: u64) {
    LINKS.ahead_us.fetch_add(us, Relaxed);
}

/// What came since the last call; once a present.
pub(crate) fn take() -> Taken {
    LINKS.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_cut_at_its_submissions() {
        let l = Links::new();
        // The present before was done at 10,000.
        l.begins(18_001);
        l.ends(20_001);
        l.begins(27_001);
        l.ends(28_001);
        l.begins(31_001);
        l.ends(33_001);
        let t = l.take();
        assert_eq!(t.ends_us(34_000, 24_000), (8_000, 1_000));
        assert_eq!((t.between_us, t.most_us), (10_000, 7_000));
        // The next frame knows nothing of this one: no stand reaches over a present.
        l.begins(40_001);
        l.ends(41_001);
        let t = l.take();
        assert_eq!(t.ends_us(42_000, 8_000), (6_000, 1_000));
        assert_eq!((t.between_us, t.most_us), (0, 0));
    }

    #[test]
    fn a_wait_for_the_card_is_no_stand() {
        let l = Links::new();
        l.begins(1_001);
        l.ends(2_001);
        l.card.store(true, Relaxed);
        l.begins(30_001);
        l.ends(31_001);
        l.begins(35_001);
        l.ends(36_001);
        let t = l.take();
        assert_eq!((t.between_us, t.most_us), (4_000, 4_000));
    }

    #[test]
    fn a_frame_without_a_submission_has_no_ends() {
        let t = Links::new().take();
        assert_eq!(t, Taken::default());
        assert_eq!(t.ends_us(50_000, 20_000), (0, 0));
        // One that began before the last present was done, and an end stamped behind it.
        let t = Taken { began: 9_001, ended: 60_001, ..Taken::default() };
        assert_eq!(t.ends_us(50_000, 20_000), (0, 0));
    }
}
