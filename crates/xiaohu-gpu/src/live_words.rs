//! Words of `XIAOHU_AT` (`crate::frameplan`) for speed switches that change no
//! picture, made to be tried on and off by turns while someone plays.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! - `small`: eight switches that only take work away, all at once. Alone most
//!   of them save less than 0.1 ms, which no trial can tell from the scene in
//!   less than an hour.
//! - `record_first` (`XIAOHU_OPT_RECORD_PRIORITY`): the threads that record the
//!   title's lists go before its job threads.
//! - `copy_early` (`XIAOHU_COPY_PRE_SEND`): uploads go to the copy queue at the
//!   start of a submission.
//! - `staging_keep` (`XIAOHU_STAGING_KEEP`): one idle upload arena stays beside
//!   the one in use.
//! - `thin_light` and `overlap` hold off, or let go on, what
//!   `XIAOHU_THIN_LISTS=lighting` and `XIAOHU_DISPATCH_OVERLAP` have set up at
//!   the start. Without that they are not known.
//!
//! `1` is on. `0` is off, but for `small`, where it is what the switches
//! themselves say: a player's own choice stays.
//!
//! A step is taken at a present, and lists of the next frame are being recorded
//! by then. Each of these is read once for a list, a call or a submission and
//! is right in either form there, so nothing has to stand still for it.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};

/// One such switch: what was asked of it, and whether it did anything.
pub(crate) struct Word {
    /// 0: nothing; 1: off; 2: on.
    asked: AtomicU8,
    did: AtomicU64,
}

impl Word {
    const fn new() -> Word {
        Word { asked: AtomicU8::new(0), did: AtomicU64::new(0) }
    }

    fn ask(&self, on: bool) {
        self.asked.store(1 + u8::from(on), Relaxed);
    }

    /// `None`: nobody asked, the switch decides.
    #[inline]
    pub(crate) fn asked(&self) -> Option<bool> {
        match self.asked.load(Relaxed) {
            0 => None,
            asked => Some(asked == 2),
        }
    }

    #[inline]
    pub(crate) fn was_asked(&self) -> bool {
        self.asked.load(Relaxed) != 0
    }

    #[inline]
    pub(crate) fn did(&self) {
        self.did.fetch_add(1, Relaxed);
    }
}

pub(crate) static RECORD_FIRST: Word = Word::new();
pub(crate) static COPY_EARLY: Word = Word::new();
pub(crate) static THIN_LIGHT: Word = Word::new();
pub(crate) static OVERLAP: Word = Word::new();
pub(crate) static STAGING_KEEP: Word = Word::new();

/// What the switches of `small` did that have no count of their own.
static SMALL: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn small_did() {
    SMALL.fetch_add(1, Relaxed);
}

/// `small=1`: every switch of it on. `small=0`: as they are set.
fn ask_small(on: bool) {
    if !on {
        crate::gi_fill::as_set();
        crate::host::depth_copy_as_set();
        for switch in
            [&crate::twin_late::LISTS, &crate::twin_late::UPSCALE, &crate::sharpen::DIRECT, &crate::indirect::SPLIT_AS_MADE]
        {
            switch.as_set();
        }
        crate::twin_late::one_plane_as_set();
        crate::barriers::let_go::as_set();
        crate::planes::bars_as_set();
        return;
    }
    // (Its shaders are made on a thread of their own; until then the fill stays as it is.)
    if crate::gi_fill::skip_ready() {
        crate::gi_fill::ask(2);
    }
    crate::twin_late::ask_live("copies", "1");
    crate::twin_late::ask_live("split_made", "1");
    crate::planes::ask_bars_only(true);
    // Other makers' cards have not run it under the debug layer, nor has another driver than NVIDIA's own.
    if crate::host::host_vendor() == crate::hwrt_policy::NVIDIA_VENDOR_ID && !crate::host::on_wine() {
        crate::barriers::let_go::ask("1");
    }
}

/// `what=value` of `XIAOHU_AT`. False: no such word or value, or what has to be
/// set up at the start for it is not there.
pub(crate) fn ask(what: &str, value: &str) -> bool {
    let on = match value {
        "1" | "on" => true,
        "0" | "off" => false,
        _ => return false,
    };
    match what {
        "small" => ask_small(on),
        "record_first" => RECORD_FIRST.ask(on),
        "copy_early" => COPY_EARLY.ask(on),
        "staging_keep" => STAGING_KEEP.ask(on),
        "thin_light" if crate::list::phases_deferred() => THIN_LIGHT.ask(on),
        "overlap" if crate::overlap::there() => OVERLAP.ask(on),
        _ => return false,
    }
    true
}

/// Whether `what=1` would have its whole effect at once. For `small` the first
/// question begins the making of its shaders: ask before the first try, or
/// they are missing in it.
#[allow(dead_code)] // (For what tries the words while someone plays.)
pub(crate) fn ready(what: &str) -> bool {
    match what {
        "small" => crate::gi_fill::skip_ready(),
        "record_first" => cfg!(windows),
        "copy_early" => crate::perf_flags::opt_copy_batch(),
        "thin_light" => crate::list::phases_deferred(),
        "overlap" => crate::overlap::there(),
        _ => false,
    }
}

/// How often `what` did something since the start. A word whose number stands
/// still while it is on has nothing to do on this PC. That of `record_first`
/// counts threads raised, a few at each change to on.
#[allow(dead_code)] // (As [`ready`].)
pub(crate) fn did(what: &str) -> u64 {
    match what {
        "small" => SMALL.load(Relaxed) + crate::twin_late::left_out(),
        "record_first" => RECORD_FIRST.did.load(Relaxed),
        "copy_early" => COPY_EARLY.did.load(Relaxed),
        "thin_light" => THIN_LIGHT.did.load(Relaxed),
        "overlap" => OVERLAP.did.load(Relaxed),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_is_unsaid_until_it_is_asked() {
        let word = Word::new();
        assert_eq!((word.asked(), word.was_asked()), (None, false));
        word.ask(true);
        assert_eq!((word.asked(), word.was_asked()), (Some(true), true));
        word.ask(false);
        assert_eq!((word.asked(), word.was_asked()), (Some(false), true));
    }

    #[test]
    fn other_words_and_values_are_refused() {
        assert!(!ask("small", "2"));
        assert!(!ask("record_first", ""));
        assert!(!ask("nothing", "1"));
        assert!(!ready("nothing"));
        assert_eq!(did("nothing"), 0);
    }

    /// Nothing was set up at the start of the tests.
    #[test]
    fn words_that_need_a_start_are_not_known_without_it() {
        for word in ["thin_light", "overlap"] {
            assert!(!ask(word, "1"), "{word}");
            assert!(!ready(word), "{word}");
        }
        assert_eq!(THIN_LIGHT.asked(), None);
        assert_eq!(OVERLAP.asked(), None);
    }
}
