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
//!
//! **Time.** In the phase `0x2E79550` hands the frame's step to two 30 Hz
//! clocks in each of the title's two water managers (`0x2E69460`, `0x4FEFB40`):
//! `sum += min(step, 1/30)`, and from 1/30 on the clock ticks, once at most.
//! That takes the phase to run in every frame. The steps of the frames left
//! out are therefore kept ([`Owed`]) and put into the sums before the next run.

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
    /// The byte with which `simulate` leaves itself out.
    pub nothing_to_do: usize,
    pub clocks: Clocks,
}

/// The title's clocks of the water, and what it gives them as the step.
#[derive(Debug, Clone, Copy)]
pub struct Clocks {
    /// The code that reads and does what is said here: offset and bytes.
    pub code: [(usize, &'static [u8]); 10],
    /// The frame's step in the game's time, seconds (f32).
    pub step: usize,
    /// The step counts as 0 while one of these two bytes is not 0, or the byte
    /// after them is 1: the title's three kinds of pause.
    pub paused: [usize; 2],
    pub paused_if_one: usize,
    /// The two water managers.
    pub managers: [usize; 2],
    /// In a manager: the byte that stops its clocks alone, and the sums of its
    /// two clocks (f32).
    pub stopped: usize,
    pub sums: [usize; 2],
}

impl Clocks {
    /// The step the title gives the clocks of a manager, from what it reads.
    pub fn step(step: f32, paused: [u8; 2], paused_if_one: u8, stopped: u8) -> f32 {
        if stopped != 0 || paused != [0, 0] || paused_if_one == 1 {
            0.0
        } else {
            step
        }
    }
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
    nothing_to_do: 0x76A_AABB,
    clocks: Clocks {
        code: [
            // cmp byte ptr [76AAABBh], 0; jne (the end of `simulate`).
            (
                0xA8_DDE5,
                &[0x80, 0x3D, 0xCF, 0xCC, 0xC1, 0x06, 0x00, 0x75, 0x57],
            ),
            // lea rdi, [A4DC080h].
            (0x2E7_97C7, &[0x48, 0x8D, 0x3D, 0xB2, 0x28, 0x66, 0x07]),
            // lea rcx, [A6FC7E0h].
            (0x2E7_97DE, &[0x48, 0x8D, 0x0D, 0xFB, 0x2F, 0x88, 0x07]),
            // cmp byte ptr [rcx+34h], 0.
            (0x2E6_9470, &[0x80, 0x79, 0x34, 0x00]),
            // cmp byte ptr [ABBE2E0h], 0; jne; call 4F7B6A0h.
            (
                0x2E6_9487,
                &[
                    0x80, 0x3D, 0x52, 0x4E, 0xD5, 0x07, 0x00, 0x75, 0x1A, 0xE8, 0x0B, 0x22, 0x11,
                    0x02,
                ],
            ),
            // cmp byte ptr [7446278h], 0; setne al; ret.
            (
                0x4F7_B6A0,
                &[
                    0x80, 0x3D, 0xD1, 0xAB, 0x4C, 0x02, 0x00, 0x0F, 0x95, 0xC0, 0xC3,
                ],
            ),
            // cmp byte ptr [ABBE2E1h], 1; je; vmovss xmm6, dword ptr [ABBEF4Ch].
            (
                0x2E6_9499,
                &[
                    0x80, 0x3D, 0x41, 0x4E, 0xD5, 0x07, 0x01, 0x74, 0x08, 0xC5, 0xFA, 0x10, 0x35,
                    0xA2, 0x5A, 0xD5, 0x07,
                ],
            ),
            // lea rcx, [rsi+2D2C0h], and lea rcx, [rsi+2D240h].
            (0x2E6_94B1, &[0x48, 0x8D, 0x8E, 0xC0, 0xD2, 0x02, 0x00]),
            (0x2E6_94CF, &[0x48, 0x8D, 0x8E, 0x40, 0xD2, 0x02, 0x00]),
            // vminss xmm1, xmm1, xmm0; vaddss xmm1, xmm1, dword ptr [rcx+8].
            (
                0x4FE_FB54,
                &[0xC5, 0xF2, 0x5D, 0xC8, 0xC5, 0xF2, 0x58, 0x49, 0x08],
            ),
        ],
        step: 0xABB_EF4C,
        paused: [0xABB_E2E0, 0x744_6278],
        paused_if_one: 0xABB_E2E1,
        managers: [0xA4D_C080, 0xA6F_C7E0],
        stopped: 0x34,
        sums: [0x2_D2C8, 0x2_D248],
    },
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

/// The tick of the title's clocks, and the longest step they take in, seconds.
const TICK: f32 = 1.0 / 30.0;
/// Kept free under two ticks, so that rounding cannot fill a sum up to them.
const SPARE: f32 = 0.000_1;

/// What each of the four clocks (two managers with two each) is owed of the
/// frames left out, in seconds; at most one tick, as a run ticks only once.
#[derive(Debug, Default)]
pub struct Owed([f32; 4]);

impl Owed {
    pub const fn new() -> Self {
        Self([0.0; 4])
    }

    /// A frame of `step` seconds was left out.
    pub fn left_out(&mut self, clock: usize, step: f32) {
        if step > 0.0 {
            self.0[clock] = (self.0[clock] + step.min(TICK)).min(TICK);
        }
    }

    /// The clock runs now, for a frame of `step` seconds: the `sum` to put in
    /// before it, if it is owed something. What would bring it to a second
    /// tick, which the title drops, stays owed. A clock that stands gets
    /// nothing: the sum alone could make it tick.
    pub fn runs(&mut self, clock: usize, sum: f32, step: f32) -> Option<f32> {
        let owed = self.0[clock];
        if owed <= 0.0 || step.is_nan() || step <= 0.0 || !(0.0..TICK).contains(&sum) {
            return None;
        }
        let paid = owed.min(2.0 * TICK - SPARE - sum - step.min(TICK));
        if paid <= 0.0 {
            return None;
        }
        self.0[clock] = owed - paid;
        Some(sum + paid)
    }

    /// The title itself leaves the phase out: its clocks stand.
    pub fn clear(&mut self) {
        self.0 = [0.0; 4];
    }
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

    /// One clock as the title runs it (`0x4FEFB40`): whether it ticks.
    fn title_clock(sum: &mut f32, step: f32) -> bool {
        *sum += step.min(TICK);
        let ticks = *sum >= TICK;
        while *sum >= TICK {
            *sum -= TICK;
        }
        ticks
    }

    /// Ticks of a clock in `frames` frames of `step` seconds.
    fn ticks(step: f32, frames: usize, runs: impl Fn(usize) -> bool) -> usize {
        let (mut owed, mut sum) = (Owed::new(), 0.0);
        (0..frames)
            .filter(|i| {
                if !runs(*i) {
                    owed.left_out(0, step);
                    return false;
                }
                sum = owed.runs(0, sum, step).unwrap_or(sum);
                title_clock(&mut sum, step)
            })
            .count()
    }

    #[test]
    fn water_that_rests_keeps_its_time() {
        // A second at 60 frames, every second one left out.
        let n = ticks(1.0 / 60.0, 60, |i| i % 2 == 0);
        assert!((29..=31).contains(&n), "{n}");
        // Ten seconds at other rates, at the turns the hook gives.
        for fps in [31u64, 45, 60, 72, 90, 100, 144, 240] {
            let ran = runs(1_000_000 / fps, fps * 10, 30);
            let n = ticks(1.0 / fps as f32, ran.len(), |i| ran[i]);
            assert!((294..=302).contains(&n), "{fps}: {n}");
        }
        // Fewer runs than ticks: one tick a run is the most there is.
        let ran = runs(10_000, 1_000, 22);
        let n = ticks(0.01, ran.len(), |i| ran[i]);
        assert!((212..=222).contains(&n), "{n}");
    }

    #[test]
    fn a_clock_is_owed_a_tick_at_most_and_nothing_in_a_pause() {
        let mut owed = Owed::new();
        assert_eq!(owed.runs(0, 0.01, 0.01), None);
        for step in [0.0, -1.0, f32::NAN] {
            owed.left_out(0, step);
            assert_eq!(owed.runs(0, 0.01, 0.01), None, "{step}");
        }
        for _ in 0..100 {
            owed.left_out(0, 5.0);
        }
        assert_eq!(owed.0, [TICK, 0.0, 0.0, 0.0]);
        // A run in a pause pays nothing, and it stays owed; nor is a sum
        // touched that is none of the title's.
        for (sum, step) in [
            (0.03, 0.0),
            (0.03, f32::NAN),
            (f32::NAN, 0.01),
            (0.5, 0.01),
            (-0.1, 0.01),
        ] {
            assert_eq!(owed.runs(0, sum, step), None, "{sum} {step}");
        }
        assert_eq!(owed.0[0], TICK);
        // Never up to a second tick; the rest waits.
        let sum = owed.runs(0, 0.03, 0.02).unwrap();
        assert!(sum + 0.02 < 2.0 * TICK && sum > 0.03);
        assert!(owed.0[0] > 0.0);
        owed.clear();
        assert_eq!(owed.0, [0.0; 4]);
    }

    #[test]
    fn the_clocks_stand_in_the_titles_own_pauses() {
        assert_eq!(Clocks::step(0.02, [0, 0], 0, 0), 0.02);
        // The third mark is asked for 1 and nothing else.
        assert_eq!(Clocks::step(0.02, [0, 0], 2, 0), 0.02);
        assert_eq!(Clocks::step(0.02, [1, 0], 0, 0), 0.0);
        assert_eq!(Clocks::step(0.02, [0, 1], 0, 0), 0.0);
        assert_eq!(Clocks::step(0.02, [0, 0], 1, 0), 0.0);
        assert_eq!(Clocks::step(0.02, [0, 0], 0, 1), 0.0);
    }

    #[test]
    fn the_clocks_are_the_ones_the_titles_code_names() {
        let t = BUILD_1021;
        let c = t.clocks;
        // What the displacement at `at` of a piece of code reaches; `after`
        // it the instruction has that many bytes more.
        let reached = |piece: usize, at: usize, after: usize| {
            let (rva, code) = c.code[piece];
            let d = i32::from_le_bytes([code[at], code[at + 1], code[at + 2], code[at + 3]]);
            (rva + at + 4 + after).wrapping_add_signed(d as isize)
        };
        assert_eq!(reached(0, 2, 1), t.nothing_to_do);
        assert_eq!([reached(1, 3, 0), reached(2, 3, 0)], c.managers);
        assert_eq!(usize::from(c.code[3].1[2]), c.stopped);
        assert_eq!(reached(4, 2, 1), c.paused[0]);
        // The call in it goes to the piece that reads the second mark.
        assert_eq!(reached(4, 10, 0), c.code[5].0);
        assert_eq!(reached(5, 2, 1), c.paused[1]);
        assert_eq!(reached(6, 2, 1), c.paused_if_one);
        assert_eq!(reached(6, 13, 0), c.step);
        let within = usize::from(c.code[9].1[8]);
        for (piece, sum) in [(7, c.sums[0]), (8, c.sums[1])] {
            let code = c.code[piece].1;
            let clock = u32::from_le_bytes([code[3], code[4], code[5], code[6]]) as usize;
            assert_eq!(clock + within, sum);
        }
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
