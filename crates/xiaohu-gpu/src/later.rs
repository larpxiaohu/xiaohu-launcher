//! When a texture of the layer's own that could not be made is tried again.
//!
//! A pass that is given up for the run because its texture could not be made
//! stays off for hours over one short moment: a save that loads while the old
//! world's memory is still on the card, a new resolution whose targets are
//! made before the old ones are let go. Such a making is tried again some
//! seconds later instead ([`Later`]); what cannot work at any time (a format
//! the card lacks, a shader that does not compile) is still given up.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Frames between two tries: about ten seconds at 60 frames a second, five
/// at 120. A refused creation is a short call, so the tries cost nothing.
const AGAIN_FRAMES: u64 = 600;

/// The frame from which a making that failed is tried again (0: it did not
/// fail, or was made since).
pub(crate) struct Later(AtomicU64);

impl Later {
    pub(crate) const fn new() -> Later {
        Later(AtomicU64::new(0))
    }

    /// Whether the making is left alone at frame `now`: it failed a short
    /// while ago.
    pub(crate) fn waits(&self, now: u64) -> bool {
        now < self.0.load(Relaxed)
    }

    /// The making failed at frame `now`. True for the first failure since it
    /// last worked: the one to say.
    pub(crate) fn failed(&self, now: u64) -> bool {
        self.0.swap(now.saturating_add(AGAIN_FRAMES).max(1), Relaxed) == 0
    }

    /// It was made. True if it had failed before.
    pub(crate) fn made(&self) -> bool {
        self.0.load(Relaxed) != 0 && self.0.swap(0, Relaxed) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::{AGAIN_FRAMES, Later};

    #[test]
    fn a_failed_making_is_tried_again_and_said_once() {
        let later = Later::new();
        assert!(!later.waits(0) && !later.waits(7), "never failed");
        assert!(!later.made(), "nothing to say of a making that worked at once");
        assert!(later.failed(100), "the first failure is said");
        assert!(later.waits(100) && later.waits(99 + AGAIN_FRAMES));
        assert!(!later.waits(100 + AGAIN_FRAMES), "tried again");
        assert!(!later.failed(100 + AGAIN_FRAMES), "not said again");
        assert!(later.waits(101 + AGAIN_FRAMES));
        assert!(later.made(), "made after a failure");
        assert!(!later.waits(101 + AGAIN_FRAMES));
        assert!(later.failed(5000), "another shortage is said again");
    }
}
