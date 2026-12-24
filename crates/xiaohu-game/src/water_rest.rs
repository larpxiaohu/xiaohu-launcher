//! How often the title works out its water while none is in the picture
//! (`XIAOHU_WATER_UNSEEN_HZ`).
//!
//! How the title does it (build 1.0.2.1, read in its code):
//! - At the start of a frame `0xF6AFE0` sets its marks for the water: there
//!   is water at all (`0x76AAAB4`), water is in the picture (`0x76AAAB6`:
//!   quads near the camera, or the answer of the occlusion queries). What
//!   draws water asks `0x4DBCD50`, which is the two together.
//! - `0xA8DDE0` is the whole of render phase 17: the ocean's waves, the
//!   disturbers and the shallow water around them, and the step that hands
//!   heights to the processor (boats, swimming, things that float). It does
//!   not ask whether water is in the picture. It leaves itself out only
//!   inside a building that shows none (`0x76AAABB`).
//! - With `0x76AAABA` set a part of the phase goes to the card's second queue
//!   and other places wait for it; then nothing is left out here.
//!
//! So while the title itself draws no water, the phase runs at a set rate,
//! and what the processor reads is at most one period older than today; 30
//! is the console's own rate. A frame that shows water always runs it.

use crate::hooks::Function;

/// Where the title works out its water, and its marks.
#[derive(Debug, Clone, Copy)]
pub struct WaterRest {
    /// `simulate(flag)`: the whole of render phase 17.
    pub simulate: Function,
    /// The code that reads the marks: offset and bytes.
    pub readers: [(usize, &'static [u8]); 2],
    /// The bytes that both say "water is in the picture".
    pub in_picture: [usize; 2],
    /// The byte that says a part of it goes to the second queue.
    pub second_queue: usize,
}

const BUILD_1021: WaterRest = WaterRest {
    // push rbx; sub rsp, 20h.
    simulate: Function {
        rva: 0xA8_DDE0,
        entry: &[0x53, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    readers: [
        // movzx eax, byte ptr [76AAAB6h]; and al, byte ptr [76AAAB4h]; ret.
        (
            0x4DB_CD50,
            &[
                0x0F, 0xB6, 0x05, 0x5F, 0xDD, 0x8E, 0x02, 0x22, 0x05, 0x57, 0xDD, 0x8E, 0x02, 0xC3,
            ],
        ),
        // mov al, byte ptr [76AAABAh]; ret.
        (0xA7_4F40, &[0x8A, 0x05, 0x74, 0x5B, 0xC3, 0x06, 0xC3]),
    ],
    in_picture: [0x76A_AAB6, 0x76A_AAB4],
    second_queue: 0x76A_AABA,
};

/// The table for the build with this BLAKE3 hash, if there is one.
pub fn build(blake3_hex: &str) -> Option<WaterRest> {
    blake3_hex
        .eq_ignore_ascii_case("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
        .then_some(BUILD_1021)
}

/// Reads the switch: runs a second while no water is in the picture, 10 to
/// 120. Nothing, `0`, `off` or anything else leaves the title as it is.
pub fn parse_hz(raw: &str) -> Option<u32> {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|hz| (10..=120).contains(hz))
}

/// A run may come this much early, so that a frame rate at or just above the
/// rate asked for does not lose every second run to a few microseconds.
const EARLY_US: u64 = 1_500;

/// When the water is due next.
#[derive(Debug, Default)]
pub struct Turn {
    due_us: u64,
}

impl Turn {
    pub const fn new() -> Self {
        Self { due_us: 0 }
    }

    /// Whether the water is worked out at `now_us`: always when it is `seen`,
    /// else once in `period_us` on average.
    pub fn runs_now(&mut self, seen: bool, now_us: u64, period_us: u64) -> bool {
        self.runs_now_in_turn(seen, now_us, period_us, || true)
    }

    /// [`Self::runs_now`], where water that is not due is worked out all the
    /// same if it `may_rest` not: something else rests in this frame.
    pub fn runs_now_in_turn(
        &mut self,
        seen: bool,
        now_us: u64,
        period_us: u64,
        may_rest: impl FnOnce() -> bool,
    ) -> bool {
        if seen {
            self.due_us = now_us + period_us;
            return true;
        }
        if now_us + EARLY_US < self.due_us && may_rest() {
            return false;
        }
        // The next one counts from when this one was due, so the average is
        // the rate asked for; behind by a whole period, it counts from now.
        let next = self.due_us + period_us;
        self.due_us = if next <= now_us {
            now_us + period_us
        } else {
            // One that ran early does not put the next one off by more than
            // that.
            next.min(now_us + period_us + EARLY_US)
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(frame_us: u64, frames: u64, hz: u32) -> Vec<bool> {
        let mut turn = Turn::new();
        (0..frames)
            .map(|i| turn.runs_now(false, i * frame_us, 1_000_000 / u64::from(hz)))
            .collect()
    }

    #[test]
    fn the_switch_takes_a_rate_only() {
        assert_eq!(parse_hz(" 30 "), Some(30));
        for off in ["", "0", "off", "1", "9", "121", "-30", "30.5"] {
            assert_eq!(parse_hz(off), None, "{off}");
        }
    }

    #[test]
    fn unseen_at_45_frames_two_of_three_run_and_never_two_are_left_out() {
        let ran = runs(22_222, 900, 30);
        let n = ran.iter().filter(|r| **r).count();
        assert!((590..=620).contains(&n), "{n}");
        assert!(ran.windows(2).all(|w| w[0] || w[1]));
    }

    #[test]
    fn at_the_consoles_rate_and_below_every_frame_runs() {
        assert!(runs(33_333, 300, 30).iter().all(|r| *r));
        assert!(runs(40_000, 300, 30).iter().all(|r| *r));
    }

    #[test]
    fn unseen_and_refused_its_turn_it_runs() {
        let mut turn = Turn::new();
        assert!((0..100).all(|i| turn.runs_now_in_turn(false, i * 5_000, 33_333, || false)));
        // The refusals have not put the next run off.
        assert!(!turn.runs_now_in_turn(false, 500_000, 33_333, || true));
        assert!(turn.runs_now_in_turn(false, 531_000, 33_333, || true));
    }

    #[test]
    fn water_in_the_picture_always_runs_and_at_once() {
        let mut turn = Turn::new();
        for i in 0..100 {
            assert!(turn.runs_now(true, i * 5_000, 100_000));
        }
        // It leaves the picture: the last run was just now.
        assert!(!turn.runs_now(false, 500_000, 100_000));
        // It comes back before the next one is due.
        assert!(turn.runs_now(true, 505_000, 100_000));
        // No frame at all for long: due, and then in turn again.
        assert!(turn.runs_now(false, 9_000_000, 100_000));
        assert!(!turn.runs_now(false, 9_020_000, 100_000));
    }

    #[test]
    fn the_marks_are_the_ones_the_titles_readers_read() {
        let t = BUILD_1021;
        // What the 32-bit displacement at `at` of a reader's code reaches.
        let reached = |reader: usize, at: usize| {
            let (rva, code) = t.readers[reader];
            let d = i32::from_le_bytes([code[at], code[at + 1], code[at + 2], code[at + 3]]);
            (rva + at + 4).wrapping_add_signed(d as isize)
        };
        assert_eq!([reached(0, 3), reached(0, 9)], t.in_picture);
        assert_eq!(reached(1, 2), t.second_queue);
    }

    #[test]
    fn the_table_is_for_the_build_the_hooks_know() {
        for known in crate::KNOWN_BUILDS {
            if let Some(t) = build(known.blake3) {
                assert!(crate::hooks::hooks(known.blake3).is_some());
                assert!(t.simulate.entry.len() >= 5);
            }
        }
        assert!(build("00").is_none());
    }
}
