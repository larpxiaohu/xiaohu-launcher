//! While the window for a text the title asked for is open
//! (`super::super::xgameui`) the keys are that window's. It is a window of
//! this process, so the keyboard counted as the title's all the same: every
//! letter typed also walked, reloaded or opened a menu behind the window, and
//! the Enter that ended it was still down when the title went on, which took
//! it for A and could ask for the same text again. So the title gets pads at
//! rest and no keys while the window is open, as on the console, and after it
//! until every key and button is let go, [`RELEASE_MAX_US`] at most.
//!
//! The window is a plain one of Windows and knows no pad, so a player without
//! a keyboard at hand could neither answer nor close it: A is its OK (with
//! the text that stands there) and B its Cancel. Only a new press counts, not
//! the one that made the title ask.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::{A, B, KeyState, PADS, PadState, now};

/// A key that never reads as released must not take the input for good.
const RELEASE_MAX_US: u64 = 2_000_000;

struct Typing {
    /// Windows open now.
    open: AtomicU32,
    /// After the last one closed: until when a key still down is held back;
    /// 0 when none is.
    until: AtomicU64,
    /// The pads' buttons down at the last poll with a window open; all of
    /// them when one opens, so that what is down then is no new press.
    down: AtomicU32,
}

/// What new presses of `buttons` say to the window: accept, or cancel.
fn answer(buttons: u32) -> Option<bool> {
    if buttons & B != 0 {
        Some(false)
    } else {
        (buttons & A != 0).then_some(true)
    }
}

static TYPING: Typing = Typing::new();

impl Typing {
    const fn new() -> Typing {
        Typing { open: AtomicU32::new(0), until: AtomicU64::new(0), down: AtomicU32::new(0) }
    }

    /// The pads' answer to the open window, from one poll with `buttons` down.
    fn answered(&self, buttons: u32) -> Option<bool> {
        if self.open.load(Ordering::Acquire) == 0 {
            return None;
        }
        answer(buttons & !self.down.swap(buttons, Ordering::AcqRel))
    }

    fn opened(&self) {
        self.down.store(u32::MAX, Ordering::Release);
        self.open.fetch_add(1, Ordering::AcqRel);
    }

    /// `until` first: whoever sees no window open sees it.
    fn closed(&self, now: u64) {
        self.until.store(now.saturating_add(RELEASE_MAX_US), Ordering::Release);
        self.open.fetch_sub(1, Ordering::AcqRel);
    }

    fn takes_input(&self) -> bool {
        self.open.load(Ordering::Acquire) != 0 || self.until.load(Ordering::Acquire) != 0
    }

    /// One poll at `now`, with a key or button down (`held`) or none: whether
    /// the title gets nothing of it.
    fn poll(&self, held: bool, now: u64) -> bool {
        if self.open.load(Ordering::Acquire) != 0 {
            return true;
        }
        let until = self.until.load(Ordering::Acquire);
        if until == 0 {
            return false;
        }
        if held && now < until {
            return true;
        }
        // (Another window may have closed since: then its time stands.)
        let _ = self.until.compare_exchange(until, 0, Ordering::AcqRel, Ordering::Relaxed);
        false
    }
}

/// The window is open for as long as this lives.
pub(crate) struct Window(());

impl Window {
    pub(crate) fn open() -> Window {
        TYPING.opened();
        Window(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        TYPING.closed(now());
    }
}

/// Whether the title gets no input now, as of the last [`poll`].
pub(super) fn takes_input() -> bool {
    TYPING.takes_input()
}

/// One poll of the host's input: whether the title gets nothing of it.
pub(super) fn poll(pads: &[Option<PadState>; PADS], keys: &[KeyState]) -> bool {
    let buttons = pads.iter().flatten().fold(0, |all, pad| all | pad.buttons);
    if let Some(accept) = TYPING.answered(buttons) {
        crate::modules::xgameui::answer_text_entry(accept);
    }
    TYPING.poll(!keys.is_empty() || buttons != 0, now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_that_closed_the_window_does_not_reach_the_title() {
        let typing = Typing::new();
        assert!(!typing.poll(true, 10));
        typing.opened();
        assert!(typing.takes_input());
        assert!(typing.poll(true, 20) && typing.poll(false, 30));
        // Enter closed it and is still down.
        typing.closed(40);
        assert!(typing.takes_input());
        assert!(typing.poll(true, 50));
        assert!(!typing.poll(false, 60));
        assert!(!typing.takes_input());
        // Pressed again, it is the title's.
        assert!(!typing.poll(true, 70));
    }

    #[test]
    fn a_key_that_stays_down_is_held_back_for_two_seconds_at_most() {
        let typing = Typing::new();
        typing.opened();
        typing.closed(100);
        assert!(typing.poll(true, 100 + RELEASE_MAX_US - 1));
        assert!(!typing.poll(true, 100 + RELEASE_MAX_US));
        assert!(!typing.takes_input());
    }

    #[test]
    fn a_new_press_of_a_or_b_answers_the_open_window() {
        const OTHER: u32 = 1 << 20;
        let typing = Typing::new();
        // No window: A is the title's.
        assert_eq!(typing.answered(A), None);
        typing.opened();
        // The A that made the title ask is still down, then let go.
        assert_eq!(typing.answered(A), None);
        assert_eq!(typing.answered(A | OTHER), None);
        assert_eq!(typing.answered(0), None);
        assert_eq!(typing.answered(OTHER), None);
        assert_eq!(typing.answered(A | OTHER), Some(true));
        // Held on, it answers once.
        assert_eq!(typing.answered(A), None);
        assert_eq!(typing.answered(A | B), Some(false));
        typing.closed(1);
        assert_eq!(typing.answered(0), None);
        // The next window starts anew.
        typing.opened();
        assert_eq!(typing.answered(B), None);
        assert_eq!(typing.answered(0), None);
        assert_eq!(typing.answered(B), Some(false));
        // Both at once is no yes.
        assert_eq!(answer(A | B), Some(false));
    }

    #[test]
    fn a_second_window_keeps_the_input() {
        let typing = Typing::new();
        typing.opened();
        typing.opened();
        typing.closed(5);
        assert!(typing.poll(false, 6));
        typing.closed(7);
        assert!(!typing.poll(false, 8));
    }
}
