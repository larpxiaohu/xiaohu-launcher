//! What the brain did in which frame, for those who measure it: the present
//! trace (`crate::present_trace`) and the picture recorder
//! (`crate::refl_record`). Nothing here decides anything.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! Two counts of frames meet here. `begun` is the render thread's own
//! (`crate::turns`): a frame is recorded under one number from its begin to
//! its end, and whether the brain was on and who rested belongs to it. The
//! title's presents have another count, which moves on the submit thread while
//! the next frame is recorded already; a recording that went by it had its
//! depth and its picture a frame apart. [`presented`] ties the two together
//! where a present's own inputs are at hand.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Frames kept: many more than are ever under way.
const KEPT: usize = 64;
/// A bit each for the work that may rest (`crate::turns::Rest`).
pub const REST_BITS: u32 = 20;
const ON: u64 = 1 << 32;

/// By `begun` modulo the length: the number in the low 32 bits (0: none),
/// [`ON`], and who rested above it.
static MARKS: [AtomicU64; KEPT] = [const { AtomicU64::new(0) }; KEPT];
/// By the present's number modulo the length: that number in the low 32 bits,
/// `begun` in the high ones.
static PRESENTS: [AtomicU64; KEPT] = [const { AtomicU64::new(0) }; KEPT];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    /// Something may rest in it: the brain is on, has reason to act and no
    /// guard holds it. (Not merely switched on: the tests of the picture and
    /// of cutscenes sort the frames by this.)
    pub on: bool,
    /// Who rests in it: a bit each.
    pub rest: u32,
}

const fn packed(begun: u64, mark: Mark) -> u64 {
    let rest = (mark.rest & ((1 << REST_BITS) - 1)) as u64;
    let on = if mark.on { ON } else { 0 };
    (begun & 0xffff_ffff) | on | (rest << 33)
}

/// What held of a word of [`MARKS`] if it is `begun`'s.
const fn unpacked(word: u64, begun: u64) -> Option<Mark> {
    if begun == 0 || word & 0xffff_ffff != begun & 0xffff_ffff {
        return None;
    }
    Some(Mark { on: word & ON != 0, rest: (word >> 33) as u32 })
}

/// The render thread has settled frame `begun`: whether anything may rest in
/// it ([`Mark::on`]) and who does. Once a frame, before anything of it is recorded.
pub fn set(begun: u64, on: bool, rest: u32) {
    MARKS[(begun % KEPT as u64) as usize].store(packed(begun, Mark { on, rest }), Relaxed);
}

/// Behind [`set`], on the same thread: draws may be left out of frame `begun`
/// too (`crate::unseen`), so it counts as [`Mark::on`] whether or not work rests.
pub(crate) fn set_on(begun: u64) {
    let mark = &MARKS[(begun % KEPT as u64) as usize];
    let word = mark.load(Relaxed);
    if unpacked(word, begun).is_some() {
        mark.store(word | ON, Relaxed);
    }
}

/// What [`set`] was told of frame `begun`; nothing said: off, nobody.
pub(crate) fn of(begun: u64) -> Mark {
    unpacked(MARKS[(begun % KEPT as u64) as usize].load(Relaxed), begun).unwrap_or_default()
}

/// The title's present `frame` shows what was recorded as `begun` (0: not
/// known).
pub(crate) fn presented(frame: u64, begun: u64) {
    PRESENTS[(frame % KEPT as u64) as usize].store((frame & 0xffff_ffff) | (begun << 32), Relaxed);
}

/// The `begun` of the title's present `frame`; 0: not known.
pub(crate) fn begun_of(frame: u64) -> u64 {
    let word = PRESENTS[(frame % KEPT as u64) as usize].load(Relaxed);
    if frame != 0 && word & 0xffff_ffff == frame & 0xffff_ffff { word >> 32 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_with_draws_left_out_counts_as_on() {
        // (Numbers no other test uses.)
        set(7_000_050, false, 0b10);
        set_on(7_000_050);
        assert_eq!(of(7_000_050), Mark { on: true, rest: 0b10 });
        // One that nobody settled stays as it is.
        set_on(7_000_051);
        assert_eq!(of(7_000_051), Mark::default());
    }

    #[test]
    fn a_mark_is_of_its_own_frame_only() {
        let mark = Mark { on: true, rest: 0b1010 };
        let word = packed(70, mark);
        assert_eq!(unpacked(word, 70), Some(mark));
        assert_eq!(unpacked(word, 70 + KEPT as u64), None, "its place, another frame");
        assert_eq!(unpacked(0, 0), None);
        assert_eq!(unpacked(packed(5, Mark::default()), 5), Some(Mark::default()));
        // What is over the bits does not run into anything else.
        let all = packed(9, Mark { on: false, rest: u32::MAX });
        assert_eq!(unpacked(all, 9), Some(Mark { on: false, rest: (1 << REST_BITS) - 1 }));
    }

    /// (One test for both arrays: they are the process's.)
    #[test]
    fn a_present_leads_to_what_rested_in_it() {
        set(900_001, true, 0b100);
        presented(870_000, 900_001);
        assert_eq!(begun_of(870_000), 900_001);
        assert_eq!(of(begun_of(870_000)), Mark { on: true, rest: 0b100 });
        assert_eq!(begun_of(870_000 + KEPT as u64), 0, "not told of");
        assert_eq!(of(0), Mark::default());
        assert_eq!(of(900_001 + KEPT as u64), Mark::default());
    }
}
