//! How often the title steps its two grids of wind (`XIAOHU_WIND_HZ`).
//!
//! The title moves the air around the camera in two 3D grids on the card, a
//! large one and a fine one inside it (`CS_AdvectStep`,
//! `CS_AdvectFromParentStep`, `CS_ProjectionIteration`...).
//!
//! How it works (build 1.0.2.1, read in its code):
//! - `0xB0BF70` runs once a frame. It sets the way of working (`0x9FF00EA`)
//!   and changes the turn (`0x9FF00E8`): the large grid steps in one frame,
//!   the fine one in the next. `0xB108E0` and `0xB108C0` answer whether the
//!   large and the fine one step in this frame; everything asks them.
//! - `0x1F48C0(grid, steps, ..)` keeps the time of the frame: at +0x1F4 when
//!   the grid steps, at +0x1F0 when it does not. A step takes both, so no
//!   time is lost between two steps.
//! - With the title's async compute (way 3) a step carries the air on once,
//!   by the sum of both times, from one buffer to the other. Without it (way
//!   2, ours with more than five recording threads) `0x2375FA0` carries it on
//!   twice, once for each time, there and back. The two ways use the buffers
//!   differently: one part cannot be had by that function's argument alone.
//!
//! At 30 frames a second each grid so steps 15 times a second, by 67 ms. At
//! 45 it steps 22 times, by 44 ms.

use crate::hooks::Function;

/// Where the title keeps its grids of wind.
#[derive(Debug, Clone, Copy)]
pub struct WindGrid {
    /// `update()`, once a frame.
    pub update: Function,
    /// `steps() -> bool` for the large grid and for the fine one.
    pub large_steps: Function,
    pub fine_steps: Function,
    /// `keep_time(grid, steps, two_parts, async)`.
    pub keep_time: Function,
    /// The byte with the turn, and the byte with the way of working.
    pub turn: usize,
    pub way: usize,
}

/// The two times of a grid that a step adds up, in seconds.
pub const TIME_WAITED: usize = 0x1F0;
pub const TIME_STEPPED: usize = 0x1F4;

const BUILD_1021: WindGrid = WindGrid {
    // push rsi; push rbx; sub rsp, 28h.
    update: Function { rva: 0xB0_BF70, entry: &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28], rip_relative: &[] },
    // sub rsp, 28h; mov cl, [way].
    large_steps: Function {
        rva: 0xB1_08E0,
        entry: &[0x48, 0x83, 0xEC, 0x28, 0x8A, 0x0D, 0x00, 0xF8, 0x4D, 0x09],
        rip_relative: &[6],
    },
    fine_steps: Function {
        rva: 0xB1_08C0,
        entry: &[0x48, 0x83, 0xEC, 0x28, 0x8A, 0x0D, 0x20, 0xF8, 0x4D, 0x09],
        rip_relative: &[6],
    },
    // push r15; push r14; push rsi; push rdi.
    keep_time: Function { rva: 0x1F_48C0, entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57], rip_relative: &[] },
    turn: 0x9FF_00E8,
    way: 0x9FF_00EA,
};

/// The table for the build with this BLAKE3 hash, if there is one.
pub fn build(blake3_hex: &str) -> Option<WindGrid> {
    blake3_hex
        .eq_ignore_ascii_case("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
        .then_some(BUILD_1021)
}

/// Whether the grids take turns in this way of working. In the others both
/// step in every frame, and none may be left out.
pub fn takes_turns(way: u8) -> bool {
    way == 2 || way == 3
}

/// The longest wait that is made up for, in seconds.
const MOST_CARRIED: f32 = 0.1;

/// The time a grid is owed while it waits longer than the title has it wait.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Owed {
    /// Frames since its last step.
    waited: u32,
}

impl Owed {
    pub const fn new() -> Self {
        Self { waited: 0 }
    }

    /// After the title kept the time of a frame. `before` is what
    /// [`TIME_WAITED`] held before, the other two what the times hold now.
    /// Gives the two times to write, or none to leave the title's.
    ///
    /// The title keeps one frame of waiting only: a second one is added to
    /// the first here, and the step then takes the sum in two equal parts.
    pub fn frame(&mut self, steps: bool, before: f32, waited: f32, stepped: f32) -> Option<(f32, f32)> {
        let frames = self.waited;
        self.waited = if steps { 0 } else { frames.saturating_add(1) };
        // Halted, the title sets the time of the step to nothing.
        let running = stepped > 0.0 && waited >= 0.0 && before >= 0.0;
        if !running || frames == 0 {
            return None;
        }
        if !steps {
            return Some(((before + waited).min(waited.max(MOST_CARRIED)), stepped));
        }
        (frames >= 2).then(|| {
            let half = (waited + stepped) * 0.5;
            (half, half)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs one grid as the title does, with a step where `steps` says so, and
    /// gives the time each step took.
    fn run(steps: &[bool], dt: f32) -> Vec<f32> {
        let mut owed = Owed::new();
        let (mut waited, mut stepped) = (0.0f32, dt);
        let mut took = Vec::new();
        for &s in steps {
            let before = waited;
            if s {
                stepped = dt;
            } else {
                waited = dt;
            }
            if let Some((w, t)) = owed.frame(s, before, waited, stepped) {
                (waited, stepped) = (w, t);
            }
            if s {
                took.push(waited + stepped);
            }
        }
        took
    }

    #[test]
    fn by_turns_alone_the_titles_times_stay() {
        let mut owed = Owed::new();
        for i in 0..20 {
            assert_eq!(owed.frame(i % 2 == 0, 0.02, 0.02, 0.02), None);
        }
    }

    #[test]
    fn no_time_is_lost_when_a_frame_is_left_out() {
        // Large, fine, none: each grid steps in one frame of three.
        let steps: Vec<bool> = (0..30).map(|i| i % 3 == 0).collect();
        let took = run(&steps, 0.022);
        assert!(took[1..].iter().all(|t| (*t - 0.066).abs() < 1e-5), "{took:?}");
    }

    #[test]
    fn a_long_wait_is_not_made_up_for() {
        let mut steps = vec![false; 60];
        steps.push(true);
        assert!(run(&steps, 0.022)[0] <= MOST_CARRIED + 0.022 + 1e-5);
    }

    #[test]
    fn halted_nothing_is_written() {
        let mut owed = Owed::new();
        for i in 0..6 {
            assert_eq!(owed.frame(i == 5, 0.02, 0.02, 0.0), None);
        }
    }

    #[test]
    fn only_the_ways_with_turns_may_leave_a_frame_out() {
        assert!(takes_turns(2) && takes_turns(3));
        assert!(!takes_turns(0) && !takes_turns(1));
    }

    #[test]
    fn the_table_is_for_the_build_the_hooks_know() {
        for known in crate::KNOWN_BUILDS {
            if let Some(t) = build(known.blake3) {
                assert!(crate::hooks::hooks(known.blake3).is_some());
                for f in [t.update, t.large_steps, t.fine_steps, t.keep_time] {
                    assert!(f.entry.len() >= 5);
                    assert!(f.rip_relative.iter().all(|at| at + 4 <= f.entry.len()));
                }
            }
        }
        assert!(build("00").is_none());
    }
}
