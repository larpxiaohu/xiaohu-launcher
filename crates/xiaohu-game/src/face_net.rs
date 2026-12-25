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
//!
//! What a run left out would lose, and how it is kept:
//! - **Time.** `0x6E9390` hands the frame's length on to `0x6E9F70`, which
//!   writes it into the net's input. The next run gets the lengths of the
//!   frames left out on top of its own ([`step`]). The other values written
//!   there are the state of now, not changes since the last frame.
//! - **Memory.** A net can keep numbers of each face on the card from run to
//!   run (the graph's places at +0x80). Such a net steps once a run, so it
//!   never runs below the console's 30 a second ([`hz_for`]).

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
    /// `run(face, .., .., .., .., seconds)`: works out the input and queues.
    /// Read in it and at its four calls (`0x2BB416D`, `0x48B158F`, `0x48B1654`,
    /// `0x48B16C6`): five pointers, the fifth on the stack, then the float on
    /// the stack; nothing in a vector register, and no caller takes an answer.
    pub run: Function,
    /// In it the call that writes `seconds` into the input: offset and bytes.
    pub seconds_call: (usize, [u8; 5]),
    /// The function that call names: `write(.., .., seconds, input)`: two
    /// pointers, the float in `xmm2`, a pointer; no answer.
    pub write_seconds: usize,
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
/// `net` counted from the face's object, which `run` gets.
pub const FACE_NET: usize = 0x18;
/// In a graph (what `net` points to): how many layers it has, and where the
/// list of their places in the memory is. `NO_MEMORY` is a layer without.
pub const GRAPH_LAYERS: usize = 0x60;
pub const GRAPH_MEMORY: usize = 0x80;
pub const NO_MEMORY: u32 = u32::MAX;

const BUILD_1021: FaceNet = FaceNet {
    // push r15; push r14; push r13; push r12.
    queue: Function { rva: 0x6E_9820, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], rip_relative: &[] },
    // cmp byte ptr [rsi+64h], 0; je +7; xor eax, eax.
    done_test: (0x4E8_9856, &[0x80, 0x7E, 0x64, 0x00, 0x74, 0x07, 0x31, 0xC0]),
    jobs: 0x98F_C320,
    filling: 0x993_032C,
    tickets_before: 0x993_0328,
    places: 0x98F_B5E0,
    // push rbp; push r15; push r14.
    run: Function { rva: 0x6E_9390, entry: &[0x55, 0x41, 0x57, 0x41, 0x56], rip_relative: &[] },
    seconds_call: (0x6E_94BC, [0xE8, 0xAF, 0x0A, 0x00, 0x00]),
    write_seconds: 0x6E_9F70,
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

/// The console's rate: a net with a memory never runs less often.
const CONSOLE_HZ: u32 = 30;

/// Runs a second for a net asked to run `hz` times.
pub fn hz_for(hz: u32, memory: bool) -> u32 {
    if memory { hz.max(CONSOLE_HZ) } else { hz }
}

/// The longest time step the title itself gives in one frame, in seconds.
const LONGEST_STEP: f32 = 1.0 / 15.0;

/// The time step for a run now, after runs left out for `owed` seconds: both
/// together, but no more than the title gives at most, unless this frame
/// alone is longer. A step that is not a positive number stays as it is.
pub fn step(seconds: f32, owed: f32) -> f32 {
    if seconds > 0.0 && owed > 0.0 { (seconds + owed).min(LONGEST_STEP).max(seconds) } else { seconds }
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
    /// Seconds of the frames left out since the last run.
    owed: f32,
}

impl Face {
    fn new(who: Who, now_us: u64, period_us: u64) -> Self {
        Self { who, asked_us: now_us, due_us: now_us + period_us, runs: 1, owed: 0.0 }
    }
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
            self.faces.push(Face::new(who, now_us, period_us));
            return true;
        };
        if !asked_last || face.who != who || now_us.saturating_sub(face.asked_us) >= FORGET_US {
            *face = Face::new(who, now_us, period_us);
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
        face.owed = 0.0;
        true
    }

    /// Adds the length of a frame in which the face with this `net` was left out.
    pub fn owe(&mut self, net: usize, seconds: f32) {
        if seconds > 0.0
            && let Some(face) = self.faces.iter_mut().find(|f| f.who.0 == net)
        {
            face.owed += seconds;
        }
    }

    /// The face with this `net` ran without being asked about here (no rate
    /// holds just now): it is owed nothing any more.
    pub fn settle(&mut self, net: usize) {
        if let Some(face) = self.faces.iter_mut().find(|f| f.who.0 == net) {
            face.owed = 0.0;
        }
    }

    /// Seconds left out since the last run of the face with this `net`; none
    /// if it was not asked for in so long that it counts as new.
    pub fn owed(&self, net: usize, now_us: u64) -> f32 {
        self.faces
            .iter()
            .find(|f| f.who.0 == net && now_us.saturating_sub(f.asked_us) < FORGET_US)
            .map_or(0.0, |f| f.owed)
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

    /// The time steps a net is given in `frames` frames of `frame_us`, the
    /// sum of them with what is still owed, and the time that went by.
    fn steps(frame_us: u64, frames: u64, hz: u32) -> (Vec<f32>, f32, f32) {
        let mut rate = Rate::new();
        let seconds = frame_us as f32 / 1e6;
        let mut given = Vec::new();
        for i in 0..frames {
            let now = i * frame_us;
            // As the hooks do it: the input is written before the run is decided.
            let with_owed = step(seconds, rate.owed(1, now));
            if rate.runs_now((1, 2, 3, 4), true, list(i), now, 1_000_000 / u64::from(hz)) {
                given.push(with_owed);
            } else {
                rate.owe(1, seconds);
            }
        }
        let sum = given.iter().sum::<f32>() + rate.owed(1, frames * frame_us);
        (given, sum, seconds * frames as f32)
    }

    #[test]
    fn a_run_gets_the_time_of_the_frames_left_out() {
        for (frame_us, hz) in [(22_222, 30), (16_667, 30), (11_111, 30), (8_333, 30), (16_667, 22)] {
            let (given, sum, real) = steps(frame_us, 300, hz);
            assert!(given.len() < 250, "{frame_us}: {}", given.len());
            assert!((sum - real).abs() < 1e-2, "{frame_us}: {sum} of {real}");
        }
        // At 60 frames a second every second one runs, for 33 ms and not 17.
        let (given, ..) = steps(16_667, 300, 30);
        let long = given.iter().filter(|s| (**s - 0.033_334).abs() < 1e-5).count();
        assert!(long * 10 > given.len() * 9, "{long} of {}", given.len());
        // Nothing left out, nothing added.
        assert!(steps(33_333, 100, 30).0.iter().all(|s| *s == 0.033_333));
    }

    #[test]
    fn a_time_step_has_the_titles_own_bounds() {
        assert_eq!(step(0.02, 0.0), 0.02);
        assert_eq!(step(0.0, 0.05), 0.0);
        assert_eq!(step(-1.0, 0.05), -1.0);
        assert_eq!(step(0.02, 5.0), LONGEST_STEP);
        assert_eq!(step(0.3, 0.1), 0.3);
        assert!(step(f32::NAN, 0.1).is_nan());
    }

    #[test]
    fn a_face_that_was_away_is_owed_nothing() {
        let mut rate = settled();
        assert!(!rate.runs_now((1, 2, 3, 4), true, list(10), 100_000, 33_333));
        rate.owe(1, 0.01);
        assert_eq!(rate.owed(1, 110_000), 0.01);
        assert_eq!(rate.owed(1, 100_000 + FORGET_US), 0.0);
        assert_eq!(rate.owed(2, 110_000), 0.0);
        // Not asked for in the frame before: it runs, and starts afresh.
        assert!(rate.runs_now((1, 2, 3, 4), false, list(12), 120_000, 33_333));
        assert_eq!(rate.owed(1, 120_000), 0.0);
    }

    #[test]
    fn a_face_that_ran_without_a_rate_is_owed_nothing() {
        let mut rate = settled();
        assert!(!rate.runs_now((1, 2, 3, 4), true, list(10), 100_000, 33_333));
        rate.owe(1, 0.01);
        rate.settle(2);
        assert_eq!(rate.owed(1, 110_000), 0.01);
        rate.settle(1);
        assert_eq!(rate.owed(1, 110_000), 0.0);
    }

    #[test]
    fn a_net_with_a_memory_keeps_the_consoles_rate() {
        assert_eq!((hz_for(22, true), hz_for(30, true), hz_for(60, true)), (30, 30, 60));
        assert_eq!(hz_for(22, false), 22);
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
                assert!(t.queue.entry.len() >= 5 && t.run.entry.len() >= 5);
                // The call lies in `run` and names the function we call in its place.
                let (at, call) = t.seconds_call;
                assert!(at > t.run.rva && at < t.queue.rva && call[0] == 0xE8);
                let away = i32::from_le_bytes([call[1], call[2], call[3], call[4]]);
                assert_eq!((at + 5).wrapping_add_signed(away as isize), t.write_seconds);
            }
        }
        assert!(build("00").is_none());
    }
}
