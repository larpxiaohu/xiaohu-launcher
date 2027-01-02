//! What a frame's recording jobs take of the engine's memory for commands, and what their threads stand and wait for: for the log's line "recording:".
//!
//! **Why.** With twelve processors the job "scene, water" ends nearly every frame: 1.9 ms, begun 4 ms after the first job was queued. Taken ahead of its turn
//! (at 0.5 ms) it took 3.9 ms, and in every such line of a drive's log it was done when the lighting was, the job right in front of it: it stood. What for, no
//! line said.
//!
//! **What the engine has there** (read in its code on 31 Dec 2026; none of it seen in a run):
//!
//! * A job has a word (`+0x28` of its record): how many blocks of 128 KiB it may take, how many it took, how many of those were spare ones, and whether its turn
//!   has come. The render thread gives the turns one after the other, each when the job before is done (`+0x43C3D41`), and not before all jobs are queued.
//! * Only the first jobs that are not done have blocks of their own, by place (as many places as there are recording threads). Every other job takes spare ones
//!   (`+0x49B0`): a fifth of what a frame shares out, 46 of 212 with six threads (reckoned from the constants of `+0x7D1550`). A spare block does not come back
//!   when its job ends (`+0x4DEB5A0`, and nothing that a job's end calls, gives one back). It comes back when that job moves up to a place with a share, and a job
//!   in front of it left some of its own (`+0x4DEB640`), or when it hands over what it has so far, which it can only in its turn (`+0x57300`). Where there is none,
//!   the thread sleeps (`+0x37A50`) until a job in front of it ends and something is left for it, or until its turn comes.
//! * A job that has taken more than half of the first place's share stands at the end of a pass until its turn comes, and hands over what it has so far
//!   (`+0x1405F0`; the water's last step, `+0x200F610`, is such an end). The same function sleeps for it, with another word in `dl`.
//!
//! So a job far back that goes ahead of its turn lives on spare blocks, beside every other job that is not among the first: the lighting's two, and all that are
//! recorded while jobs in front of them still wait for what is seen. The water does not wait for its turn: in those lines it was done 1.5 ms before "cascade
//! shadows 2", which the frame queues in front of it (the phases' order: `+0x1D87EF0`). It ends when the lighting does because what the lighting leaves goes to
//! the next job behind it that is not done. That it is blocks it stands for, and not the end of a pass, is reckoned from this, not measured.
//!
//! **What this says**, once for each line "recording:":
//!
//! * always, by reading two words when a job is recorded (nothing of the engine's is changed): how many spare blocks were left at the least in a frame, in how
//!   many frames none was, and which kinds of jobs take the most blocks, and how many of them spare ones;
//! * with `XIAOHU_NATIVE_PC_JOB_WAITS=1` (off): how often and how long the jobs of each kind stood in that function, for a block or for their turn. That puts
//!   our function in front of the engine's; it is called only by a thread that is about to sleep.
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::time::Instant;

const SWITCH: &str = "XIAOHU_NATIVE_PC_JOB_WAITS";

/// As many kinds as [`super::order`] has; nought is whatever no job records.
const KINDS: usize = 256;

/// `mov ecx, [spare]`, where a job that has none of its own left takes a spare block; and how it counts one of its own and a spare one in its word:
/// `lock add dword [rdi], 0x100` and `lock add dword [rdi], 0x10001`.
const TAKES_SPARE: (usize, [u8; 6]) = (0x49ED, [0x8B, 0x0D, 0xF9, 0x8D, 0xC3, 0x09]);
const COUNTS_OWN: (usize, [u8; 7]) = (0x4A53, [0xF0, 0x81, 0x07, 0x00, 0x01, 0x00, 0x00]);
const COUNTS_SPARE: (usize, [u8; 7]) = (0x4A26, [0xF0, 0x81, 0x07, 0x01, 0x00, 0x01, 0x00]);
/// The engine's count of spare blocks, and where a job's record has its word.
const SPARE: usize = 0x9C3_D7EC;
const WORD_AT: usize = 0x28;

/// The engine's function that sleeps for a block or for a turn `(word, for a block, the first time)`: `push rsi`, `mov rax, gs:[0x58]`. (`mov rax, [rax]`
/// follows, and behind that the place [`super::threads`] changes for the waiter's tag: it stays where it is.)
const SLEEPS: (usize, [u8; 10]) = (0x3_7A50, [0x56, 0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00]);
/// A call that comes back sooner than this (microseconds) did not sleep.
const SLEPT: u64 = 20;

/// Where the count of spare blocks is (nought: nothing is read).
static SPARE_AT: AtomicUsize = AtomicUsize::new(0);
/// The engine's function [`sleeps`] stands in for (nought: it is not in place).
static SLEEP: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// The record of the job this thread took out of the ring last.
    static JOB: Cell<usize> = const { Cell::new(0) };
}

/// Since the last line, of the jobs of a kind: how many there were, how many blocks they took, how many of those were spare ones; and how often and for how
/// many microseconds they stood for their turn and for a block.
struct Kind {
    jobs: AtomicU32,
    took: AtomicU32,
    spare: AtomicU32,
    stood: [[AtomicU64; 2]; 2],
}

static OF: [Kind; KINDS] =
    [const { Kind { jobs: AtomicU32::new(0), took: AtomicU32::new(0), spare: AtomicU32::new(0), stood: [const { [const { AtomicU64::new(0) }; 2] }; 2] } }; KINDS];

/// The fewest spare blocks seen in the frame under way (`u32::MAX`: none was looked at); and since the last line: frames, the sum of their fewest, and those
/// with none left.
static LEAST: AtomicU32 = AtomicU32::new(u32::MAX);
static FRAMES: AtomicU32 = AtomicU32::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);
static NONE_LEFT: AtomicU32 = AtomicU32::new(0);

/// What a job's word says: how many blocks it took, and how many spare ones it was given. (Its first byte is how many it may take, the bits above the third
/// whether its turn has come and who sleeps for it.)
#[derive(Clone, Copy, Debug, PartialEq)]
struct Word {
    took: u32,
    spare: u32,
}

fn word(bits: u32) -> Word {
    Word { took: bits >> 8 & 0xFF, spare: bits >> 16 & 0xFF }
}

/// A thread took the job with this record out of the ring.
pub(super) fn took(job: usize) {
    JOB.set(job);
}

/// The first job of another frame is queued: what the one before had left at the least counts.
pub(super) fn frame_begins() {
    let least = LEAST.swap(u32::MAX, Relaxed);
    if least != u32::MAX {
        FRAMES.fetch_add(1, Relaxed);
        LEFT.fetch_add(u64::from(least), Relaxed);
        NONE_LEFT.fetch_add(u32::from(least == 0), Relaxed);
    }
}

/// How many spare command blocks the engine has left right now (`None`: the address was not verified or is not in place).
pub(super) fn spare_left() -> Option<u32> {
    let spare = SPARE_AT.load(Relaxed);
    if spare == 0 {
        return None;
    }
    // SAFETY: the engine's global count of spare blocks, verified at install and valid for the lifetime of the process.
    Some(unsafe { (spare as *const u32).read_volatile() })
}

/// The job of kind `kind` this thread took is recorded: what its word says now, and how many spare blocks are left.
pub(super) fn recorded(kind: usize) {
    let (spare, job) = (SPARE_AT.load(Relaxed), JOB.replace(0));
    if spare == 0 || job == 0 {
        return;
    }
    // SAFETY: the engine's count, and the record of a job this thread has just recorded: both stay where they are for as long as the program runs.
    let (left, bits) = unsafe { ((spare as *const u32).read_volatile(), ((job + WORD_AT) as *const u32).read_volatile()) };
    LEAST.fetch_min(left, Relaxed);
    let (of, says) = (&OF[kind % KINDS], word(bits));
    of.jobs.fetch_add(1, Relaxed);
    of.took.fetch_add(says.took, Relaxed);
    of.spare.fetch_add(says.spare, Relaxed);
}

/// In place of the engine's function that sleeps until a block or the turn is there.
extern "system" fn sleeps(word: usize, block: u8, first: u8) -> usize {
    let since = Instant::now();
    // SAFETY: the function this stands in for, with its arguments.
    let answer = unsafe { std::mem::transmute::<usize, extern "system" fn(usize, u8, u8) -> usize>(SLEEP.load(Acquire))(word, block, first) };
    let slept = since.elapsed().as_micros() as u64;
    if slept >= SLEPT {
        let kind = super::order::phase().map_or(0, |id| id as usize % KINDS);
        let [times, all] = &OF[kind].stood[usize::from(block != 0)];
        times.fetch_add(1, Relaxed);
        all.fetch_add(slept, Relaxed);
    }
    answer
}

/// What one kind of job took and stood since the last line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Was {
    kind: usize,
    jobs: u32,
    took: u32,
    spare: u32,
    /// For its turn and for a block: how often, and microseconds.
    stood: [[u64; 2]; 2],
}

/// The words for the line: of `frames` frames with `left` spare blocks at the least all together and `none` with none; of the kinds in `all`, the three that
/// took the most blocks a job; and, where somebody looks (`looks`), who stood the longest for a block and for its turn.
fn says(frames: u32, left: u64, none: u32, all: &[Was], looks: bool, name: impl Fn(usize) -> String) -> String {
    if frames == 0 {
        return String::new();
    }
    let mut most: Vec<&Was> = all.iter().filter(|was| was.jobs > 0 && was.took > 0).collect();
    most.sort_by_key(|was| std::cmp::Reverse(u64::from(was.took) * 1000 / u64::from(was.jobs)));
    let each = |sum: u32, was: &Was| f64::from(sum) / f64::from(was.jobs);
    let most: Vec<_> =
        most.iter().take(3).map(|&was| format!("{} {:.1} a job ({:.1} of them spare ones)", name(was.kind), each(was.took, was), each(was.spare, was))).collect();
    let stood = |reason: usize| {
        let mut who: Vec<&Was> = all.iter().filter(|was| was.stood[reason][0] > 0).collect();
        who.sort_by_key(|was| std::cmp::Reverse(was.stood[reason][1]));
        let who: Vec<_> = who
            .iter()
            .take(3)
            .map(|was| {
                let [times, all] = was.stood[reason];
                let whose = if was.kind == 0 { "no job".to_owned() } else { name(was.kind) };
                format!("{whose} {times} times, {:.2} ms each", all as f64 / 1000.0 / times as f64)
            })
            .collect();
        if who.is_empty() { "nobody".to_owned() } else { who.join(", ") }
    };
    format!(
        "; blocks for commands: at the least {:.0} spare ones were left in a frame, none in {:.0} % of {frames} frames; the most taken: {}",
        left as f64 / f64::from(frames),
        f64::from(none) * 100.0 / f64::from(frames),
        if most.is_empty() { "none".to_owned() } else { most.join(", ") },
    ) + &if looks { format!("; stood for a block: {}; for their turn: {}", stood(1), stood(0)) } else { format!(" ({SWITCH}=1: what they stand for)") }
}

/// What was taken and stood since the last time, for the line "recording:"; `name` is a kind's name. Nothing where nothing is read.
pub(super) fn said(name: impl Fn(usize) -> String) -> String {
    if SPARE_AT.load(Relaxed) == 0 {
        return String::new();
    }
    let all: Vec<Was> = OF
        .iter()
        .enumerate()
        .map(|(kind, of)| Was {
            kind,
            jobs: of.jobs.swap(0, Relaxed),
            took: of.took.swap(0, Relaxed),
            spare: of.spare.swap(0, Relaxed),
            stood: of.stood.each_ref().map(|reason| reason.each_ref().map(|n| n.swap(0, Relaxed))),
        })
        .collect();
    says(FRAMES.swap(0, Relaxed), LEFT.swap(0, Relaxed), NONE_LEFT.swap(0, Relaxed), &all, SLEEP.load(Relaxed) != 0, name)
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    // SAFETY: the mapped image, by contract.
    let is = |rva: usize, bytes: &[u8]| (unsafe { std::slice::from_raw_parts((base + rva) as *const u8, bytes.len()) }) == bytes;
    if !(is(TAKES_SPARE.0, &TAKES_SPARE.1) && is(COUNTS_OWN.0, &COUNTS_OWN.1) && is(COUNTS_SPARE.0, &COUNTS_SPARE.1)) {
        tracing::warn!("the engine: where a recording job takes its blocks is other code than this counts on: the log's line \"recording:\" says nothing of them");
        return;
    }
    SPARE_AT.store(base + SPARE, Relaxed);
    if !xiaohu_native_core::switch::on(SWITCH) {
        return;
    }
    // SAFETY: by contract; the bytes are compared, and ours takes and gives what the engine's does.
    match unsafe { xiaohu_native_loader::detour(base + SLEEPS.0, &SLEEPS.1, &[], sleeps as *const () as usize, &SLEEP) } {
        Ok(()) => tracing::info!("the engine: the log's line \"recording:\" says what recording jobs stand for, a block or their turn ({SWITCH}=0: not)"),
        Err(e) => tracing::warn!("the engine: without what {SWITCH} stands for: at +{:#x}: {e}", SLEEPS.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_places_name_the_spare_count() {
        // `mov ecx, [rip + d]`: six bytes, the displacement in the last four.
        let d = i32::from_le_bytes(TAKES_SPARE.1[2..].try_into().unwrap());
        assert_eq!((TAKES_SPARE.0 + 6).wrapping_add_signed(d as isize), SPARE);
        // One block of its own is a one in the second byte; a spare one is that in the first (it may take one more) and in the third.
        assert_eq!(u32::from_le_bytes(COUNTS_OWN.1[3..].try_into().unwrap()), 0x100);
        assert_eq!(u32::from_le_bytes(COUNTS_SPARE.1[3..].try_into().unwrap()), 0x1_0001);
        // Ten bytes of whole instructions, and the place the recording threads' change has (`+0x37A5D`) lies behind them and the next one.
        assert!(SLEEPS.0 + SLEEPS.1.len() + 3 <= 0x3_7A5D);
    }

    #[test]
    fn a_word_is_read_as_the_engine_writes_it() {
        assert_eq!(word(0), Word { took: 0, spare: 0 });
        // It may take three, takes them, and then two spare ones: each of those is one more it may take, one more taken, and one spare one.
        let bits = 3 + 3 * 0x100 + 2 * 0x1_0001 + 2 * 0x100;
        assert_eq!(word(bits), Word { took: 5, spare: 2 });
        // Its turn, with a waiter's tag above it: neither is a number of blocks.
        assert_eq!(word(0x3200_0000 | 44 | 7 << 8), Word { took: 7, spare: 0 });
    }

    #[test]
    fn the_line_names_who_took_the_most_and_who_stood() {
        let name = |kind: usize| format!("job {kind}");
        assert_eq!(says(0, 0, 0, &[], true, name), "");
        let all = [
            Was { kind: 0, stood: [[0, 0], [2, 300]], ..Was::default() },
            Was { kind: 1, jobs: 300, took: 9000, spare: 9000, ..Was::default() },
            Was { kind: 11, jobs: 300, took: 4200, spare: 2700, stood: [[0, 0], [250, 500_000]] },
            Was { kind: 15, jobs: 300, took: 300, spare: 0, stood: [[3, 1_200], [0, 0]] },
            Was { kind: 30, jobs: 300, took: 0, spare: 0, ..Was::default() },
            Was { kind: 66, jobs: 600, took: 3000, spare: 600, ..Was::default() },
        ];
        assert_eq!(
            says(300, 1200, 75, &all, true, name),
            "; blocks for commands: at the least 4 spare ones were left in a frame, none in 25 % of 300 frames; the most taken: job 1 30.0 a job (30.0 of them spare \
             ones), job 11 14.0 a job (9.0 of them spare ones), job 66 5.0 a job (1.0 of them spare ones); stood for a block: job 11 250 times, 2.00 ms each, no job 2 \
             times, 0.15 ms each; for their turn: job 15 3 times, 0.40 ms each"
        );
        // Nobody looks at who stands: the line says how to.
        assert_eq!(
            says(10, 460, 0, &all[4..5], false, name),
            "; blocks for commands: at the least 46 spare ones were left in a frame, none in 0 % of 10 frames; the most taken: none (XIAOHU_NATIVE_PC_JOB_WAITS=1: what \
             they stand for)"
        );
    }

    #[test]
    fn nothing_is_read_before_it_is_in_place() {
        // (As in every test: no address is known, so no word of a job that is none is looked at.)
        assert_eq!(SPARE_AT.load(Relaxed), 0);
        assert_eq!(spare_left(), None);
        took(0x1000);
        recorded(11);
        assert_eq!(OF[11].jobs.load(Relaxed), 0);
        assert_eq!(said(|kind| kind.to_string()), "");
    }
}
