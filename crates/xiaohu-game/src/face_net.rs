//! How often the title runs its neural net for faces (`XIAOHU_FACE_NET_HZ`).
//!
//! The title works out the fine shape of each near face with a small neural
//! net on the card (its `compute_graph_ops` programs: `CS_MatMul...`,
//! `CS_VecMatMul...`, `CS_Zero...`), once a frame for each face. On the
//! console that is 30 times a second; here it is as often as the frame rate.
//!
//! How the title does it (build 1.0.2.1, read in its code):
//! - `0x6E9390` works out one face's input and queues one job with
//!   `0x6E9820(net, input, output)`. `net` lies inside the face's own object
//!   and stays the same from frame to frame. The answer is the job's ticket:
//!   the tickets given out before this frame plus the job's place in the list.
//! - There are two lists of 1,024 jobs of 0x68 bytes at `0x98FC320`. The game
//!   side fills the one `0x993032C` names, the render side works through the
//!   other. `0x5590B70` changes them over, lets go of the old jobs and clears
//!   their "done" bytes.
//! - The render side (`0x4E7F410`) takes no job whose "done" byte (+0x64) is
//!   set: that is how it leaves out the ones it has recorded (`0x4E89856`).
//! - The answer of the net goes to a place in one buffer. The face keeps the
//!   place's number (+0x58 of its object), but not where the place lies: when
//!   another face has given its place back, `0x5431E00` moves all later places
//!   down and copies nothing, since the title runs every net in every frame. A
//!   face whose place has moved must therefore run at once, or it shows what
//!   another face left there.
//! - The object keeps the ticket of its last job (+0x78), which says whether
//!   it was asked for in the frame before.
//!
//! So a face that is not due gets its job as always, with the "done" byte
//! set: the title's own list, its own ending, and the face keeps the shape of
//! the run before.

use crate::hooks::Function;

/// Where the title queues a face's job, and its lists.
#[derive(Debug, Clone, Copy)]
pub struct FaceNet {
    /// `queue(net, input, output) -> ticket`.
    pub queue: Function,
    /// The test of the "done" byte on the render side: offset and bytes.
    pub done_test: (usize, &'static [u8]),
    /// The two lists of jobs, one behind the other.
    pub jobs: usize,
    /// The dword that names the list being filled (0 or 1).
    pub filling: usize,
    /// The dword with the tickets given out before this list.
    pub tickets_before: usize,
    /// The places in the output buffer: a dword with how many there are, and
    /// 8 bytes on the pointer to them.
    pub places: usize,
}

/// Jobs in one list, and the bytes of a job.
pub const JOBS: usize = 1024;
pub const JOB_SIZE: usize = 0x68;
/// The "done" byte in a job.
pub const JOB_DONE: usize = 0x64;
/// The face's place in the output buffer, counted from `net`.
pub const NET_OUTPUT_PLACE: usize = 0x40;
/// The ticket of the face's last job, counted from `net`. The title writes the
/// new one after the queueing function has returned.
pub const NET_LAST_TICKET: usize = 0x60;
/// The bytes of a place, and where in it the place's start is.
pub const PLACE_SIZE: usize = 0x14;
pub const PLACE_START: usize = 8;

const BUILD_1021: FaceNet = FaceNet {
    // push r15; push r14; push r13; push r12.
    queue: Function { rva: 0x6E_9820, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
    // cmp byte ptr [rsi+64h], 0; je +7; xor eax, eax.
    done_test: (0x4E8_9856, &[0x80, 0x7E, 0x64, 0x00, 0x74, 0x07, 0x31, 0xC0]),
    jobs: 0x98F_C320,
    filling: 0x993_032C,
    tickets_before: 0x993_0328,
    places: 0x98F_B5E0,
};

/// The table for the build with this BLAKE3 hash, if there is one.
pub fn build(blake3_hex: &str) -> Option<FaceNet> {
    blake3_hex
        .eq_ignore_ascii_case("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
        .then_some(BUILD_1021)
}

/// Reads the switch: runs a second for each face, 10 to 120. Nothing, `0`,
/// `off` or anything else leaves the title as it is.
pub fn parse_hz(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|hz| (10..=120).contains(hz))
}

/// The offset in the image of the job with `ticket`, or none if the ticket is
/// not of the list being filled.
pub fn job_at(table: &FaceNet, filling: u32, tickets_before: u32, ticket: u32) -> Option<usize> {
    let place = ticket.wrapping_sub(tickets_before) as usize;
    (filling < 2 && place < JOBS).then(|| table.jobs + filling as usize * JOBS * JOB_SIZE + place * JOB_SIZE)
}

/// The offset in the image of the dword with the number of jobs in the list
/// that is not being filled: those of the frame before.
pub fn jobs_of_last_list(table: &FaceNet, filling: u32) -> usize {
    table.jobs + 2 * JOBS * JOB_SIZE + 4 * ((filling ^ 1) & 1) as usize
}

/// Whether `last_ticket` was given out in the list before this one.
pub fn asked_last(tickets_before: u32, jobs_of_last_list: u32, last_ticket: u32) -> bool {
    (1..=jobs_of_last_list).contains(&tickets_before.wrapping_sub(last_ticket))
}

/// Runs of a new face that are never left out.
const FIRST_RUNS: u32 = 3;
/// A run may come this much early, so that a frame rate at or just above the
/// rate asked for does not lose every second run to a few microseconds.
const EARLY_US: u64 = 1_500;
/// A face not asked for this long is new when it comes back.
const FORGET_US: u64 = 250_000;

/// A face's object, its net, its place in the output and where that place
/// starts. Another of these is another face at an old address, or a place that
/// was moved: what lies there now is not this face's.
pub type Who = (usize, usize, u32, u32);

#[derive(Debug, Clone, Copy)]
struct Face {
    who: Who,
    asked_us: u64,
    due_us: u64,
    runs: u32,
}

/// When each face ran last and is due next.
#[derive(Debug, Default)]
pub struct Rate {
    faces: Vec<Face>,
    /// The list being filled (its number and the tickets before it) and the
    /// time its first face was asked for, which counts for all of them: the
    /// nets of one person run in the same frames.
    list: Option<(u32, u32)>,
    list_us: u64,
}

impl Rate {
    pub const fn new() -> Self {
        Self { faces: Vec::new(), list: None, list_us: 0 }
    }

    /// Whether the face `who` runs in `list` at `now_us`, at one run in
    /// `period_us` on average. A face that was not `asked_last`, in the list
    /// before, always runs. True when in doubt.
    pub fn runs_now(&mut self, who: Who, asked_last: bool, list: (u32, u32), now_us: u64, period_us: u64) -> bool {
        self.runs_now_in_turn(who, asked_last, list, now_us, period_us, || true)
    }

    /// [`Self::runs_now`], where a face that is not due runs all the same if
    /// it `may_rest` not: something else rests in this frame.
    pub fn runs_now_in_turn(
        &mut self,
        who: Who,
        asked_last: bool,
        list: (u32, u32),
        now_us: u64,
        period_us: u64,
        may_rest: impl FnOnce() -> bool,
    ) -> bool {
        if self.list != Some(list) {
            self.list = Some(list);
            self.list_us = now_us;
        }
        let now_us = self.list_us;
        let Some(face) = self.faces.iter_mut().find(|f| f.who.0 == who.0) else {
            self.faces.retain(|f| now_us.saturating_sub(f.asked_us) < FORGET_US);
            self.faces.push(Face { who, asked_us: now_us, due_us: now_us + period_us, runs: 1 });
            return true;
        };
        if !asked_last || face.who != who || now_us.saturating_sub(face.asked_us) >= FORGET_US {
            *face = Face { who, asked_us: now_us, due_us: now_us + period_us, runs: 1 };
            return true;
        }
        face.asked_us = now_us;
        if face.runs >= FIRST_RUNS && now_us + EARLY_US < face.due_us && may_rest() {
            return false;
        }
        face.runs = face.runs.saturating_add(1);
        // The next one counts from when this one was due, so the average is
        // the rate asked for; behind by a whole period, it counts from now.
        let next = face.due_us + period_us;
        face.due_us = if next <= now_us { now_us + period_us } else { next.min(now_us + period_us + EARLY_US) };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(frame_us: u64, frames: u64, hz: u32) -> Vec<bool> {
        let mut rate = Rate::new();
        (0..frames).map(|i| rate.runs_now((1, 2, 3, 4), true, list(i), i * frame_us, 1_000_000 / u64::from(hz))).collect()
    }

    /// The list of frame `i`, with one job in each.
    fn list(i: u64) -> (u32, u32) {
        ((i % 2) as u32, i as u32)
    }

    /// A rate in which the face (1, 2, 3, 4) ran in frame 9 and is not due in
    /// frame 10, at 10 ms a frame.
    fn settled() -> Rate {
        let mut rate = Rate::new();
        let ran: Vec<bool> = (0..10).map(|i| rate.runs_now((1, 2, 3, 4), true, list(i), i * 10_000, 33_333)).collect();
        assert_eq!(ran, [true, true, true, false, false, false, true, false, false, true]);
        rate
    }

    #[test]
    fn the_switch_takes_a_rate_only() {
        assert_eq!(parse_hz(" 30 "), Some(30));
        for off in ["", "0", "off", "1", "9", "121", "-30", "30.5"] {
            assert_eq!(parse_hz(off), None, "{off}");
        }
    }

    #[test]
    fn at_45_frames_two_of_three_run_and_never_two_are_left_out() {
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
    fn half_the_frames_run_at_60_for_30() {
        let n = runs(16_667, 600, 30).iter().filter(|r| **r).count();
        assert!((295..=310).contains(&n), "{n}");
    }

    #[test]
    fn a_face_that_is_not_due_is_left_out_and_another_is_not() {
        assert!(!settled().runs_now((1, 2, 3, 4), true, list(10), 100_000, 33_333));
        // Another object, or another net or place at the same address.
        assert!(settled().runs_now((9, 2, 3, 4), true, list(10), 100_000, 33_333));
        assert!(settled().runs_now((1, 9, 3, 4), true, list(10), 100_000, 33_333));
        assert!(settled().runs_now((1, 2, 9, 4), true, list(10), 100_000, 33_333));
    }

    #[test]
    fn a_face_refused_its_turn_runs() {
        assert!(settled().runs_now_in_turn((1, 2, 3, 4), true, list(10), 100_000, 33_333, || false));
        assert!(!settled().runs_now_in_turn((1, 2, 3, 4), true, list(10), 100_000, 33_333, || true));
    }

    #[test]
    fn a_face_whose_place_was_moved_runs_at_once() {
        // Another face left, and the title moved this one's place down.
        assert!(settled().runs_now((1, 2, 3, 0), true, list(10), 100_000, 33_333));
    }

    #[test]
    fn a_face_not_asked_for_in_the_frame_before_runs_at_once() {
        assert!(settled().runs_now((1, 2, 3, 4), false, list(10), 100_000, 33_333));
        assert!(settled().runs_now((1, 2, 3, 4), true, list(10), 900_000, 33_333));
    }

    #[test]
    fn the_nets_of_one_frame_go_by_one_time() {
        let mut rate = Rate::new();
        for i in 0..200 {
            // The second is asked for up to 3 ms after the first.
            let now = i * 21_300;
            let a = rate.runs_now((1, 2, 3, 4), true, list(i), now, 33_333);
            let b = rate.runs_now((5, 2, 6, 7), true, list(i), now + i * 700 % 3_000, 33_333);
            assert_eq!(a, b, "{i}");
        }
    }

    #[test]
    fn a_ticket_of_the_list_before_is_known() {
        // Five jobs in the list before: tickets 95 to 99.
        assert!(asked_last(100, 5, 95) && asked_last(100, 5, 99));
        assert!(!asked_last(100, 5, 94) && !asked_last(100, 5, 100));
        assert!(!asked_last(100, 0, 99) && !asked_last(100, 5, u32::MAX));
        assert!(asked_last(2, 5, u32::MAX));
        assert_eq!(jobs_of_last_list(&BUILD_1021, 1), 0x993_0320);
        assert_eq!(jobs_of_last_list(&BUILD_1021, 0), 0x993_0324);
    }

    #[test]
    fn a_job_is_found_only_in_the_list_being_filled() {
        let t = BUILD_1021;
        assert_eq!(job_at(&t, 0, 100, 100), Some(t.jobs));
        assert_eq!(job_at(&t, 1, 100, 102), Some(t.jobs + 0x1A000 + 2 * 0x68));
        assert_eq!(job_at(&t, 1, u32::MAX, 0), Some(t.jobs + 0x1A000 + 0x68));
        assert_eq!(job_at(&t, 0, 100, 99), None);
        assert_eq!(job_at(&t, 0, 100, 1124), None);
        assert_eq!(job_at(&t, 2, 100, 100), None);
    }

    #[test]
    fn the_table_is_for_the_build_the_hooks_know() {
        for known in crate::KNOWN_BUILDS {
            if let Some(t) = build(known.blake3) {
                assert!(crate::hooks::hooks(known.blake3).is_some());
                assert!(t.queue.entry.len() >= 5);
            }
        }
        assert!(build("00").is_none());
    }
}
