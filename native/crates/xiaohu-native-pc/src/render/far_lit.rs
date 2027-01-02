//! Without ray tracing, the far lights' five ray-traced shadow passes are replaced by filling their mask with 255 (`XIAOHU_NATIVE_PC_FAR_LIT=1`; off until it
//! is measured and looked at).
//!
//! In front of these five passes, `CS_ShadowUnifiedClearRaster` (`0c028454b58543f0`) writes the whole mask at table 1, entry 10 (`R16_UINT`, format 57; low
//! byte 255 = lit, bits 8 to 11 the count of frames, bit 13 a mark) with 255 or 0 in every frame, and the sun's tiles read it at table 0, entry 55 (`+0x6e0`).
//! The water reads it too (`CS_Classification_Water`, and the light in its depth). All of them take the low byte alone where no mark is set, as a mean of four points.
//! Leaving the passes out alone would leave 0 there when the clear writes 0. Here [`Step::First`] fills the whole mask with 255, and [`Step::Later`] and
//! [`Step::Depth`] (whose half-size depth only weighs those four points, which all say 255) are left out for the rest of that frame on the same thread.
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::light;
use crate::engine::parts::FAR_LIT;

/// `CS_RTDistantShadowTrace32_Tiled`.
const FIRST: u64 = 0xa1b2_0bc4_7e3c_9597;
/// `CS_RTDistantShadowTraceTemporalUpsample4X32_Tiled`, `..LeakPlug32_Tiled`, `..LeakPlugTemporalUpsample4X32_Tiled`.
const LATER: [u64; 3] = [0x1782_9ac7_1aab_4e8d, 0xe8c9_6235_8d86_2e3f, 0xafee_a48b_bb99_13ad];
/// `CS_RTDistantShadowCopyDepthHalfRes`.
const DEPTH: u64 = 0xd2f4_f8e0_e261_0d8c;

/// Where [`FIRST`] has the mask it writes, its format (`DXGI_FORMAT_R16_UINT`), and the whole number meaning lit.
pub(super) const MASK: (u8, u32) = (1, 10);
pub(super) const MASK_FORMAT: u32 = 57;
pub(super) const LIT: u32 = 255;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    First,
    Later,
    Depth,
}

thread_local! {
    /// The frame in which this thread filled the mask on [`Step::First`].
    static FILLED: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Passes left out since the last line, and times [`Step::First`] could not fill the mask (the title's program ran).
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);
static MISSED: AtomicU64 = AtomicU64::new(0);

/// Which of the five a compute program is.
#[inline]
pub(super) fn of(hash: u64) -> Option<Step> {
    match hash {
        FIRST => Some(Step::First),
        h if LATER.contains(&h) => Some(Step::Later),
        DEPTH => Some(Step::Depth),
        _ => None,
    }
}

/// Whether they rest now. Asks the part first and `rays()` last so off costs no more than the question.
pub(super) fn rests() -> bool {
    chosen(|| FAR_LIT.on(), light::rays)
}

fn chosen(wanted: impl FnOnce() -> bool, rays: impl FnOnce() -> bool) -> bool {
    wanted() && !rays()
}

/// Records that this thread filled the mask in `frame`.
pub(super) fn note_filled(frame: u64) {
    FILLED.with(|f| f.set(Some(frame)));
}

/// Whether this thread filled the mask in `frame`.
pub(super) fn was_filled(frame: u64) -> bool {
    FILLED.with(|f| f.get() == Some(frame))
}

/// A pass was left out (`true`), or [`Step::First`] could not fill its mask (`false`).
pub(super) fn counts(left_out: bool) {
    let of = if left_out { &LEFT_OUT } else { &MISSED };
    of.fetch_add(1, Relaxed);
}

/// For the log: since the last time.
pub(super) fn line() -> Option<String> {
    said(LEFT_OUT.swap(0, Relaxed), MISSED.swap(0, Relaxed))
}

fn said(left_out: u64, missed: u64) -> Option<String> {
    (left_out + missed > 0).then(|| {
        format!("the far lights' shadows without rays: {left_out} passes left out, {missed} could not fill the mask (XIAOHU_NATIVE_PC_FAR_LIT=0: not)")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_five_programs_are_meant() {
        assert_eq!(of(0xa1b2_0bc4_7e3c_9597), Some(Step::First));
        for hash in [0x1782_9ac7_1aab_4e8d, 0xe8c9_6235_8d86_2e3f, 0xafee_a48b_bb99_13ad] {
            assert_eq!(of(hash), Some(Step::Later), "{hash:016x}");
        }
        assert_eq!(of(0xd2f4_f8e0_e261_0d8c), Some(Step::Depth));
        // Other ray-traced shadow passes and unknown ones stay untouched.
        for other in [0x0873_f80d_d84a_3c5c, 0x559d_9f01_84e1_5fe3, 0x32ed_072b_9f84_5048, 0x0c02_8454_b585_43f0, 0] {
            assert_eq!(of(other), None, "{other:016x}");
        }
    }

    #[test]
    fn they_rest_only_when_wanted_and_without_rays() {
        assert!(chosen(|| true, || false));
        assert!(!chosen(|| true, || true), "rays on");
        assert!(!chosen(|| false, || unreachable!("off asks nothing of rays")));
    }

    #[test]
    fn the_line_comes_only_if_there_is_something_to_say() {
        assert_eq!(said(0, 0), None);
        assert!(said(150, 0).unwrap().contains("150 passes left out, 0 could not fill the mask"));
        assert!(said(0, 2).unwrap().contains("2 could not fill the mask"));
    }
}
