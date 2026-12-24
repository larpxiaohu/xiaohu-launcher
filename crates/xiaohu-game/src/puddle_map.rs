//! Leaving out the title's map of the puddles around the player while it
//! would come out the same (`XIAOHU_PUDDLE_MAP_HOLD`).
//!
//! What the title does (build 1.0.2.1, read in its code): render phase 42
//! draws the ground around the player from above with `PS_PuddleDetect` into a
//! picture of 64 x 64 for 15 x 15 m, `PuddleDetectCS` packs it into 4,096
//! bytes, and the processor reads them back (`0x328EF50`) to know whether a
//! foot stands in a puddle (`0x52DB830`). Nothing on the card reads the
//! picture. The phase runs in every frame there is a player (`0x6558C0`), in
//! dry weather too.
//!
//! The title moves the picture in steps of one of its texels (`0x655590`), so
//! in most frames it draws the same ground from the same place as before.
//! Those are the frames left out. The answer comes back some runs late, so the
//! phase still runs a few times at a new place, and now and then without a
//! reason, for ground that gets wet or streams in.

use crate::hooks::Function;

/// Where the title records the phase, and where its camera stands.
#[derive(Debug, Clone, Copy)]
pub struct PuddleMap {
    /// `record(phase, number)`, which records the whole phase.
    pub record: Function,
    /// The copy of the phase's view for the render side, in the function that
    /// makes it: offset and bytes (from +0x20, 0x730 bytes, to +0x7B0).
    pub view_copy: (usize, &'static [u8]),
    /// The camera's place (three floats) in the phase: the render side's view
    /// and the fourth row of its camera (+0xF0).
    pub camera_at: usize,
}

const BUILD_1021: PuddleMap = PuddleMap {
    // push r15; push r14; push r12; push rsi; push rdi.
    record: Function { rva: 0x122_D9D0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57], rip_relative: &[] },
    // lea rdx, [rcx+20h]; mov r8d, 730h; add rsi, 7B0h.
    view_copy: (
        0x200_DBE8,
        &[0x48, 0x8D, 0x51, 0x20, 0x41, 0xB8, 0x30, 0x07, 0x00, 0x00, 0x48, 0x81, 0xC6, 0xB0, 0x07, 0x00, 0x00],
    ),
    camera_at: 0x7B0 + 0xF0,
};

/// The table for the build with this BLAKE3 hash, if there is one.
pub fn build(blake3_hex: &str) -> Option<PuddleMap> {
    blake3_hex
        .eq_ignore_ascii_case("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
        .then_some(BUILD_1021)
}

/// Whether the switch's value turns it on. Anything else leaves it off.
pub fn parse_on(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
}

/// Runs at one place before any is left out: the title reads the answer of a
/// run up to three runs later.
const RUNS_AT_A_PLACE: u32 = 5;
/// The longest without a run.
const REFRESH_US: u64 = 250_000;
/// How much longer a run that is due waits for a frame it fits in.
const WAIT_US: u64 = 100_000;
/// A change of height that counts as another place, in metres. The picture
/// takes in 2 m above and below, and the title does not step the height.
const HEIGHT: f32 = 0.1;

/// What the last runs drew.
#[derive(Debug, Clone, Copy)]
pub struct Hold {
    place: Option<[f32; 3]>,
    runs: u32,
    ran_us: u64,
}

impl Hold {
    pub const fn new() -> Self {
        Self { place: None, runs: 0, ran_us: 0 }
    }

    /// Whether the phase runs at `now_us` with its camera at `place`. True
    /// when in doubt.
    pub fn runs_now(&mut self, place: [f32; 3], now_us: u64) -> bool {
        self.runs_now_if_it_fits(place, now_us, || true)
    }

    /// [`Self::runs_now`], where a run that is due only by the clock waits a
    /// little for a frame it `fits_in`: one something else rests in.
    pub fn runs_now_if_it_fits(&mut self, place: [f32; 3], now_us: u64, fits_in: impl FnOnce() -> bool) -> bool {
        let same = place.iter().all(|v| v.is_finite())
            && self.place.is_some_and(|p| p[0] == place[0] && p[1] == place[1] && (p[2] - place[2]).abs() < HEIGHT);
        if !same {
            *self = Self { place: Some(place), runs: 1, ran_us: now_us };
            return true;
        }
        let since = now_us.saturating_sub(self.ran_us);
        if self.runs >= RUNS_AT_A_PLACE && (since < REFRESH_US || (since < REFRESH_US + WAIT_US && !fits_in())) {
            return false;
        }
        self.runs = self.runs.saturating_add(1);
        self.ran_us = now_us;
        true
    }
}

impl Default for Hold {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_US: u64 = 21_000;

    #[test]
    fn only_a_clear_yes_turns_it_on() {
        for on in ["1", " on ", "TRUE", "yes"] {
            assert!(parse_on(on), "{on}");
        }
        for off in ["", "0", "off", "2", "no"] {
            assert!(!parse_on(off), "{off}");
        }
    }

    #[test]
    fn standing_still_it_runs_five_times_and_then_four_times_a_second() {
        let mut hold = Hold::new();
        let ran: Vec<bool> = (0..480).map(|i| hold.runs_now([10.0, 20.0, 3.0], i * FRAME_US)).collect();
        assert!(ran[..5].iter().all(|r| *r));
        assert!(!ran[5]);
        // 480 frames are 10 s.
        let n = ran.iter().filter(|r| **r).count();
        assert!((38..=46).contains(&n), "{n}");
    }

    #[test]
    fn a_run_due_by_the_clock_waits_for_a_frame_it_fits_in_but_not_for_ever() {
        let mut hold = Hold::new();
        let place = [10.0, 20.0, 3.0];
        for i in 0..5 {
            assert!(hold.runs_now_if_it_fits(place, i, || false), "a new place does not wait");
        }
        assert!(!hold.runs_now_if_it_fits(place, 200_000, || true));
        assert!(!hold.runs_now_if_it_fits(place, 300_000, || false));
        assert!(hold.runs_now_if_it_fits(place, 320_000, || true));
        assert!(!hold.runs_now_if_it_fits(place, 640_000, || false));
        assert!(hold.runs_now_if_it_fits(place, 680_000, || false));
    }

    #[test]
    fn a_step_of_one_texel_runs_at_once_and_settles_anew() {
        let mut hold = Hold::new();
        for i in 0..20 {
            hold.runs_now([10.0, 20.0, 3.0], i * FRAME_US);
        }
        let ran: Vec<bool> = (20..26).map(|i| hold.runs_now([10.25, 20.0, 3.0], i * FRAME_US)).collect();
        assert_eq!(ran, [true, true, true, true, true, false]);
    }

    #[test]
    fn a_new_place_every_frame_runs_every_frame() {
        let mut hold = Hold::new();
        assert!((0..100u16).all(|i| hold.runs_now([f32::from(i), 0.0, 0.0], u64::from(i) * FRAME_US)));
    }

    #[test]
    fn height_counts_once_it_adds_up_and_nonsense_always_runs() {
        let mut hold = Hold::new();
        for i in 0..5 {
            assert!(hold.runs_now([1.0, 2.0, 3.0], i));
        }
        assert!(!hold.runs_now([1.0, 2.0, 3.06], 6));
        // Against the place of the runs, not the frame before.
        assert!(hold.runs_now([1.0, 2.0, 3.12], 7));
        for i in 0..10 {
            assert!(hold.runs_now([f32::NAN, 2.0, 3.0], 10 + i));
        }
    }

    #[test]
    fn the_table_is_for_the_build_the_hooks_know() {
        for known in crate::KNOWN_BUILDS {
            if let Some(t) = build(known.blake3) {
                assert!(crate::hooks::hooks(known.blake3).is_some());
                assert!(t.record.entry.len() >= 5);
            }
        }
        assert!(build("00").is_none());
    }
}
