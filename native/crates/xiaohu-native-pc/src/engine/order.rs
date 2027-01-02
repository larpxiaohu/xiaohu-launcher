//! Which of a frame's recording jobs the engine's threads take first.
//!
//! The render thread cuts a frame into some fifty jobs, a stretch of its draws and dispatches each, and puts them into a ring in the frame's order; the
//! recording threads take the oldest there is. On the console recording is cheap and no job stands out. On a PC one does: in the city (583 frames of a
//! drive on a Ryzen 7 7800X3D, 54 ms of recording a frame on eight threads) the lighting's took 9.6 ms. It stands so far back in the ring that it was
//! begun 3.9 ms after the first one, and in 572 of those frames it was the last one done, after 13.9 ms, while the other threads had nothing left.
//!
//! So a thread that comes for a job gets the longest one that waits, if the others would hardly be done with the rest before it ([`choice`]). All the
//! others keep the frame's order, in which the card runs their lists. For the jobs of those frames that comes to 10.0 ms, and 9.6 would be the least.
//!
//! Some jobs cannot begin at once: all are queued together, and the thread stands in such a one until the engine knows what is seen of it. Taken too
//! early it is done no sooner, and its thread is missing for the others. So none is taken ahead of its turn before it can begin ([`ready_at`]). That and
//! how long a job takes is measured whenever one is recorded, so the choice follows the place, the settings and the PC.
//!
//! The engine hands the memory for commands out in the jobs' order: the first one that is not done can always go on, one far behind it waits until those
//! before it are done. Were every thread in a job it took ahead of its turn, the first one could wait in the ring for them, and they for it. So half of
//! the threads keep the order.
//!
//! That memory, as the program has it (read there on 31 Dec 2026; no run has shown that a job stands for it): as many blocks as the title's settings say, and
//! in every log of ours that is 216 of 128 KiB (`render/hooks.rs`: "the frames' data (216 pages of 131072 bytes"). The 32 of 256 KiB in its code (`+0x5C5FF4A`)
//! are for settings that say nothing. A frame shares out four fewer than there are (`+0x43C3A32`; `+0x43C3A45` calls `+0x7D1550`): 212. A fifth of them, 42, and
//! what the shares leave are spare, for every job (`+0x9C3D7EC`). The others go by place to the first jobs that are not done (`+0x9C3D7F0`), and what a job
//! leaves when it ends goes to those behind it, no
//! farther than four places from the front (`+0x4DEB640`). The job whose turn it is takes without a limit (the render thread gives the turns in the frame's
//! order, `+0x55ACF10`). A thread keeps the rest of its block from job to job. When that is full, the job it is in takes another one: of its own share, else
//! a spare one, and where there is none its thread sleeps (`+0x49B0`, `+0x37A50`) until a job in front of it ends and leaves it something, or until its turn
//! comes. So a job far back that is taken early stands in its middle, for as long as the jobs taken ahead of their turn before it (the lighting's two, above
//! all) keep the spare blocks. With 42 spare ones and more that is far less likely than with the eight that 28 would leave, and no run has told this wait from
//! the others a job has in its middle. `XIAOHU_NATIVE_PC_RECORDING_BLOCKS=<pages>` (`recording_blocks.rs`, off) adds so many to the settings' number, to find out.
//! (Read again for the water, which ends when the lighting in front of it does and long before its turn: a spare block does not come back when its job ends, and
//! every job that is not among the first that are not done lives on them. [`super::blocks`] has that, and the log's line says how many were left and, with
//! `XIAOHU_NATIVE_PC_JOB_WAITS=1`, who stood for one.)
//!
//! Whoever records a long job goes before the engine's other threads as long as it does ([`raise`]): the engine's workers stand above its recording
//! threads, and pushed the lighting's off its processor twelve times a frame.
//!
//! `XIAOHU_NATIVE_PC_SHORT_JOBS_FIRST` (on by itself with 12 usable processors or fewer and not on Wine, `0`: not; `1`: on every PC): so does whoever records a
//! short one, for the card gets its list no sooner than those before it, and with few processors the engine's workers keep those threads waiting. Beside slow
//! cores (six fast and eight slow have twenty usable processors) workers still look on and there are eight recording threads, so it stays off by itself there.
//! It never stands as high as a long one: with 12 fast processors or fewer it goes no higher than the engine's workers do there.
//!
//! `XIAOHU_NATIVE_PC_SHORT_FIRST=1` (off until it is measured; the part `short_first`): the same on a PC where that switch is not on, and able to take turns.
//! With sixteen processors the thirteen workers and eight recording threads are more than there are, and the workers stand higher. In four city drives on a
//! quiet Ryzen 7 9800X3D (1 Jan 2027, 66 stretches of 300 frames) the recording of the slowest hundredth of the frames ended 1.6 ms behind the middle one's
//! while the game's own threads had less than 8 processors, and 4.3 ms with more than 12.5, as where much is streamed; the slowest frames were 3.8 and
//! 6.9 ms over the middle one. On a busy PC short jobs (the last effects, the interface, the sun's far shadows) ended some 45 of 100 frames.
//! That those threads were pushed off their processors is reckoned from this; no log has it.
//!
//! `XIAOHU_NATIVE_PC_FULL_PC=1` (off; the part `full_pc`): so does it where short jobs do not go first all the time, while other programs leave no processor free
//! (`render/meanwhile.rs`: over some twenty frames less than one was idle, and others had one or more). Then a short job's thread, which stands where theirs
//! do, waits until Windows takes one of them off: a player's log had one or two frames of a hundred whose recording took 31 ms, not 9. Where short jobs go
//! first anyway it has nothing to do, and says so at the start. While the PC is full it also looks how much of each job its thread ran, with the part held off
//! for its turn too: the line of a long frame has that. (Once in one recording job the engine gives its processor away, [`super::one_shot`]. By what Windows
//! says of `Sleep(0)` a thread above the usual rank gives it to nobody of another program's. The update's thread does the same and is no recording thread:
//! on a PC with more than twelve processors only `XIAOHU_NATIVE_PC_KEEP_YIELD=1` keeps that one's.)
//!
//! `XIAOHU_NATIVE_PC_FAST_CORES=1` (off): beside slow cores, whoever records a long job does so on a fast one as long as it does. Windows mostly puts it there
//! by itself. On such a processor the log says how often it did not for the lighting, and how long that took then: more than that the switch cannot win.
//!
//! With `XIAOHU_NATIVE_PC_LIGHT_HALVES=1` (off) the lighting is two jobs ([`super::light_halves`]). The engine has one number for both, but the times of each
//! are kept apart here. Whether they are long is asked of both together ([`Waits::pair`]), so neither is a short job because of where the cut lies. The first goes as
//! early as the longer of the two would ([`Waits::leads`]): no thread takes the second as long as the first is in the ring, for a second half in work and a first one
//! that waits behind other jobs would hold up the engine's memory for commands. And both together are one job ahead of its turn, not two, as long as one thread
//! is left that keeps the order ([`State::may_take`]).
//!
//! `XIAOHU_NATIVE_PC_LONG_JOB_US` (3000; 500 to 10000) is from how many microseconds on a job is a long one.
//!
//! `XIAOHU_NATIVE_PC_TAIL_FIRST=1` (off until it is measured; the part `tail_first`): where the lighting is two jobs it is no longer what ends a frame. With twelve
//! processors (six recording threads) the water did, in 86 to 97 of 100 frames: 1.85 ms, begun after 4.0, while the other threads had nothing left. It is no
//! long job, so it kept its turn. Now and then it was one all the same: taken at 0.4 it stood in its middle for a block of that memory, took 3.9 ms so, and by
//! that stayed a long one, with a thread that did nothing for 2 ms of each frame. [`ready_at`] sees only what a thread stands before a job begins. So with the
//! part, of the jobs in the last quarter of a frame ([`is_tail`]; never the lighting): one of [`TAIL`] and more may go ahead of its turn, and what it takes in its
//! turn is kept apart ([`Kind::own`]). What it takes longer than that when it went ahead it stood, and it is tried later by as much ([`Kind::from`]). One of
//! which nobody knows yet what it takes in its turn keeps its turn once, however long it is: else it would stand in every frame, and nobody would learn it.
//! All other jobs are as without the part. The render thread queues a frame's jobs one after the other while threads take the first of them: until what sends
//! a thread to sleep is seen behind the last, the frame before says how many are still to come ([`State::jobs_before`]), so that what is last just then is not
//! taken for the frame's end. What it cannot see: a job that goes ahead takes spare blocks, and one of the lighting's may stand for those.
//!
//! `XIAOHU_NATIVE_PC_EARLY_LONG=1` (off until it is measured; the part `early_long`): lowers the promotion floor to [`EARLY_LONG_US`] across the whole ring,
//! widens the balance gate to `3 * (threads - 1)` so 2–3.5 ms jobs start near `t = 0` instead of waiting for the ring total to drain, allows up to
//! `threads - 2` threads ahead of order ([`may_go_ahead_early`]), skips a ring head known by `ready_at` to be unready for the oldest ready job behind it
//! while leaving at least one thread for the head, uses `own`/`from` learning for every non-lighting kind, and falls back to the stock scheduler whenever
//! spare command blocks drop to [`EARLY_SPARE_FLOOR`] or fewer.
//!
//! `XIAOHU_NATIVE_PC_JOB_ORDER=0` leaves all of it as the engine has it. What was measured is in the log either way.
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::light_halves::{self, Half};
use super::own_core;
use super::parts::{EARLY_LONG, FAST_CORES, FULL_PC, OWN_CORE, RANK_CACHE, SHORT_FIRST, STREAM_YIELD, TAIL_FIRST, WORKERS_YIELD_RECORD};
use crate::system::cores;
use xiaohu_native_game::hooks::{Hooks, PhaseRing};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows_sys::Win32::System::Threading::{WaitOnAddress, WakeByAddressAll};

/// The engine numbers its kinds of jobs; there are fewer than so many. And no more than so many wait at once.
const KINDS: usize = 256;
const MOST: usize = 128;
/// What the second half of the lighting counts as here. (The engine has less than a hundred kinds.)
const SECOND_HALF: usize = KINDS - 1;

/// The least a job has to take to go ahead of its turn (microseconds): a shorter one cannot hold the frame up by much, wherever it stands. That is without a word of
/// the player's ([`long_from`]).
const LONG: u32 = 3_000;

/// The same with [`TAIL_FIRST`], for the jobs at a frame's end ([`is_tail`]): they are what is left when the threads run out of work.
const TAIL: u32 = 1_200;
/// The least a job has to take to go ahead of its turn with [`EARLY_LONG`] (microseconds).
const EARLY_LONG_US: u32 = 1_000;
/// When spare command blocks drop to this count or fewer, [`EARLY_LONG`] falls back to the stock scheduler so early jobs do not starve the ring for blocks.
const EARLY_SPARE_FLOOR: u32 = 6;

/// A job that takes no more than this longer than usual did not stand (microseconds).
const STOOD: u32 = 300;

/// Whether a job with so many others behind it in the ring is one of a frame's last, where the frame has so many jobs: of its last quarter.
fn is_tail(behind: usize, jobs: u32) -> bool {
    behind as u64 * 4 < u64::from(jobs)
}

/// The same with what `XIAOHU_NATIVE_PC_LONG_JOB_US` says.
fn long_from(said: Option<&str>) -> u32 {
    const SWITCH: &str = "XIAOHU_NATIVE_PC_LONG_JOB_US";
    match said.map(str::trim) {
        None | Some("") => LONG,
        Some(said) => said.parse().map_or_else(
            |_| {
                tracing::warn!("the engine: {SWITCH} is a number of microseconds, 500 to 10000; it stays {LONG}");
                LONG
            },
            |us: u32| us.clamp(500, 10_000),
        ),
    }
}

/// What is known of a kind of job, in microseconds; moments are counted from when the frame's first job was queued.
#[derive(Default)]
struct Kind {
    /// How long it takes to record, on average (nought: none was recorded yet).
    takes: AtomicU32,
    /// When a thread took it last, and from when on it can begin.
    taken: AtomicU32,
    ready: AtomicU32,
    /// When it begins, on average: for the log.
    begins: AtomicU32,
    /// How long it takes without what it stands in its middle, and from when on it need not stand there (nought: not known). Only with [`TAIL_FIRST`].
    own: AtomicU32,
    from: AtomicU32,
    /// Of the last one: how long it took, what of that its thread ran, and how long one took on average before it. (Only for `render/stages.rs`; what it ran
    /// only where somebody wants to know.)
    latest: [AtomicU32; 3],
}

/// A job a thread took out of the ring.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Took {
    kind: usize,
    /// Others were before it.
    ahead: bool,
}

thread_local! {
    /// The job this thread is about to record.
    static TOOK: Cell<Option<Took>> = const { Cell::new(None) };
    /// Whether the pending [`TOOK`] job incremented `halves_ahead`.
    static TOOK_HALF: Cell<bool> = const { Cell::new(false) };
    /// When this thread took that job out of the ring `(kind, us since frame start)`: kept per-thread so concurrent workers of the same kind
    /// (such as `g-buffer, opaque`) do not overwrite each other's `taken` timestamp before `ready_at` reads it.
    static TAKEN_AT: Cell<Option<(usize, u32)>> = const { Cell::new(None) };
    /// How long the one it records usually takes (microseconds; nought: it records none that was in the ring).
    static TAKES: Cell<u32> = const { Cell::new(0) };
    /// The render phase this thread is recording right now.
    static PHASE: Cell<Option<u32>> = const { Cell::new(None) };
}

/// The frames since the last line in the log.
struct Tally {
    frames: u32,
    jobs: u64,
    /// How many were done within each tenth of a millisecond.
    done: [u32; 600],
    /// Until the next frame's first job was queued, all together (microseconds).
    rest: u64,
    /// How often each kind was the last one done.
    last: [u32; KINDS],
    /// Of the frames with lighting, how many there were; all together: what their jobs took, when the last of the others was done, and by how much sooner the
    /// frame could have been done had the lighting been two jobs ([`sooner`]). And in how many that is half a millisecond or more.
    lit: u32,
    work: u64,
    others: u64,
    sooner: u64,
    much: u32,
    /// Of the frames with the lighting in two halves, how many there were; all together: how long the first and the second took, and from the beginning of the one
    /// to that of the other and until both were done.
    halved: u32,
    halves: [u64; 4],
}

impl Tally {
    const NONE: Tally = Tally { frames: 0, jobs: 0, done: [0; 600], rest: 0, last: [0; KINDS], lit: 0, work: 0, others: 0, sooner: 0, much: 0, halved: 0, halves: [0; 4] };

    /// So many of a hundred frames were done after so many milliseconds.
    fn within(&self, of_hundred: u32) -> f32 {
        let wanted = (self.frames * of_hundred).div_ceil(100);
        let mut seen = 0;
        let at = self.done.iter().position(|n| {
            seen += n;
            seen >= wanted
        });
        at.unwrap_or(self.done.len()) as f32 / 10.0
    }
}

struct State {
    ring: &'static PhaseRing,
    /// Offset of the phase number inside the engine's invoke record ([`xiaohu_native_game::hooks::RenderPhases::id`]).
    id: usize,
    names: &'static [(u32, &'static str)],
    /// The engine's function that locks the ring, and its count of recording threads.
    lock: usize,
    threads: usize,
    /// Whether anything is changed.
    on: bool,
    /// From when on a job is a long one ([`long_from`]).
    long: u32,
    kinds: [Kind; KINDS],
    since: Instant,
    /// The frame under way: when its first job was queued (microseconds after `since`), how many there are, and which was done last, and when: that times
    /// 256, and its kind.
    began: AtomicU64,
    jobs: AtomicU32,
    last: AtomicU32,
    /// How many jobs the frame before had (nought: nobody counted them). Only for [`TAIL_FIRST`], while the frame under way is still queued.
    jobs_before: AtomicU32,
    /// The lighting's kind, and of the frame under way: when it began and when it was done, when the last of the others was, and what all of them took
    /// (microseconds). Only for the log.
    lighting: Option<usize>,
    /// The planar mirror reflection pass's kind (`"mirror reflection"`).
    mirror: Option<usize>,
    lit: [AtomicU32; 2],
    /// Of its two halves, if it has them: when each began, and when it was done.
    halves: [[AtomicU32; 2]; 2],
    /// Which half a job is, by the record the engine queues it with.
    half: unsafe fn(usize) -> Option<Half>,
    /// Whether [`TAIL_FIRST`] works just now.
    tail: fn() -> bool,
    /// Whether [`EARLY_LONG`] works just now.
    early_long: fn() -> bool,
    /// How many spare command blocks are left (`None`: unknown).
    spare_left: fn() -> Option<u32>,
    /// Since the last log line, with [`EARLY_LONG`]: `[promoted ahead, skipped unready head, held back by spare-block floor]`.
    early_stats: [AtomicU64; 3],
    /// Whether short jobs go before the engine's other threads now ([`short_ones_now`]; a test says so itself).
    short: fn() -> bool,
    others: AtomicU32,
    work: AtomicU32,
    /// Where there are slow cores, of the lighting since the last line: how often it was on a fast one at both ends and what that took (microseconds), and the
    /// same of the other times.
    lit_on: [[AtomicU64; 2]; 2],
    /// Whether the lighting is to have a core for itself ([`own_core`]).
    pays: own_core::Pays,
    /// How many threads are in a job they took ahead of its turn, and how many of those in a half of the lighting.
    ahead: AtomicU32,
    halves_ahead: AtomicU32,
    tally: Mutex<Tally>,
}

static STATE: OnceLock<State> = OnceLock::new();
/// The engine's functions these stand in for.
static RECORD: AtomicUsize = AtomicUsize::new(0);
static MADE: AtomicUsize = AtomicUsize::new(0);
/// Latest completed world-recording frame packed as `(done_us: u32, span_us: u32)` for [`super::threads_async`]'s live CPU-limit guard,
/// plus a monotonic sequence counter so the guard processes each recorded frame at most once.
static LAST_RECORDING: AtomicU64 = AtomicU64::new(0);
static RECORDING_SEQ: AtomicU64 = AtomicU64::new(0);
/// Minimum jobs in a frame to count as a world frame (menus and loading screens have ~12–14 jobs).
const WORLD_JOBS: u32 = 25;

const fn pack_recording(done_us: u32, span_us: u32) -> u64 {
    ((done_us as u64) << 32) | span_us as u64
}

const fn unpack_recording(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

/// A job that waits.
#[derive(Clone, Copy, Debug, Default)]
struct Waits {
    takes: u32,
    ready: bool,
    /// Whether `k.ready > now` (waiting on culling before `invoke()`), ignoring mid-job `from`/`own` which do not apply at the ring head.
    head_unready: bool,
    /// How long the job takes that no thread takes before this one: the second half of the lighting behind the first.
    leads: u32,
    /// It is a half of the lighting: how long both take together, by turns or not. (Any other job: nothing.)
    pair: Option<u32>,
    /// With [`TAIL_FIRST`]: one of a frame's last jobs, which is long from [`TAIL`] on.
    tail: bool,
}

impl Waits {
    /// Whether it is long enough to go ahead of its turn, and for how long it counts beside others that are.
    fn counts(&self, long: u32) -> Option<u32> {
        let long = if self.tail { long.min(TAIL) } else { long };
        let own = self.takes.max(self.leads);
        (self.together() >= long).then(|| own.max(long))
    }

    fn together(&self) -> u32 {
        self.takes.max(self.pair.unwrap_or(0))
    }
}

/// Which jobs a thread may take ahead of their turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum May {
    Nothing,
    /// The other half of the one that is under way ahead of its turn.
    OtherHalf,
    Any,
}

/// So many of `threads` recording threads may be in a job they took ahead of its turn at once: half of them, or with `XIAOHU_NATIVE_PC_JOBS_AHEAD=1` (off until it is
/// measured) all but three where that is more. The three keep the order, so that the first job of the ring always finds one.
/// (Whose idea it is: CREDITS.md.)
fn may_go_ahead(threads: u32, more: bool) -> u32 {
    if more { threads.saturating_sub(3).max(threads / 2) } else { threads / 2 }
}

/// With [`EARLY_LONG`]: all but two threads may run ahead of order (where that is more than half), leaving two threads to drain the ring head.
fn may_go_ahead_early(threads: u32) -> u32 {
    threads.saturating_sub(2).max(threads / 2)
}

fn more_go_ahead() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_JOBS_AHEAD"))
}

/// Which of the jobs that wait (the oldest first) one of `threads` threads is to record now: the oldest, unless there is one that can begin and takes at
/// least `long` ([`LONG`]), and at least half as long as the rest would keep the others busy. (How long a job takes has in it what its thread stood, so the rest
/// looks longer than it is, and what begins just in time ends the frame.) The longest of those, if there are several. Two halves of a job are asked for what they
/// take together.
fn choice(waits: &[Waits], threads: u32, long: u32, may: May) -> usize {
    let all: u64 = waits.iter().map(|w| u64::from(w.takes)).sum();
    let others = 2 * u64::from(threads.max(2) - 1);
    let mut chosen = (0, 0);
    for (k, w) in waits.iter().enumerate() {
        let may = match may {
            May::Nothing => false,
            May::OtherHalf => w.pair.is_some(),
            May::Any => true,
        };
        let Some(counts) = w.counts(long).filter(|_| may && w.ready) else { continue };
        if counts > chosen.1 && u64::from(w.together()) * others >= all.saturating_sub(u64::from(w.takes)) {
            chosen = (k, counts);
        }
    }
    chosen.0
}

/// Like [`choice`], for [`EARLY_LONG`]:
/// * promotes any ready job of at least `long` (down to [`EARLY_LONG_US`]) using a `3 * (threads - 1)` balance gate so 2–3.5 ms jobs start near `t = 0`;
/// * when no job is promoted and the ring head (`waits[0]`) is known to be unready before `invoke()` (`head_unready`), and `skip_head` is true
///   (at least one other thread remains to serve the head in order), picks the oldest ready job behind it instead of stalling a worker on the head.
/// Returns `(chosen, skipped_unready_head)`.
fn choice_early(waits: &[Waits], threads: u32, long: u32, may: May, skip_head: bool) -> (usize, bool) {
    if waits.is_empty() {
        return (0, false);
    }
    let all: u64 = waits.iter().map(|w| u64::from(w.takes)).sum();
    let others = 3 * u64::from(threads.max(2) - 1);
    let mut chosen = (0usize, 0u32);
    for (k, w) in waits.iter().enumerate() {
        let allowed = match may {
            May::Nothing => false,
            May::OtherHalf => w.pair.is_some(),
            May::Any => true,
        };
        let Some(counts) = w.counts(long).filter(|_| allowed && w.ready) else { continue };
        if counts > chosen.1 && u64::from(w.together()) * others >= all.saturating_sub(u64::from(w.takes)) {
            chosen = (k, counts);
        }
    }
    if chosen.1 > 0 {
        return (chosen.0, false);
    }
    if skip_head && waits[0].head_unready {
        if let Some(k) = waits.iter().enumerate().skip(1).find_map(|(k, w)| w.ready.then_some(k)) {
            return (k, true);
        }
    }
    (0, false)
}

/// By how much sooner a frame would be done at the most if its lighting, which `began` and was `done` then, were two halves side by side: no sooner than one
/// half, than the last of the others as they were (`others`), and than the threads could do all of the work were none ever idle (`share`).
fn sooner([began, done]: [u32; 2], others: u32, share: u32) -> u32 {
    let half = began + done.saturating_sub(began) / 2;
    done.saturating_sub(half.max(others).max(share))
}

/// From when on a job can begin, after one that was thought to at `before` was taken at `taken` and began at `began`. If its thread stood in between it could
/// not sooner. One that began at once may have been ready for longer: a little earlier is tried the next time.
fn ready_at(before: u32, taken: u32, began: u32) -> u32 {
    if began > taken.saturating_add(STOOD) {
        if before == 0 { began } else { before - before / 4 + began / 4 }
    } else {
        let at = before.min(began);
        at - at.div_ceil(64)
    }
}

/// What is known of a job that began at `began` and took `took`, in its turn or `ahead` of it: how long it takes by itself (`own`; nought: nobody knows), and
/// from when on it need not stand. Ahead of its turn it stood if it took longer than by itself by more than [`STOOD`], and by more than an eighth: a frame
/// with more to record is no wait.
fn learnt([own, from]: [u32; 2], ahead: bool, began: u32, took: u32) -> [u32; 2] {
    if !ahead {
        // (As [`ready_at`] has it for one that began at once: a little earlier is tried the next time.)
        return [average(own, took.max(1)), ready_at(from, began, began)];
    }
    if own == 0 {
        return [own, from];
    }
    let longer = took.saturating_sub(own);
    let stood = if longer > STOOD.max(own / 8) { longer } else { 0 };
    // (Ahead of its turn only a shorter time counts: it may have stood a little, and in small steps that would be taken for its work.)
    [if took < own { average(own, took.max(1)) } else { own }, ready_at(from, began, began.saturating_add(stood))]
}

/// The average `before` (nought: there is none) with another reading: an eighth of it, and one far longer than usual counts as four times that.
fn average(before: u32, now: u32) -> u32 {
    if before == 0 {
        return now;
    }
    let now = now.min(before.saturating_mul(4).max(1_000));
    (before - before / 8).saturating_add(now / 8)
}

/// Puts one of the pointers a ring of `len` at `slots` holds behind `read`, the one last taken, in front of the others there, which keep their order.
///
/// # Safety
/// `slots` points to `len` pointers that nobody else touches now, and `read` and `chosen` are below `len`.
unsafe fn put_first(slots: *mut usize, len: usize, read: usize, chosen: usize) {
    // SAFETY (all of it): below `len`, by contract.
    let at = |k: usize| unsafe { slots.add((read + 1 + k) % len) };
    unsafe {
        let job = at(chosen).read();
        for k in (0..chosen).rev() {
            at(k + 1).write(at(k).read());
        }
        at(0).write(job);
    }
}

/// How long the job that this thread records usually takes (microseconds; nought: nobody knows, or it records none).
pub(crate) fn takes() -> u32 {
    TAKES.get()
}

#[cfg(test)]
thread_local! {
    static TEST_MIRROR: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn set_test_mirror(on: bool) {
    TEST_MIRROR.set(on);
}

/// Whether the job that this thread records is the lighting. (Of its two halves the second: there is one of what is kept for that job, and the second ends it.)
pub(crate) fn lights() -> bool {
    !light_halves::is_first() && STATE.get().is_some_and(|s| is_this(s.lighting, PHASE.get()))
}

/// Whether the job that this thread records is the planar mirror reflection pass.
pub(crate) fn is_mirror() -> bool {
    #[cfg(test)]
    if TEST_MIRROR.get() {
        return true;
    }
    STATE.get().is_some_and(|s| is_this(s.mirror, PHASE.get()))
}

/// Whether a thread that records `phase` records the kind `lighting`. (Neither of the two is known: no.)
fn is_this(lighting: Option<usize>, phase: Option<u32>) -> bool {
    lighting.is_some() && phase.map(|id| id as usize) == lighting
}

/// The rank of a thread that goes before the engine's. (Where there are few processors the driver's own threads need one too, and the engine's stand lower.)
pub(crate) fn above_the_rest() -> THREAD_PRIORITY {
    static RANK: OnceLock<THREAD_PRIORITY> = OnceLock::new();
    *RANK.get_or_init(|| rank_with(xiaohu_native_core::processors::fast()))
}

/// The same with so many fast processors: it is for those that all of them ask, whatever slow ones there are beside them.
fn rank_with(fast: usize) -> THREAD_PRIORITY {
    if fast > 12 { THREAD_PRIORITY_TIME_CRITICAL } else { THREAD_PRIORITY_HIGHEST }
}

/// The rank of whoever records a short job, where that of a long one is `long`: below it.
fn rank_of_short(long: THREAD_PRIORITY) -> THREAD_PRIORITY {
    if long == THREAD_PRIORITY_TIME_CRITICAL { THREAD_PRIORITY_HIGHEST } else { THREAD_PRIORITY_ABOVE_NORMAL }
}

const SHORT_JOBS_SWITCH: &str = "XIAOHU_NATIVE_PC_SHORT_JOBS_FIRST";

fn short_ones_too() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::few::on_twelve_or_fewer(SHORT_JOBS_SWITCH);
        tracing::info!(
            "the engine: whoever records a short job {} ({SHORT_JOBS_SWITCH})",
            if on { "goes before the engine's other threads too" } else { "stands where the engine has it" }
        );
        on
    })
}

/// Whether other programs leave this one no processor free just now, where [`FULL_PC`] is in place ([`install`]): also while it is held off for its turn.
fn pc_full() -> bool {
    FULL_PC.is_in_place() && crate::render::pc_is_full()
}

/// Whether whoever records a short job goes before the engine's other threads just now: all the time, by [`SHORT_FIRST`], or while the PC is full.
fn short_ones_now() -> bool {
    short_ones_too() || (SHORT_FIRST.is_in_place() && SHORT_FIRST.works()) || (FULL_PC.works() && pc_full())
}

/// Whether short recording jobs go higher only because this process has twelve usable processors or fewer (not on Wine).
pub(super) fn short_jobs_by_few() -> bool {
    STATE.get().is_some_and(|s| s.on) && std::env::var_os(SHORT_JOBS_SWITCH).is_none() && xiaohu_native_core::few::twelve_or_fewer()
}

/// The calling thread has this rank from now on, unless it stands higher. What it was before, if it has to be put back.
fn raise(rank: THREAD_PRIORITY) -> Option<i32> {
    // SAFETY: the calling thread's own.
    unsafe {
        let me = GetCurrentThread();
        let own = GetThreadPriority(me);
        ((-15..rank.0).contains(&own) && SetThreadPriority(me, rank).is_ok()).then_some(own)
    }
}

/// Bumped before and after external priority changes in `system/threads.rs` so cached recording-thread ranks re-read the OS priority.
static RANK_GEN: AtomicU64 = AtomicU64::new(0);
static RANK_CALLS: AtomicU64 = AtomicU64::new(0);
static RANK_JOBS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn rank_changed() {
    if RANK_CACHE.is_in_place() {
        RANK_GEN.fetch_add(1, SeqCst);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeldRank {
    epoch: u64,
    own: i32,
    now: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FinishRank {
    epoch: u64,
    expected_now: i32,
    after: i32,
    clear: bool,
}

thread_local! {
    static HELD_RANK: Cell<Option<HeldRank>> = const { Cell::new(None) };
}

/// Steps a thread's cached priority for one recording job, sparing `GetThreadPriority`/`SetThreadPriority` across consecutive jobs.
/// Returns `Some(FinishRank)` when `finish_rank` must restore the priority after the job runs.
fn step_rank(
    held: &mut Option<HeldRank>,
    epoch: u64,
    target: Option<i32>,
    keep: Option<i32>,
    mut get: impl FnMut() -> i32,
    mut set: impl FnMut(i32) -> bool,
) -> Option<FinishRank> {
    let mut h = match *held {
        Some(mut h) => {
            if h.epoch != epoch {
                let cur = get();
                if cur == h.now {
                    h.epoch = epoch;
                } else {
                    h = HeldRank { epoch, own: cur, now: cur };
                }
            }
            h
        }
        None => {
            target?;
            let cur = get();
            HeldRank { epoch, own: cur, now: cur }
        }
    };
    if !(-15..=15).contains(&h.own) {
        *held = None;
        return None;
    }
    let want = match target {
        Some(t) if (-15..t).contains(&h.own) => t,
        _ => h.own,
    };
    if h.now != want && set(want) {
        h.now = want;
    }
    let after = match keep {
        Some(k) if (-15..k).contains(&h.own) => k,
        _ => h.own,
    };
    if keep.is_none() && h.now == h.own {
        *held = None;
        return None;
    }
    *held = Some(h);
    (h.now > after).then_some(FinishRank { epoch, expected_now: h.now, after, clear: keep.is_none() })
}

/// Restores priority after a job that needed a higher rank than `f.after`, without clobbering an external change made mid-job.
fn finish_rank(
    held: &mut Option<HeldRank>,
    f: FinishRank,
    epoch_now: u64,
    mut get: impl FnMut() -> i32,
    mut set: impl FnMut(i32) -> bool,
) {
    if epoch_now != f.epoch {
        let cur = get();
        if cur != f.expected_now {
            *held = if f.clear { None } else { Some(HeldRank { epoch: epoch_now, own: cur, now: cur }) };
            return;
        }
    }
    let restored = set(f.after);
    if f.clear {
        *held = None;
    } else if let Some(h) = held.as_mut() {
        h.epoch = epoch_now;
        if restored {
            h.now = f.after;
        }
    }
}

/// Drops a cached priority back to `own` when `RANK_CACHE` is turned off mid-run, without clobbering external changes.
fn flush_rank(held: &mut Option<HeldRank>, epoch: u64, mut get: impl FnMut() -> i32, mut set: impl FnMut(i32) -> bool) {
    let Some(h) = held.take() else { return };
    if h.now == h.own {
        return;
    }
    if h.epoch != epoch && get() != h.now {
        return;
    }
    let _ = set(h.own);
}

enum RankRestore {
    Plain(i32, bool),
    Cached(FinishRank, bool),
}

struct RankGuard {
    restore: Option<RankRestore>,
}

impl Drop for RankGuard {
    fn drop(&mut self) {
        let Some(restore) = self.restore.take() else { return };
        match restore {
            RankRestore::Plain(own, count) => {
                if count {
                    RANK_CALLS.fetch_add(1, Relaxed);
                }
                // SAFETY: the calling thread's own.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(own)) };
            }
            RankRestore::Cached(finish, count) => {
                let mut held = HELD_RANK.get();
                let epoch_now = RANK_GEN.load(SeqCst);
                finish_rank(
                    &mut held,
                    finish,
                    epoch_now,
                    || {
                        if count {
                            RANK_CALLS.fetch_add(1, Relaxed);
                        }
                        // SAFETY: the calling thread's own.
                        unsafe { GetThreadPriority(GetCurrentThread()) }
                    },
                    |prio| {
                        if count {
                            RANK_CALLS.fetch_add(1, Relaxed);
                        }
                        // SAFETY: the calling thread's own.
                        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(prio)).is_ok() }
                    },
                );
                HELD_RANK.set(held);
            }
        }
    }
}

fn enter_rank_cached(target: Option<i32>, keep: Option<i32>, count: bool) -> RankGuard {
    let mut held = HELD_RANK.get();
    let epoch = RANK_GEN.load(SeqCst);
    let finish = step_rank(
        &mut held,
        epoch,
        target,
        keep,
        || {
            if count {
                RANK_CALLS.fetch_add(1, Relaxed);
            }
            // SAFETY: the calling thread's own.
            unsafe { GetThreadPriority(GetCurrentThread()) }
        },
        |prio| {
            if count {
                RANK_CALLS.fetch_add(1, Relaxed);
            }
            // SAFETY: the calling thread's own.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(prio)).is_ok() }
        },
    );
    HELD_RANK.set(held);
    RankGuard { restore: finish.map(|f| RankRestore::Cached(f, count)) }
}

fn flush_cached_rank(count: bool) {
    let mut held = HELD_RANK.get();
    if held.is_none() {
        return;
    }
    let epoch = RANK_GEN.load(SeqCst);
    flush_rank(
        &mut held,
        epoch,
        || {
            if count {
                RANK_CALLS.fetch_add(1, Relaxed);
            }
            // SAFETY: the calling thread's own.
            unsafe { GetThreadPriority(GetCurrentThread()) }
        },
        |prio| {
            if count {
                RANK_CALLS.fetch_add(1, Relaxed);
            }
            // SAFETY: the calling thread's own.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(prio)).is_ok() }
        },
    );
    HELD_RANK.set(held);
}

fn rank_cache_line() -> String {
    if !RANK_CACHE.is_in_place() {
        return String::new();
    }
    let calls = RANK_CALLS.swap(0, Relaxed);
    let jobs = RANK_JOBS.swap(0, Relaxed);
    if jobs == 0 {
        String::new()
    } else {
        format!("; rank cache: {calls} priority calls for {jobs} jobs")
    }
}

/// Which background subsystem yielded to active frame recording ([`STREAM_YIELD`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum YieldKind {
    Reads,
    Files,
}

/// Bit-packed recording-window gate for [`STREAM_YIELD`]:
/// - bits 0..8: recording threads currently inside `State::record` (at most 8);
/// - bits 8..16: synchronous waiters (`Left::wait`, `Files::wait`) that must never stall;
/// - bits 16..32: backlog wake epoch bumped when read/file queues reach their high-water mark.
static GATE: AtomicU32 = AtomicU32::new(0);
const RECORDING_MASK: u32 = 0x0000_00FF;
const WAITER_MASK: u32 = 0x0000_FF00;
const WAITER_ONE: u32 = 1 << 8;
const EPOCH_ONE: u32 = 1 << 16;
/// Upper bound on one gap wait so a hitched recording frame can never starve streaming.
const GAP_WAIT_MS: u32 = 12;

static YIELD_READS_WAITS: AtomicU64 = AtomicU64::new(0);
static YIELD_READS_US: AtomicU64 = AtomicU64::new(0);
static YIELD_UNPACK_LOW: AtomicU64 = AtomicU64::new(0);
static YIELD_FILES_WAITS: AtomicU64 = AtomicU64::new(0);
static YIELD_FILES_US: AtomicU64 = AtomicU64::new(0);
static YIELD_URGENT_WAKES: AtomicU64 = AtomicU64::new(0);
static YIELD_BACKLOG_WAKES: AtomicU64 = AtomicU64::new(0);

#[inline]
const fn gate_yields(gate: u32) -> bool {
    (gate & RECORDING_MASK) != 0 && (gate & WAITER_MASK) == 0
}

/// Whether background streaming work should yield to active frame recording right now.
#[inline]
pub(crate) fn stream_yield_active() -> bool {
    STREAM_YIELD.is_in_place()
        && STREAM_YIELD.works()
        && crate::render::frames::of_the_world()
        && gate_yields(GATE.load(Acquire))
}

/// Number of recording threads currently inside `State::record` (`0..=8`, tracked whenever `STREAM_YIELD` or `WORKERS_YIELD_RECORD` is in place).
#[inline]
pub(super) fn recording_active() -> u32 {
    GATE.load(Relaxed) & RECORDING_MASK
}

/// Marks a recording thread active in `GATE` and drops it when the job finishes (or unwinds).
struct RecordingGuard {
    stream_yield: bool,
}

fn enter_recording() -> Option<RecordingGuard> {
    let stream_yield = STREAM_YIELD.is_in_place();
    if !stream_yield && !WORKERS_YIELD_RECORD.is_in_place() {
        return None;
    }
    let prev = GATE.fetch_add(1, AcqRel);
    if stream_yield && (prev & RECORDING_MASK) == 0 && (prev & WAITER_MASK) == 0 && STREAM_YIELD.works() && crate::render::frames::of_the_world() {
        xiaohu_native_sound::set_packets_yield(true);
    }
    Some(RecordingGuard { stream_yield })
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        let prev = GATE.fetch_sub(1, AcqRel);
        if self.stream_yield && (prev & RECORDING_MASK) == 1 {
            xiaohu_native_sound::set_packets_yield(false);
            // SAFETY: static 4-byte atomic; wakes background streaming threads once the last recording job finishes.
            unsafe { WakeByAddressAll(GATE.as_ptr().cast()) };
        }
    }
}

/// Guard held while a thread synchronously waits on reads or file textures (`Left::wait`, `Files::wait`):
/// immediately lifts the recording gate so no frame or loader thread ever stalls on yielded work.
pub(crate) struct UrgentStreamWait(bool);

pub(crate) fn urgent_stream_wait() -> UrgentStreamWait {
    if !STREAM_YIELD.is_in_place() {
        return UrgentStreamWait(false);
    }
    let prev = GATE.fetch_add(WAITER_ONE, AcqRel);
    if (prev & WAITER_MASK) == 0 && (prev & RECORDING_MASK) != 0 {
        YIELD_URGENT_WAKES.fetch_add(1, Relaxed);
        xiaohu_native_sound::set_packets_yield(false);
        // SAFETY: static 4-byte atomic; wakes yielded streaming threads at once.
        unsafe { WakeByAddressAll(GATE.as_ptr().cast()) };
    }
    UrgentStreamWait(true)
}

impl Drop for UrgentStreamWait {
    fn drop(&mut self) {
        if self.0 {
            GATE.fetch_sub(WAITER_ONE, Release);
        }
    }
}

/// Wakes yielded streaming threads early when a read or texture queue reaches its backlog cap.
pub(crate) fn wake_stream_yield() {
    if !STREAM_YIELD.is_in_place() {
        return;
    }
    GATE.fetch_add(EPOCH_ONE, Release);
    YIELD_BACKLOG_WAKES.fetch_add(1, Relaxed);
    // SAFETY: static 4-byte atomic.
    unsafe { WakeByAddressAll(GATE.as_ptr().cast()) };
}

/// Notes one read unpacked at `BELOW_NORMAL` while recording was active.
pub(crate) fn note_unpack_low() {
    YIELD_UNPACK_LOW.fetch_add(1, Relaxed);
}

/// Waits on `gate` until recording ends, an urgent waiter arrives, the backlog epoch advances,
/// `keep_waiting` becomes false, or `timeout_ms` elapses. Must never be called with a lock held.
fn wait_on_gate(gate: &AtomicU32, timeout_ms: u32, mut keep_waiting: impl FnMut() -> bool) -> Duration {
    let began = Instant::now();
    let limit = Duration::from_millis(u64::from(timeout_ms));
    let start_epoch = gate.load(Acquire) & !0xFFFF;
    loop {
        let g = gate.load(Acquire);
        if !gate_yields(g) || (g & !0xFFFF) != start_epoch || !keep_waiting() {
            break;
        }
        let left = limit.saturating_sub(began.elapsed());
        if left.is_zero() {
            break;
        }
        let wait_ms = u32::try_from(left.as_millis()).unwrap_or(timeout_ms).max(1);
        // SAFETY: `gate` is a valid 4-byte `AtomicU32` and `g` is a local 4-byte `u32`.
        let ok = unsafe { WaitOnAddress(gate.as_ptr().cast(), (&raw const g).cast(), 4, wait_ms) };
        if ok == 0 {
            break;
        }
    }
    began.elapsed()
}

/// Yields the calling background thread until the inter-frame gap (or urgent/backlog wake or [`GAP_WAIT_MS`]).
/// Callers must hold no locks when entering.
pub(crate) fn wait_for_gap_counted(kind: YieldKind) {
    let waited = wait_on_gate(&GATE, GAP_WAIT_MS, || STREAM_YIELD.works());
    let us = waited.as_micros() as u64;
    match kind {
        YieldKind::Reads => {
            YIELD_READS_WAITS.fetch_add(1, Relaxed);
            YIELD_READS_US.fetch_add(us, Relaxed);
        }
        YieldKind::Files => {
            YIELD_FILES_WAITS.fetch_add(1, Relaxed);
            YIELD_FILES_US.fetch_add(us, Relaxed);
        }
    }
}

/// Periodic log line for [`STREAM_YIELD`]; `None` when the part is not in place.
pub(crate) fn stream_yield_line() -> Option<String> {
    if !STREAM_YIELD.is_in_place() {
        return None;
    }
    let rw = YIELD_READS_WAITS.swap(0, Relaxed);
    let rus = YIELD_READS_US.swap(0, Relaxed);
    let ul = YIELD_UNPACK_LOW.swap(0, Relaxed);
    let fw = YIELD_FILES_WAITS.swap(0, Relaxed);
    let fus = YIELD_FILES_US.swap(0, Relaxed);
    let uw = YIELD_URGENT_WAKES.swap(0, Relaxed);
    let bw = YIELD_BACKLOG_WAKES.swap(0, Relaxed);
    let sp = xiaohu_native_sound::packets_yielded();
    let each_ms = |us: u64, n: u64| if n == 0 { 0.0 } else { us as f64 / 1000.0 / n as f64 };
    Some(format!(
        "stream yield: reads waited {rw} times ({:.1} ms each), {ul} unpacked low; files waited {fw} times ({:.1} ms each); sound {sp} packets yielded; {uw} urgent wakes, {bw} backlog wakes",
        each_ms(rus, rw),
        each_ms(fus, fw),
    ))
}

impl State {
    fn new(ring: &'static PhaseRing, id: usize, names: &'static [(u32, &'static str)], lock: usize, threads: usize, on: bool) -> State {
        State {
            ring,
            id,
            names,
            lock,
            threads,
            on,
            long: LONG,
            kinds: [const {
                Kind {
                    takes: AtomicU32::new(0),
                    taken: AtomicU32::new(0),
                    ready: AtomicU32::new(0),
                    begins: AtomicU32::new(0),
                    own: AtomicU32::new(0),
                    from: AtomicU32::new(0),
                    latest: [const { AtomicU32::new(0) }; 3],
                }
            }; KINDS],
            since: Instant::now(),
            began: AtomicU64::new(0),
            jobs: AtomicU32::new(0),
            last: AtomicU32::new(0),
            jobs_before: AtomicU32::new(0),
            lighting: names.iter().find(|(_, name)| *name == "lighting").map(|(id, _)| *id as usize),
            mirror: names.iter().find(|(_, name)| *name == "mirror reflection").map(|(id, _)| *id as usize),
            lit: [const { AtomicU32::new(0) }; 2],
            halves: Default::default(),
            half: light_halves::which,
            tail: || TAIL_FIRST.on(),
            early_long: || EARLY_LONG.on(),
            spare_left: super::blocks::spare_left,
            early_stats: [const { AtomicU64::new(0) }; 3],
            short: short_ones_now,
            others: AtomicU32::new(0),
            work: AtomicU32::new(0),
            lit_on: Default::default(),
            pays: own_core::Pays::new(),
            ahead: AtomicU32::new(0),
            halves_ahead: AtomicU32::new(0),
            tally: Mutex::new(Tally::NONE),
        }
    }

    fn clock(&self) -> u64 {
        self.since.elapsed().as_micros() as u64
    }

    /// Microseconds since the frame's first job was queued.
    fn now(&self) -> u32 {
        u32::try_from(self.clock().saturating_sub(self.began.load(Relaxed))).unwrap_or(u32::MAX)
    }

    /// The first job of another frame is queued: all of the one before are done.
    fn begins(&self) {
        let now = self.clock();
        let (before, last, jobs) = (self.began.swap(now, Relaxed), self.last.swap(0, Relaxed), self.jobs.swap(0, Relaxed));
        let (lit, others, work) = (self.lit.each_ref().map(|at| at.swap(0, Relaxed)), self.others.swap(0, Relaxed), self.work.swap(0, Relaxed));
        let halves = self.halves.each_ref().map(|half| half.each_ref().map(|at| at.swap(0, Relaxed)));
        self.jobs_before.store(jobs, Relaxed);
        let done = last / 256;
        if now - before > 1_000_000 {
            // Long pause (loading screen, menu, minimised window): clear stale `ready`/`from` timestamps so `early_long` does not skip ready heads.
            for k in &self.kinds {
                k.ready.store(0, Relaxed);
                k.from.store(0, Relaxed);
            }
        }
        // (Not what lies between two worlds.)
        if done == 0 || now - before > 1_000_000 {
            return;
        }
        if jobs >= WORLD_JOBS {
            let span = (now - before).min(u64::from(u32::MAX)) as u32;
            LAST_RECORDING.store(pack_recording(done, span), Relaxed);
            RECORDING_SEQ.fetch_add(1, Release);
        }
        if lit[1] != 0 {
            self.pays.frame(lit[1].saturating_sub(others));
        }
        let mut t = self.tally.lock().unwrap_or_else(PoisonError::into_inner);
        t.frames += 1;
        t.jobs += u64::from(jobs);
        let slot = (done as usize / 100).min(t.done.len() - 1);
        t.done[slot] += 1;
        t.rest += (now - before).saturating_sub(u64::from(done));
        t.last[last as usize % 256] += 1;
        if lit[1] != 0 {
            // SAFETY: the engine's count of its recording threads, which is there as long as it is.
            let threads = unsafe { (self.threads as *const u32).read_volatile() }.max(1);
            // (Where it is two jobs already there is nothing to reckon.)
            let sooner = if halves[1][1] == 0 { sooner(lit, others, work / threads) } else { 0 };
            t.lit += 1;
            t.work += u64::from(work);
            t.others += u64::from(others);
            t.sooner += u64::from(sooner);
            t.much += u32::from(sooner >= 500);
        }
        let [[first, first_done], [second, second_done]] = halves;
        if first_done != 0 && second_done != 0 {
            t.halved += 1;
            let both = first_done.max(second_done).saturating_sub(first.min(second));
            let times = [first_done.saturating_sub(first), second_done.saturating_sub(second), second.saturating_sub(first), both];
            t.halves.iter_mut().zip(times).for_each(|(sum, time)| *sum += u64::from(time));
        }
    }

    /// What one of `threads` threads may take ahead of its turn now, when it has the ring's lock. Both halves of the lighting are one turn; but at least one thread
    /// always keeps the order, or the first job of the ring could wait for all of them.
    fn may_take_with(&self, threads: u32, most: u32) -> May {
        let (ahead, halves) = (self.ahead.load(Acquire), self.halves_ahead.load(Acquire));
        let turns = ahead - u32::from(halves > 1).min(ahead);
        if !self.on || ahead + 1 >= threads {
            May::Nothing
        } else if turns < most {
            May::Any
        } else if turns == most && halves == 1 {
            May::OtherHalf
        } else {
            May::Nothing
        }
    }

    fn may_take(&self, threads: u32) -> May {
        self.may_take_with(threads, may_go_ahead(threads, more_go_ahead()))
    }

    fn may_take_early(&self, threads: u32) -> May {
        self.may_take_with(threads, may_go_ahead_early(threads))
    }

    /// How long both halves of the lighting take together.
    fn both_halves(&self) -> u32 {
        let first = self.lighting.and_then(|kind| self.kinds.get(kind)).map_or(0, |kind| kind.takes.load(Relaxed));
        first.saturating_add(self.kinds[SECOND_HALF].takes.load(Relaxed))
    }

    /// A thread has locked the ring at `ring` to take a job: puts the one it is to take in front. That one, unless there is none.
    ///
    /// # Safety
    /// The engine's ring, locked by the calling thread, and its jobs.
    unsafe fn take(&self, ring: usize) -> Option<Took> {
        TAKEN_AT.set(None);
        let r = self.ring;
        let now = self.now();
        // SAFETY (all of it): by contract. A job is a record that stays, with its kind's number in it.
        unsafe {
            let count = ((ring + r.count_at) as *const u32).read_volatile() as usize;
            let read = ((ring + r.read_at) as *const u32).read_volatile() as usize;
            if !(1..=r.len).contains(&count) || read >= r.len {
                return None;
            }
            let slots = (ring - r.slots_before) as *mut usize;
            let job = |k: usize| slots.add((read + 1 + k) % r.len).read();
            // (A job begins with the address of its record.)
            let half = |job: usize| (self.half)((job as *const usize).read());
            let kind = |job: usize| match half(job) {
                Some(Half::Second) => SECOND_HALF,
                _ => ((job + r.task_id) as *const u32).read() as usize,
            };
            // Up to the first that is none: behind a frame's jobs there is one for each thread, which sends it to sleep until the next frame.
            let mut waits = [Waits::default(); MOST];
            let mut n = 0;
            let mut first = None;
            while n < count.min(MOST) && job(n) != 0 {
                let pair = half(job(n)).map(|_| self.both_halves());
                if let Some(k) = self.kinds.get(kind(job(n))) {
                    let head_unready = k.ready.load(Relaxed) > now;
                    waits[n] = Waits { takes: k.takes.load(Relaxed), ready: !head_unready, head_unready, leads: 0, pair, tail: false };
                }
                match half(job(n)) {
                    Some(Half::First) => first = Some(n),
                    Some(Half::Second) => {
                        if let Some(first) = first.take() {
                            waits[first].leads = waits[n].takes;
                            waits[n].ready = false;
                        }
                    }
                    None => {}
                }
                n += 1;
            }
            if n == 0 {
                return None;
            }
            let early = self.on && (self.early_long)();
            if early {
                for at in 0..n {
                    let number = kind(job(at));
                    let Some(k) = self.kinds.get(number).filter(|_| waits[at].pair.is_none() && Some(number) != self.lighting) else { continue };
                    waits[at] = match k.own.load(Relaxed) {
                        // (In its turn once, however long it is: only there it is learnt how long it takes by itself.)
                        0 => Waits { ready: false, ..waits[at] },
                        own => Waits { takes: own, ready: waits[at].ready && k.from.load(Relaxed) <= now, ..waits[at] },
                    };
                }
            } else if self.on && (self.tail)() {
                // (A frame's jobs are counted as they are queued, one after the other, and threads take the first meanwhile. Behind the last lies what sends a
                // thread to sleep: where that is seen all of them are there. Until then the frame before says how many are still to come; else what is last
                // just now would be taken for the frame's end. In a test nobody counts them.)
                let queued = self.jobs.load(Relaxed).max(n as u32);
                let jobs = if n < count.min(MOST) { queued } else { queued.max(self.jobs_before.load(Relaxed)) };
                let to_come = (jobs - queued) as usize;
                for at in (0..n).rev().take_while(|&at| is_tail(n - 1 - at + to_come, jobs)) {
                    let number = kind(job(at));
                    let Some(k) = self.kinds.get(number).filter(|_| waits[at].pair.is_none() && Some(number) != self.lighting) else { continue };
                    waits[at] = match k.own.load(Relaxed) {
                        // (In its turn once, however long it is: only there it is learnt how long it takes by itself.)
                        0 => Waits { ready: false, ..waits[at] },
                        own => Waits { takes: own, ready: waits[at].ready && k.from.load(Relaxed) <= now, tail: true, ..waits[at] },
                    };
                }
            }
            let threads = (self.threads as *const u32).read_volatile();
            // (With the title's compute beside its draws none from far back: it would stand and wait for its turn.)
            let near = if super::threads_async::kept() { n.min(super::threads_async::NEAR) } else { n };
            let chosen = if early {
                if !(self.spare_left)().is_some_and(|left| left > EARLY_SPARE_FLOOR) {
                    self.early_stats[2].fetch_add(1, Relaxed);
                    choice(&waits[..near], threads, self.long, self.may_take(threads))
                } else {
                    let skip_head = self.ahead.load(Acquire) < may_go_ahead_early(threads);
                    let (chosen, skipped) = choice_early(&waits[..near], threads, self.long.min(EARLY_LONG_US), self.may_take_early(threads), skip_head);
                    if chosen > 0 {
                        self.early_stats[0].fetch_add(1, Relaxed);
                    }
                    if skipped {
                        self.early_stats[1].fetch_add(1, Relaxed);
                    }
                    chosen
                }
            } else {
                choice(&waits[..near], threads, self.long, self.may_take(threads))
            };
            let mut ahead_half = false;
            if chosen > 0 {
                put_first(slots, r.len, read, chosen);
                self.ahead.fetch_add(1, Release);
                if waits[chosen].pair.is_some() {
                    self.halves_ahead.fetch_add(1, Release);
                    ahead_half = true;
                }
            }
            super::blocks::took(job(0));
            let kind = kind(job(0));
            self.kinds.get(kind)?.taken.store(now, Relaxed);
            TAKEN_AT.set(Some((kind, now)));
            Some(Took { kind, ahead: chosen > 0 })
                .inspect(|_| TOOK_HALF.set(ahead_half))
        }
    }

    /// The job a thread took is recorded now, by `f`.
    fn record<T>(&self, took: Took, half: Option<Half>, f: impl FnOnce() -> T) -> T {
        let _recording = enter_recording();
        let kind = &self.kinds[took.kind];
        let began = self.now();
        // (The halves of the lighting stand as high as all of it would.)
        let stands_for = if half.is_some() { self.both_halves() } else { kind.takes.load(Relaxed) };
        let taken = TAKEN_AT.take().and_then(|(k, t)| (k == took.kind).then_some(t)).unwrap_or_else(|| kind.taken.load(Relaxed));
        kind.ready.store(ready_at(kind.ready.load(Relaxed), taken, began), Relaxed);
        kind.begins.store(average(kind.begins.load(Relaxed), began.max(1)), Relaxed);
        let rank_guard = if self.on && RANK_CACHE.is_in_place() {
            RANK_JOBS.fetch_add(1, Relaxed);
            let long_job = stands_for >= self.long;
            let short_on = (self.short)();
            if RANK_CACHE.works() {
                let high = above_the_rest().0;
                let short_rank = rank_of_short(above_the_rest()).0;
                let target = if long_job { Some(high) } else if short_on { Some(short_rank) } else { None };
                let keep = short_on.then_some(short_rank);
                enter_rank_cached(target, keep, true)
            } else {
                flush_cached_rank(true);
                let rank = if long_job { Some(above_the_rest()) } else if short_on { Some(rank_of_short(above_the_rest())) } else { None };
                let own = rank.and_then(|r| {
                    RANK_CALLS.fetch_add(1, Relaxed);
                    // SAFETY: the calling thread's own.
                    unsafe {
                        let me = GetCurrentThread();
                        let own = GetThreadPriority(me);
                        if (-15..r.0).contains(&own) {
                            RANK_CALLS.fetch_add(1, Relaxed);
                            SetThreadPriority(me, r).is_ok().then_some(own)
                        } else {
                            None
                        }
                    }
                });
                RankGuard { restore: own.map(|own| RankRestore::Plain(own, true)) }
            }
        } else {
            let own = match stands_for >= self.long {
                _ if !self.on => None,
                true => raise(above_the_rest()),
                false if (self.short)() => raise(rank_of_short(above_the_rest())),
                false => None,
            };
            RankGuard { restore: own.map(|own| RankRestore::Plain(own, false)) }
        };
        // (Behind the rank: with it the thread need not stand in line there behind the engine's workers.)
        let long = self.on && stands_for >= self.long;
        let there = if long && FAST_CORES.is_in_place() && FAST_CORES.works() { cores::on_fast() } else { None };
        let lighting = half.is_some() || self.lighting == Some(took.kind);
        let slow = if lighting { crate::render::on_slow_core() } else { None };
        // (One core is kept, and it is the second half that ends the frame.)
        let alone = if lighting && half != Some(Half::First) && self.on && OWN_CORE.is_in_place() && OWN_CORE.works() && self.pays.now() { own_core::hold() } else { None };
        TAKES.set(kind.takes.load(Relaxed));
        // (Two questions to Windows for each job: only where somebody reads the answer.)
        let stretch = (crate::render::stages::on() || pc_full()).then(crate::render::Stretch::begins);
        if lighting {
            super::light_parts::begins(half == Some(Half::First));
        }
        let answer = f();
        // (What the job took of the engine's memory for commands, for the log: its word is read before the engine ends it.)
        super::blocks::recorded(took.kind);
        if lighting {
            super::light_parts::is_over();
        }
        let ran = stretch.map(|s| s.ran());
        TAKES.set(0);
        let slow = slow.map(|began| began || crate::render::on_slow_core() == Some(true));
        drop(alone);
        drop(there);
        drop(rank_guard);
        drop(_recording);
        let ended = self.now();
        let now = [ended.saturating_sub(began), ran.unwrap_or(crate::render::stages::UNTOLD), kind.takes.load(Relaxed)];
        kind.latest.iter().zip(now).for_each(|(to, now)| to.store(now, Relaxed));
        // (What the second half of the lighting stood and waited for the first is no work, and says nothing about how long it is.)
        let took_it = ended.saturating_sub(began).saturating_sub(if half.is_some() { light_halves::stood() } else { 0 });
        // (Two threads with jobs of the same kind may lose one of two readings: it is an average of many.)
        kind.takes.store(average(kind.takes.load(Relaxed), took_it.max(1)), Relaxed);
        // (Also while the part is held off for its turn: then it knows them when it is on again. The lighting is none of its jobs.)
        if !lighting && (TAIL_FIRST.is_in_place() || EARLY_LONG.is_in_place() || (self.tail)() || (self.early_long)()) {
            let [own, from] = learnt([kind.own.load(Relaxed), kind.from.load(Relaxed)], took.ahead, began, took_it);
            kind.own.store(own, Relaxed);
            kind.from.store(from, Relaxed);
        }
        self.last.fetch_max(ended.min(u32::MAX / 256) * 256 + took.kind as u32, Relaxed);
        super::gap::recorded();
        self.work.fetch_add(took_it, Relaxed);
        if let Some(slow) = slow {
            let [n, all] = &self.lit_on[usize::from(slow)];
            n.fetch_add(1, Relaxed);
            all.fetch_add(u64::from(ended.saturating_sub(began)), Relaxed);
        }
        if lighting {
            if half != Some(Half::Second) {
                self.lit[0].store(began, Relaxed);
            }
            self.lit[1].fetch_max(ended, Relaxed);
            if let Some(half) = half {
                let [from, until] = &self.halves[usize::from(half == Half::Second)];
                from.store(began, Relaxed);
                until.store(ended.max(1), Relaxed);
            }
        } else {
            self.others.fetch_max(ended, Relaxed);
        }
        if took.ahead {
            if half.is_some() {
                self.halves_ahead.fetch_sub(1, Release);
            }
            self.ahead.fetch_sub(1, Release);
        }
        answer
    }

    fn name(&self, kind: usize) -> String {
        if kind == SECOND_HALF {
            return SECOND_HALFS_NAME.into();
        }
        self.names.iter().find(|(id, _)| *id as usize == kind).map_or_else(|| format!("job {kind}"), |(_, name)| name.to_string())
    }

    /// Where the lighting was since the last time, for the log; nothing where all cores are of one kind.
    fn lit_where(&self) -> String {
        let [fast, slow] = self.lit_on.each_ref().map(|on| on.each_ref().map(|n| n.swap(0, Relaxed)));
        if fast[0] + slow[0] == 0 {
            return String::new();
        }
        let each = |[n, all]: [u64; 2]| all as f64 / 1000.0 / n.max(1) as f64;
        format!(
            "; the lighting was on a fast core at both ends {} times, {:.1} ms each, and on a slow one at one of them {} times, {:.1} ms each",
            fast[0],
            each(fast),
            slow[0],
            each(slow)
        )
    }

    /// What [`EARLY_LONG`] did since the last line, for the log; nothing where it is off and did nothing.
    fn early_long_line(&self) -> String {
        let [ahead, skipped, held] = self.early_stats.each_ref().map(|n| n.swap(0, Relaxed));
        if ahead + skipped + held == 0 && !EARLY_LONG.is_in_place() {
            return String::new();
        }
        format!("; early_long: {ahead} ahead ({skipped} skipped unready, {held} spare-held)")
    }

    fn line(&self) -> Option<String> {
        let t = std::mem::replace(&mut *self.tally.lock().unwrap_or_else(PoisonError::into_inner), Tally::NONE);
        if t.frames == 0 {
            return None;
        }
        let mut last: Vec<_> = t.last.iter().enumerate().filter(|(_, n)| **n > 0).collect();
        last.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let last: Vec<_> = last.iter().take(4).map(|(k, n)| format!("{} {:.0} %", self.name(*k), f64::from(**n) * 100.0 / f64::from(t.frames))).collect();
        let ms = |us: &AtomicU32| f64::from(us.load(Relaxed)) / 1000.0;
        let mut long: Vec<_> = self.kinds.iter().enumerate().collect();
        long.sort_by_key(|(_, k)| std::cmp::Reverse(k.takes.load(Relaxed)));
        let long: Vec<_> = long.iter().take(6).map(|(n, k)| format!("{} {:.1} ms from {:.1}", self.name(*n), ms(&k.takes), ms(&k.begins))).collect();
        Some(format!(
            "recording{}: {} frames of {:.0} jobs; all done {:.1} ms after the first was queued (half of the frames; 9 of 10 {:.1}, 99 of 100 {:.1}), and {:.1} ms until the \
             next frame's; last done: {}; the longest: {}",
            if self.on { "" } else { " in the engine's order" },
            t.frames,
            t.jobs as f64 / f64::from(t.frames),
            t.within(50),
            t.within(90),
            t.within(99),
            t.rest as f64 / 1000.0 / f64::from(t.frames),
            last.join(", "),
            long.join(", "),
        ) + &if t.lit == 0 {
            String::new()
        } else {
            let each = |all: u64| all as f64 / 1000.0 / f64::from(t.lit);
            let all = format!("; the jobs took {:.1} ms a frame together, all but the lighting were done after {:.1}; ", each(t.work), each(t.others));
            all + &if t.halved > 0 {
                let [first, second, later, both] = t.halves.map(|all| all as f64 / 1000.0 / f64::from(t.halved));
                format!(
                    "the lighting in two halves in {} frames: the first took {first:.1} ms, the second {second:.1} and began {later:.2} ms after it, both were done within {both:.1}",
                    t.halved
                ) + &light_halves::said()
            } else {
                format!(
                    "with the lighting in two halves a frame would be done {:.2} ms sooner at the most, half a millisecond and more in {:.0} %",
                    each(t.sooner),
                    f64::from(t.much) * 100.0 / f64::from(t.lit)
                )
            }
        } + &self.lit_where() + &own_core::said() + &rank_cache_line() + &self.early_long_line())
    }
}

/// How the recording of the frames since the last time went, for the log.
pub(crate) fn line() -> Option<String> {
    let parts = super::light_parts::line();
    let s = STATE.get()?;
    // (Asked for either way: what it counted since the last line is over with it.)
    let blocks = super::blocks::said(|kind| s.name(kind));
    s.line().map(|line| parts.map_or_else(|| line.clone(), |parts| format!("{line}; {parts}")) + &blocks)
}

/// The recording of the frame whose first job was queued last, as far as it is done (none: nothing is).
pub(crate) fn recorded() -> Option<crate::render::stages::Recorded> {
    let s = STATE.get()?;
    let (began, last) = (s.began.load(Relaxed), s.last.load(Relaxed));
    let kind = last as usize % 256;
    let [took, ran, usual] = s.kinds.get(kind)?.latest.each_ref().map(|n| n.load(Relaxed));
    (last / 256 > 0).then(|| crate::render::stages::Recorded {
        began: s.since + Duration::from_micros(began),
        done: Duration::from_micros(u64::from(last / 256)),
        last: kind,
        took,
        ran,
        usual,
    })
}

/// Latest completed world frame's `(seq, done_us, span_us)` (`None` until a world frame of at least [`WORLD_JOBS`] jobs finishes recording).
pub(super) fn last_recording() -> Option<(u64, u32, u32)> {
    let seq = RECORDING_SEQ.load(Acquire);
    if seq == 0 {
        return None;
    }
    let (done, span) = unpack_recording(LAST_RECORDING.load(Relaxed));
    (done > 0 && span > 0).then_some((seq, done, span))
}

/// The render phase this thread is recording right now (`None`: outside `RenderPhases::invoke`).
#[inline]
pub(crate) fn phase() -> Option<u32> {
    PHASE.get()
}

/// The engine's name for render phase `id`, or `"phase <id>"` if it has none in the table.
pub(crate) fn phase_name(id: u32) -> String {
    if id as usize == SECOND_HALF {
        return SECOND_HALFS_NAME.into();
    }
    STATE
        .get()
        .and_then(|s| s.names.iter().find(|(n, _)| *n == id).map(|(_, name)| (*name).to_owned()))
        .unwrap_or_else(|| format!("phase {id}"))
}

/// (The engine has no name for it.)
const SECOND_HALFS_NAME: &str = "lighting, second half";

struct PhaseGuard(Option<u32>);

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        PHASE.set(self.0);
    }
}

/// In place of the engine's `(job, record, number, index, count)`: a job is about to be queued, as the frame's `index`th.
extern "system" fn made(job: usize, record: usize, number: u32, index: u32, count: u32) {
    // SAFETY: the function this stands in for, with its arguments.
    unsafe { std::mem::transmute::<usize, extern "system" fn(usize, usize, u32, u32, u32)>(MADE.load(Acquire))(job, record, number, index, count) };
    if let Some(s) = STATE.get() {
        if index == 0 {
            super::object_room::look();
            super::gap::first_job();
            super::blocks::frame_begins();
            s.begins();
        }
        s.jobs.fetch_add(1, Relaxed);
    }
}

/// In place of the call a recording thread locks the ring with to take a job.
extern "system" fn lock_to_take(ring: usize) -> usize {
    let s = STATE.get().expect("there before the engine runs");
    // SAFETY: the function the call was to, with its argument.
    let answer = unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> usize>(s.lock)(ring) };
    let prev_half = TOOK_HALF.replace(false);
    if let Some(prev) = TOOK.take()
        && prev.ahead
    {
        if prev_half {
            s.halves_ahead.fetch_sub(1, Release);
        }
        s.ahead.fetch_sub(1, Release);
    }
    // SAFETY: the engine's ring, locked now.
    TOOK.set(unsafe { s.take(ring) });
    answer
}

/// In place of the engine's call of a job.
extern "system" fn record(what: usize) -> u64 {
    let _phase = STATE.get().filter(|_| what != 0).map(|s| {
        let prev = PHASE.get();
        // SAFETY: the engine's render-phase invoke record, valid for this call; `s.id` is `RenderPhases::id`.
        let id = unsafe { ((what + s.id) as *const u32).read_unaligned() };
        PHASE.set(Some(id));
        PhaseGuard(prev)
    });
    // SAFETY: the engine's record of the job, as above.
    let (half, _half) = unsafe { (light_halves::which(what), light_halves::records(what)) };
    // SAFETY: the function this stands in for, with its argument.
    let engines = || unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> u64>(RECORD.load(Acquire))(what) };
    // (The render thread has some of its own, which never were in the ring.)
    TOOK_HALF.set(false);
    match (STATE.get(), TOOK.take()) {
        (Some(s), Some(took)) => s.record(took, half, engines),
        _ => super::gap::phase(PHASE.get(), engines),
    }
}

/// Whether long recording jobs are steered to fast cores: explicit `XIAOHU_NATIVE_PC_FAST_CORES` (or `PC_PARTS`) goes first, else hybrid placement.
fn fast_cores_wanted(part_wanted: bool, explicit_fast_cores: bool, hybrid_on: bool) -> bool {
    part_wanted || (hybrid_on && !explicit_fast_cores)
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the recording jobs' order";
    let phases = super::known(hooks.render_phases.as_ref(), WHAT)?;
    let ring = &phases.ring;
    let on = std::env::var("XIAOHU_NATIVE_PC_JOB_ORDER").map_or(true, |v| v.trim() != "0");
    let to = i32::from_le_bytes(ring.take.bytes[1..].try_into().expect("four bytes"));
    let lock = (base + ring.take.rva + 5).wrapping_add_signed(to as isize);
    let long = long_from(std::env::var("XIAOHU_NATIVE_PC_LONG_JOB_US").ok().as_deref());
    let _ = STATE.set(State { long, ..State::new(ring, phases.id, phases.names, lock, base + ring.threads, on) });
    // SAFETY (all of it): by contract; ours take and give what the engine's do.
    unsafe {
        super::before(base, &phases.invoke, record as *const () as usize, &RECORD, WHAT)?;
        super::before(base, &ring.task_init, made as *const () as usize, &MADE, WHAT)?;
        xiaohu_native_loader::call_site(base + ring.take.rva, &ring.take.bytes, lock_to_take as *const () as usize)
            .map_err(|e| format!("the engine: {WHAT} at +{:#x}: {e}", ring.take.rva))?;
    }
    if on {
        // (Asked here, and not by the first thread that has the ring's lock.)
        let _ = TAIL_FIRST.on();
        let _ = EARLY_LONG.on();
    }
    let _ = STREAM_YIELD.on();
    if on && fast_cores_wanted(FAST_CORES.wanted(), std::env::var_os("XIAOHU_NATIVE_PC_FAST_CORES").is_some(), cores::hybrid_on()) {
        if cores::fast().is_empty() {
            FAST_CORES.is_not("this processor has no slow cores beside six fast ones or more");
        } else {
            FAST_CORES.is_there("the longest recording jobs are done on fast cores");
        }
    }
    if on && OWN_CORE.wanted() {
        if own_core::is_possible() {
            OWN_CORE.is_there("the lighting is recorded on a core of its own where it is the last job of a frame");
        } else {
            OWN_CORE.is_not("this processor's cores have one thread each");
        }
    }
    if on && SHORT_FIRST.wanted() {
        if short_ones_too() {
            SHORT_FIRST.is_not("whoever records a short job goes before the others here all the time");
        } else {
            SHORT_FIRST.is_there("whoever records a short job stands as high as the engine's workers, not below them");
        }
    }
    if on && FULL_PC.wanted() {
        if short_ones_too() {
            FULL_PC.is_not("whoever records a short job goes before the others here all the time");
        } else {
            FULL_PC.is_there("whoever records a short job goes before the others while other programs leave no processor free");
        }
    }
    if on && RANK_CACHE.wanted() {
        RANK_CACHE.is_there("recording threads remember their priority rank across jobs");
    }
    if on {
        tracing::info!("the engine: the longest recording jobs go first, those of {long} us and more");
    } else {
        tracing::info!("the engine: its recording jobs keep their order");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_few_fast_processors_nobody_stands_above_the_drivers_threads() {
        assert_eq!([8, 12, 13, 16].map(rank_with), [THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL, THREAD_PRIORITY_TIME_CRITICAL]);
        if std::env::var_os(SHORT_JOBS_SWITCH).is_none() {
            assert_eq!(short_ones_too(), xiaohu_native_core::few::twelve_or_fewer());
        }
        // Hybrid placement enables fast-core steering for long recording jobs unless explicitly overridden off.
        assert!(!fast_cores_wanted(false, false, false));
        assert!(fast_cores_wanted(true, true, false));
        assert!(fast_cores_wanted(false, false, true));
        assert!(!fast_cores_wanted(false, true, true));
    }

    #[test]
    fn only_the_lighting_is_the_lighting() {
        assert!(is_this(Some(1), Some(1)));
        assert_eq!([(Some(1), Some(11)), (Some(1), None), (None, Some(1)), (None, None)].map(|(kind, phase)| is_this(kind, phase)), [false; 4]);
    }

    #[test]
    fn some_threads_always_keep_the_order() {
        assert_eq!([1, 2, 5, 6, 8, 11].map(|n| may_go_ahead(n, false)), [0, 1, 2, 3, 4, 5]);
        assert_eq!([1, 2, 5, 6, 8, 11].map(|n| may_go_ahead(n, true)), [0, 1, 2, 3, 5, 8]);
        assert!((1..=16).all(|n| may_go_ahead(n, true) < n));
    }

    fn ready(takes: &[u32]) -> Vec<Waits> {
        takes.iter().map(|&takes| Waits { takes, ready: true, ..Waits::default() }).collect()
    }

    /// The choice of a thread that may take any.
    fn choice(waits: &[Waits], threads: u32) -> usize {
        super::choice(waits, threads, LONG, May::Any)
    }

    /// Eight threads that each take their next job when they are done with one: when the last is done, and when the first dozen of the ring are. Each job:
    /// how long it takes, and from when on it can begin.
    fn frame(jobs: &[(u32, u32)], order: bool) -> (u32, u32) {
        let mut waits: Vec<_> = jobs.iter().copied().enumerate().collect();
        // Until when each is busy, and whether with a job taken ahead of its turn.
        let mut threads = [(0u32, false); 8];
        let mut first = 0;
        while !waits.is_empty() {
            let free = (0..8).min_by_key(|&i| threads[i].0).unwrap();
            let now = threads[free].0;
            threads[free].1 = false;
            let asked: Vec<_> = waits.iter().map(|&(_, (takes, from))| Waits { takes, ready: from <= now, ..Waits::default() }).collect();
            let k = if order && threads.iter().filter(|t| t.1).count() < 4 { choice(&asked, 8) } else { 0 };
            let (place, (takes, from)) = waits.remove(k);
            threads[free] = (now.max(from) + takes, k > 0);
            if place < 12 {
                first = first.max(threads[free].0);
            }
        }
        (threads.iter().map(|t| t.0).max().unwrap(), first)
    }

    #[test]
    fn the_lighting_no_longer_ends_the_frame() {
        // The city as measured (tenths of a millisecond), in the ring's order: the lighting (98) and the water (65), which can begin after 2.7 ms.
        let city = [
            20, 7, 2, 7, 8, 16, 31, 5, 10, 36, 19, 14, 11, 7, 5, 29, 23, 3, 2, 5, 5, 5, 5, 27, 11, 4, 23, 16, 98, 11, 65, 22, 21, 14, 17, 5,
        ];
        let jobs: Vec<_> = city.iter().map(|&t| (t * 100, if t == 65 { 2_700 } else { 0 })).collect();
        let ((before, first_before), (after, first_after)) = (frame(&jobs, false), frame(&jobs, true));
        assert!(before >= 12_000, "{before}");
        assert!(after <= 10_300, "{after}: no longer than its longest job, or hardly");
        assert!(first_after <= first_before + 1_500, "what the card runs first is not much later: {first_after} and {first_before}");
    }

    #[test]
    fn the_longest_goes_first_and_the_rest_keep_their_order() {
        let mut waits = ready(&[1_600, 500, 5_200, 900, 11_000, 1_200, 8_300, 2_700, 3_300]);
        for next in [11_000, 8_300, 5_200, 3_300] {
            let k = choice(&waits, 8);
            assert_eq!(waits.remove(k).takes, next);
        }
        assert_eq!(choice(&waits, 8), 0, "then the engine's own");
        // One that cannot begin yet is not taken for it.
        let mut waits = ready(&[1_600, 9_000, 4_000]);
        waits[1].ready = false;
        assert_eq!(choice(&waits, 8), 2);
    }

    #[test]
    fn nothing_is_moved_without_need() {
        let choice = |takes: &[u32], threads: u32| choice(&ready(takes), threads);
        assert_eq!(choice(&[], 8), 0);
        assert_eq!(choice(&[500], 8), 0);
        assert_eq!(choice(&[0, 0, 0], 8), 0, "nothing is known yet");
        assert_eq!(choice(&[200, 2_900], 8), 0, "short ones, however few there are");
        assert_eq!(choice(&[4_000; 16], 8), 0, "the others are busy for longer still");
        assert_eq!(choice(&[4_000, 4_000], 8), 0, "the oldest of equally long ones");
        assert_eq!(choice(&[100, 4_000, 4_000], 8), 1);
        assert_eq!(choice(&[100, 4_000], 0), 1, "a count of threads that cannot be");
    }

    #[test]
    fn two_halves_of_the_lighting_win_no_more_than_the_rest_leaves() {
        // The others are done long before, and the threads are half idle: it is the half that counts.
        assert_eq!(sooner([200, 8_200], 3_000, 3_500), 4_000);
        // The last of the others, or all of the work on six threads, leave less.
        assert_eq!((sooner([200, 8_200], 6_900, 3_500), sooner([200, 8_200], 6_900, 7_800)), (1_300, 400));
        // It was not the last one done, or did not begin at once.
        assert_eq!((sooner([200, 8_200], 9_000, 5_000), sooner([5_000, 8_000], 1_000, 1_000)), (0, 1_500));
    }

    #[test]
    fn when_a_job_can_begin_is_learnt() {
        assert_eq!(ready_at(0, 100, 150), 0, "it began when it was taken: no reason to think it has to wait");
        assert_eq!(ready_at(0, 100, 4_100), 4_100, "its thread stood for 4 ms");
        assert_eq!(ready_at(4_000, 100, 4_400), 4_100);
        let at = ready_at(4_000, 4_050, 4_100);
        assert!((3_900..4_000).contains(&at), "{at}: taken when it could begin: a little earlier next time");
        assert_eq!(ready_at(4_000, 9_000, 9_010), at);
        for start in [0, 9_000] {
            let mut ready = start;
            for _ in 0..200 {
                ready = ready_at(ready, ready, ready.max(4_000));
            }
            assert!((3_500..=4_000).contains(&ready), "{ready} from {start}: it settles near the moment it can");
        }
    }

    #[test]
    fn the_average_follows_and_one_hitch_does_not_throw_it() {
        assert_eq!((average(0, 5_000), average(8_000, 8_000), average(8_000, 1_000_000)), (5_000, 8_000, 11_000));
        let after = |from: u32, to: u32, n: u32| (0..n).fold(from, |a, _| average(a, to));
        assert!((9_500..=10_000).contains(&after(2_000, 10_000, 40)));
        assert!(after(1, 6_000, 60) > 5_000, "from next to nothing it still grows");
    }

    /// A ring as the engine has it, and jobs that say no more than their kind.
    struct Ring {
        words: Vec<usize>,
        jobs: Vec<Box<[u32; 4]>>,
        state: State,
    }

    impl Ring {
        fn new(read: u32, on: bool) -> Ring {
            Ring::with_threads(read, on, 8)
        }

        fn with_threads(read: u32, on: bool, threads: u32) -> Ring {
            let phases = super::super::places().unwrap().render_phases.as_ref().unwrap();
            let threads = Box::leak(Box::new(threads));
            let state = State::new(&phases.ring, phases.id, phases.names, 0, std::ptr::from_ref(threads) as usize, on);
            let mut ring = Ring { words: vec![0; phases.ring.len + 8], jobs: Vec::new(), state };
            ring.set(phases.ring.read_at, read);
            ring
        }

        fn lock(&self) -> usize {
            self.words.as_ptr() as usize + self.state.ring.slots_before
        }

        fn at(&self, offset: usize) -> u32 {
            // SAFETY: words of ours.
            unsafe { ((self.lock() + offset) as *const u32).read() }
        }

        fn set(&mut self, offset: usize, value: u32) {
            let at = (self.words.as_mut_ptr() as usize + self.state.ring.slots_before + offset) as *mut u32;
            // SAFETY: as above.
            unsafe { at.write(value) };
        }

        /// As the render thread queues them; `None`: a thread that takes it is to sleep.
        fn queue(&mut self, kinds: &[Option<u32>]) {
            let r = self.state.ring;
            for kind in kinds {
                let (read, count) = (self.at(r.read_at) as usize, self.at(r.count_at));
                self.words[(read + 1 + count as usize) % r.len] = kind.map_or(0, |kind| {
                    let mut job = Box::new([0u32; 4]);
                    job[r.task_id / 4] = kind;
                    let at = job.as_ptr() as usize;
                    self.jobs.push(job);
                    at
                });
                self.set(r.count_at, count + 1);
            }
        }

        /// What a thread of the engine's does once it has the lock: the kind of job it has then, and what we think it has.
        fn take(&mut self) -> (Option<u32>, Option<Took>) {
            let r = self.state.ring;
            // SAFETY: a ring of ours.
            let took = unsafe { self.state.take(self.lock()) };
            let read = (self.at(r.read_at) + 1) % r.len as u32;
            self.set(r.read_at, read);
            self.set(r.count_at, self.at(r.count_at) - 1);
            let job = self.words[read as usize];
            // SAFETY: a job of ours.
            ((job != 0).then(|| unsafe { ((job + r.task_id) as *const u32).read() }), took)
        }

        /// The two jobs from the `at`th on are the halves of the lighting.
        fn halve(&mut self, at: usize) {
            self.state.half = half;
            for (job, number) in self.jobs[at..].iter_mut().zip([2u32, 3]) {
                let record = std::ptr::from_ref(Box::leak(Box::new(number))) as usize;
                job[..2].copy_from_slice(&[record as u32, (record >> 32) as u32]);
            }
        }

        fn takes(&self, kinds: &[(usize, u32)]) {
            kinds.iter().for_each(|&(kind, us)| self.state.kinds[kind].takes.store(us, Relaxed));
        }
    }

    #[test]
    fn threads_get_the_longest_across_the_rings_end_and_never_one_of_the_next_frame() {
        for read in [0, 60, 124, 127] {
            let mut ring = Ring::new(read, true);
            ring.takes(&[(1, 10_000), (11, 7_000), (90, 400), (68, 700), (4, 3_100)]);
            ring.queue(&[Some(90), Some(68), Some(68), Some(11), Some(90), Some(1), Some(4), None, None, Some(1)]);
            let kinds: Vec<_> = (0..10).map(|_| ring.take()).collect();
            let took = |kind: usize, ahead| (Some(kind as u32), Some(Took { kind, ahead }));
            assert_eq!(
                kinds,
                [took(1, true), took(11, true), took(4, true), took(90, false), took(68, false), took(68, false), took(90, false), (None, None), (None, None), took(1, false)],
                "from {read}"
            );
            assert_eq!(ring.state.ahead.load(Relaxed), 3);
        }
        // Switched off, nothing moves.
        let mut ring = Ring::new(3, false);
        ring.takes(&[(1, 10_000)]);
        ring.queue(&[Some(90), Some(1)]);
        assert_eq!([ring.take().0, ring.take().0], [Some(90), Some(1)]);
    }

    /// Which half a record of these tests is: its number says so, as the engine's do.
    unsafe fn half(record: usize) -> Option<Half> {
        // SAFETY: nought, or a number of the test's own.
        match unsafe { (record as *const u32).as_ref() }? {
            2 => Some(Half::First),
            3 => Some(Half::Second),
            _ => None,
        }
    }

    #[test]
    fn the_first_half_goes_when_the_second_would_and_the_second_right_behind_it() {
        let kinds = [Some(90), Some(68), Some(4), Some(1), Some(1), Some(90)];
        let mut ring = Ring::new(123, true);
        // The first is short, the second longer than all others, and the ring's end lies between them.
        ring.takes(&[(1, 700), (SECOND_HALF, 6_000), (4, 4_500), (90, 400), (68, 700)]);
        ring.queue(&kinds);
        ring.halve(3);
        let took: Vec<_> = kinds.iter().map(|_| ring.take().1.unwrap()).collect();
        let seen: Vec<_> = took.iter().map(|t| (t.kind, t.ahead)).collect();
        assert_eq!(seen, [(1, true), (SECOND_HALF, true), (4, true), (90, false), (68, false), (90, false)]);
        // Where threads have to keep the order, both stay where they are; and no second half goes past a first one that cannot begin.
        for (ahead, ready) in [(4, 0), (0, u32::MAX)] {
            let mut ring = Ring::new(0, true);
            ring.takes(&[(1, 700), (SECOND_HALF, 6_000)]);
            ring.state.ahead.store(ahead, Relaxed);
            ring.state.kinds[1].ready.store(ready, Relaxed);
            ring.queue(&kinds);
            ring.halve(3);
            let seen: Vec<_> = kinds.iter().map(|_| ring.take().1.unwrap().kind).collect();
            assert_eq!(seen, [90, 68, 4, 1, SECOND_HALF, 90]);
        }
    }

    /// Which half a job of these tests is that was taken as this kind.
    fn as_half(kind: usize) -> Option<Half> {
        match kind {
            1 => Some(Half::First),
            SECOND_HALF => Some(Half::Second),
            _ => None,
        }
    }

    #[test]
    fn two_halves_are_long_together_and_a_longer_job_goes_before_them() {
        // Both are below the least for themselves.
        let mut ring = Ring::new(126, true);
        ring.takes(&[(1, 2_000), (SECOND_HALF, 2_000), (90, 400)]);
        ring.queue(&[Some(90), Some(90), Some(1), Some(1)]);
        ring.halve(2);
        assert_eq!([0; 3].map(|_| ring.take().1.unwrap().kind), [1, SECOND_HALF, 90]);
        // The other one is longer than either of them, though not than both.
        let mut ring = Ring::new(0, true);
        ring.takes(&[(1, 1_400), (SECOND_HALF, 5_600), (11, 6_500), (90, 400)]);
        ring.queue(&[Some(90), Some(1), Some(1), Some(11)]);
        ring.halve(1);
        assert_eq!([0; 4].map(|_| ring.take().1.unwrap().kind), [11, 1, SECOND_HALF, 90]);
        // With another least.
        let mut ring = Ring::new(0, true);
        ring.state.long = 2_000;
        ring.takes(&[(4, 2_100), (90, 400)]);
        ring.queue(&[Some(90), Some(4)]);
        assert_eq!([0; 2].map(|_| ring.take().1.unwrap().kind), [4, 90]);
    }

    #[test]
    fn two_halves_have_one_turn_but_never_every_thread() {
        // Six threads, of which three may go ahead: the halves and two others, and two threads keep the order.
        let mut ring = Ring::with_threads(0, true, 6);
        ring.takes(&[(1, 2_500), (SECOND_HALF, 3_700), (11, 5_000), (25, 4_200), (4, 3_500), (90, 300)]);
        ring.queue(&[Some(90), Some(90), Some(1), Some(1), Some(11), Some(25), Some(4)]);
        ring.halve(2);
        let took: Vec<_> = (0..5).map(|_| ring.take().1.unwrap()).collect();
        assert_eq!(took.iter().map(|t| (t.kind, t.ahead)).collect::<Vec<_>>(), [(11, true), (25, true), (1, true), (SECOND_HALF, true), (90, false)]);
        let ahead = |ring: &Ring| (ring.state.ahead.load(Relaxed), ring.state.halves_ahead.load(Relaxed));
        assert_eq!(ahead(&ring), (4, 2));
        for t in took {
            ring.state.record(t, as_half(t.kind), || ());
        }
        assert_eq!(ahead(&ring), (0, 0));
        // Two threads: were both in a half, nobody would come for the first job of the ring.
        let mut ring = Ring::with_threads(0, true, 2);
        ring.takes(&[(1, 2_500), (SECOND_HALF, 3_700), (90, 300)]);
        ring.queue(&[Some(90), Some(1), Some(1)]);
        ring.halve(1);
        assert_eq!([0; 2].map(|_| ring.take().1.unwrap()), [Took { kind: 1, ahead: true }, Took { kind: 90, ahead: false }]);
    }

    #[test]
    fn no_split_leaves_a_frame_standing() {
        // The worst there can be: no job ends before all that stand in front of it in the ring have ended.
        for threads in [1u32, 2, 3, 4, 6, 8] {
            let mut ring = Ring::with_threads(125, true, threads);
            let kinds = [90u32, 91, 92, 1, 1, 11, 25];
            let times = [(1, 1_400), (SECOND_HALF, 5_600), (11, 5_000), (25, 4_200), (90, 300), (91, 300), (92, 300)];
            ring.queue(&kinds.map(Some));
            ring.halve(3);
            let (mut taken, mut done) = ([false; 7], [false; 7]);
            let mut held: Vec<Option<(usize, Took)>> = vec![None; threads as usize];
            while done.contains(&false) {
                let mut moved = false;
                for has in &mut held {
                    if let Some((place, took)) = *has {
                        if done[..place].contains(&false) {
                            continue;
                        }
                        ring.state.record(took, as_half(took.kind), || ());
                        (done[place], *has, moved) = (true, None, true);
                    }
                    if taken.contains(&false) {
                        ring.takes(&times);
                        let (Some(kind), Some(took)) = ring.take() else { panic!("the ring has less than was put into it") };
                        // (Of two jobs of one kind the first one goes first.)
                        let place = (0..kinds.len()).find(|&k| kinds[k] == kind && !taken[k]).unwrap();
                        (taken[place], *has, moved) = (true, Some((place, took)), true);
                    }
                }
                assert!(moved, "all of {threads} threads stand");
            }
            assert_eq!((ring.state.ahead.load(Relaxed), ring.state.halves_ahead.load(Relaxed)), (0, 0));
        }
    }

    #[test]
    fn the_least_for_a_long_job_can_be_said() {
        assert_eq!([None, Some(" "), Some("2000"), Some(" 2500 "), Some("1"), Some("99999"), Some("long"), Some("-5")].map(long_from), [LONG, LONG, 2_000, 2_500, 500, 10_000, LONG, LONG]);
    }

    #[test]
    fn the_first_half_stands_as_high_as_the_second_and_the_log_has_both() {
        // SAFETY: the thread's own.
        let rank = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let ring = Ring::new(0, true);
        let s = &ring.state;
        let own = rank();
        let took = |kind| Took { kind, ahead: false };
        s.begins();
        s.kinds[1].takes.store(500, Relaxed);
        assert_eq!(s.record(took(1), Some(Half::First), rank) > own, short_ones_too(), "both are short");
        s.kinds[SECOND_HALF].takes.store(2 * LONG, Relaxed);
        assert!(s.record(took(1), Some(Half::First), rank) > own);
        assert_eq!(rank(), own);
        s.record(took(SECOND_HALF), Some(Half::Second), || std::thread::sleep(std::time::Duration::from_millis(3)));
        s.begins();
        let line = s.line().unwrap();
        assert!(line.contains("last done: lighting, second half 100 %"), "{line}");
        assert!(line.contains("; the lighting in two halves in 1 frames: the first took "), "{line}");
        assert!(!line.contains("would be done"), "{line}");
        assert_eq!(phase_name(SECOND_HALF as u32), "lighting, second half");
    }

    #[test]
    fn a_job_that_stands_in_its_middle_is_taken_when_it_can_go_on() {
        // The water of the runs with twelve threads: 1.85 ms of work, and it can go on after 2.3 ms.
        let runs = |began: u32| 2_300u32.saturating_sub(began) + 1_850;
        let mut known = learnt([0, 0], false, 4_100, 1_850);
        assert_eq!(known, [1_850, 0], "in its turn: nothing says that it has to wait");
        for _ in 0..300 {
            let began = known[1].max(100);
            known = learnt(known, true, began, runs(began));
            assert!(known[0] <= 1_850, "what it stood is no work: {known:?}");
        }
        assert!((1_800..=2_300).contains(&known[1]), "{known:?}: it settles near the moment it can go on");
        // Its work grew: it goes back to its turn, and is learnt anew there.
        let grown = learnt(known, true, 2_300, 4_000);
        assert!(grown[1] > known[1] && grown[0] == known[0], "{grown:?}");
        assert!(learnt(grown, false, 4_100, 4_000)[0] > grown[0]);
    }

    #[test]
    fn what_would_end_the_frame_goes_ahead_with_the_part_alone() {
        let queue = [Some(90), Some(68), Some(4), Some(90)];
        // (`jobs`: how many the frame has. These four are its last.)
        let took = |tail: fn() -> bool, now_from: u32, jobs: u32| {
            let mut ring = Ring::with_threads(0, true, 6);
            ring.state.tail = tail;
            ring.state.jobs.store(jobs, Relaxed);
            // (Three milliseconds nearly, as it stood for one of them.)
            ring.takes(&[(4, 2_900), (90, 300), (68, 300)]);
            ring.state.kinds[4].own.store(1_850, Relaxed);
            ring.state.kinds[4].from.store(now_from, Relaxed);
            ring.queue(&queue);
            queue.map(|_| ring.take().1.unwrap().kind)
        };
        assert_eq!(took(|| true, 0, 40), [4, 90, 68, 90]);
        assert_eq!(took(|| true, u32::MAX, 40), [90, 68, 4, 90], "it would stand");
        assert_eq!(took(|| false, 0, 40), [90, 68, 4, 90], "as before");
        assert_eq!(took(|| true, 0, 4), [90, 68, 4, 90], "one of four is behind it: it does not end that frame");
        assert!(is_tail(0, 1) && is_tail(7, 68) && is_tail(16, 68) && !is_tail(17, 68) && !is_tail(0, 0));
    }

    #[test]
    fn what_is_last_while_a_frame_is_still_queued_does_not_end_it() {
        // The frame before had forty jobs, and two of this one are queued so far.
        let took = |queue: &[Option<u32>]| {
            let mut ring = Ring::with_threads(0, true, 6);
            ring.state.tail = || true;
            ring.state.jobs_before.store(40, Relaxed);
            ring.state.jobs.store(2, Relaxed);
            ring.takes(&[(4, 2_900), (90, 300)]);
            ring.state.kinds[4].own.store(1_850, Relaxed);
            ring.queue(queue);
            ring.take().1.unwrap()
        };
        assert_eq!(took(&[Some(90), Some(4)]), Took { kind: 90, ahead: false }, "thirty-eight are still to come");
        // Behind a frame's last job lies what sends a thread to sleep: then these two are all of it, whatever the frame before had.
        assert_eq!(took(&[Some(90), Some(4), None]), Took { kind: 4, ahead: true });
    }

    #[test]
    fn a_last_job_keeps_its_turn_until_somebody_knows_what_it_takes_there() {
        let queue = [Some(90), Some(4), Some(90)];
        let mut ring = Ring::with_threads(0, true, 6);
        ring.state.tail = || true;
        ring.state.jobs.store(40, Relaxed);
        // Long by what it took so far, and nobody knows how much of that it stood.
        ring.takes(&[(4, 5_000), (90, 300)]);
        ring.queue(&queue);
        let took = queue.map(|_| ring.take().1.unwrap());
        assert_eq!(took.map(|t| (t.kind, t.ahead)), [(90, false), (4, false), (90, false)]);
        ring.state.record(took[1], None, || std::thread::sleep(std::time::Duration::from_millis(3)));
        let own = ring.state.kinds[4].own.load(Relaxed);
        assert!(own >= 3_000 && ring.state.kinds[4].from.load(Relaxed) == 0, "{own}: learnt in its turn, and nothing says that it has to wait");
        ring.queue(&queue);
        assert_eq!(ring.take().1, Some(Took { kind: 4, ahead: true }));
        // The lighting is none of them, with the part or without.
        let lighting = ring.state.lighting.unwrap();
        ring.state.record(Took { kind: lighting, ahead: false }, None, || ());
        assert_eq!(ring.state.kinds[lighting].own.load(Relaxed), 0);
    }

    #[test]
    fn half_of_the_threads_keep_the_order() {
        let mut ring = Ring::new(9, true);
        ring.takes(&[(1, 9_000), (2, 8_000), (3, 7_000), (4, 6_000), (5, 5_000), (90, 10)]);
        ring.queue(&[Some(90), Some(90), Some(5), Some(4), Some(3), Some(2), Some(1)]);
        let took: Vec<_> = (0..4).map(|_| ring.take().1.unwrap()).collect();
        assert_eq!(took.iter().map(|t| t.kind).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false }), "four of eight are ahead");
        // One of them is done.
        ring.state.record(took[2], None, || ());
        assert_eq!(ring.take().1, Some(Took { kind: 5, ahead: true }));
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false }));
    }

    #[test]
    fn a_long_job_goes_before_others_only_while_it_is_recorded() {
        // SAFETY: the thread's own.
        let rank = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let ring = Ring::new(0, true);
        ring.takes(&[(1, LONG), (2, LONG - 1)]);
        let own = rank();
        assert!(ring.state.record(Took { kind: 1, ahead: false }, None, rank) > own);
        assert_eq!(rank(), own);
        // (A short one does where there are few processors, but never as high.)
        let short = ring.state.record(Took { kind: 2, ahead: false }, None, rank);
        assert_eq!((short > own, short < above_the_rest().0, rank()), (short_ones_too(), true, own));
        // A short one, where it is to go first too, never stands as high as a long one.
        assert!([8, 12, 13, 16].map(rank_with).iter().all(|&long| rank_of_short(long).0 < long.0 && rank_of_short(long).0 > 0));
        let off = Ring::new(0, false);
        off.takes(&[(1, LONG)]);
        assert_eq!(off.state.record(Took { kind: 1, ahead: false }, None, rank), own);
    }

    #[test]
    fn a_short_job_goes_before_others_when_it_is_to_and_never_as_high_as_a_long_one() {
        // SAFETY: the thread's own.
        let rank = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let own = rank();
        let mut ring = Ring::new(0, true);
        ring.takes(&[(1, LONG), (2, LONG - 1)]);
        let took = |kind| Took { kind, ahead: false };
        ring.state.short = || true;
        let short = ring.state.record(took(2), None, rank);
        assert_eq!((short, rank()), (rank_of_short(above_the_rest()).0, own), "raised as long as it is recorded");
        assert!(ring.state.record(took(1), None, rank) > short);
        // Held off for its turn.
        ring.state.short = || false;
        assert_eq!((ring.state.record(took(2), None, rank), rank()), (own, own));
        // In the engine's order nobody is raised, whatever a part says.
        let mut off = Ring::new(0, false);
        off.takes(&[(2, LONG - 1)]);
        off.state.short = || true;
        assert_eq!(off.state.record(took(2), None, rank), own);
    }

    #[test]
    fn the_log_says_where_the_lighting_was() {
        let ring = Ring::new(0, true);
        assert_eq!(ring.state.lit_where(), "");
        for (on, n, us) in [(0, 3, 30_000), (1, 1, 13_500)] {
            ring.state.lit_on[on][0].store(n, Relaxed);
            ring.state.lit_on[on][1].store(us, Relaxed);
        }
        assert_eq!(
            ring.state.lit_where(),
            "; the lighting was on a fast core at both ends 3 times, 10.0 ms each, and on a slow one at one of them 1 times, 13.5 ms each"
        );
        assert_eq!(ring.state.lit_where(), "", "it begins anew");
    }

    #[test]
    fn the_log_says_what_ended_the_frames() {
        let ring = Ring::new(0, true);
        let s = &ring.state;
        assert_eq!(s.line(), None);
        for _ in 0..4 {
            s.begins();
            s.jobs.store(2, Relaxed);
            s.record(Took { kind: 200, ahead: false }, None, || ());
            s.record(Took { kind: 1, ahead: false }, None, || std::thread::sleep(std::time::Duration::from_millis(3)));
        }
        s.begins();
        let line = s.line().unwrap();
        assert!(line.starts_with("recording: 4 frames of 2 jobs; all done "), "{line}");
        assert!(line.contains("last done: lighting 100 %; the longest: lighting "), "{line}");
        assert_eq!(s.line(), None);
    }

    #[test]
    fn rank_cache_spares_calls_across_jobs_and_tracks_external_changes() {
        let mut held = None;
        let os_prio = Cell::new(0i32);
        let gets = Cell::new(0u32);
        let sets = Cell::new(0u32);
        let get = || {
            gets.set(gets.get() + 1);
            os_prio.get()
        };
        let set = |p: i32| {
            sets.set(sets.get() + 1);
            os_prio.set(p);
            true
        };

        // First short job raises 0 -> 1 (1 get + 1 set) and keeps 1 across consecutive short jobs (0 calls).
        assert_eq!(step_rank(&mut held, 0, Some(1), Some(1), get, set), None);
        assert_eq!((os_prio.get(), gets.get(), sets.get()), (1, 1, 1));
        for _ in 0..10 {
            assert_eq!(step_rank(&mut held, 0, Some(1), Some(1), get, set), None);
        }
        assert_eq!((os_prio.get(), gets.get(), sets.get()), (1, 1, 1));

        // Long job raises 1 -> 2 (0 gets, 1 set) and finish_rank restores 2 -> 1 (1 set).
        let finish = step_rank(&mut held, 0, Some(2), Some(1), get, set).expect("must drop back to short rank");
        assert_eq!((os_prio.get(), gets.get(), sets.get(), finish.after, finish.clear), (2, 1, 2, 1, false));
        finish_rank(&mut held, finish, 0, get, set);
        assert_eq!((os_prio.get(), gets.get(), sets.get()), (1, 1, 3));
        // Next short job still costs 0 calls.
        assert_eq!(step_rank(&mut held, 0, Some(1), Some(1), get, set), None);
        assert_eq!((os_prio.get(), gets.get(), sets.get()), (1, 1, 3));

        // Epoch bump for another thread (OS priority unchanged at 1): 1 get, 0 sets, remembers own=0.
        assert_eq!(step_rank(&mut held, 1, Some(1), Some(1), get, set), None);
        assert_eq!((os_prio.get(), gets.get(), sets.get(), held.unwrap().own), (1, 2, 3, 0));

        // External change during a long job: finish_rank must NOT clobber the external priority.
        let finish = step_rank(&mut held, 1, Some(2), Some(1), get, set).unwrap();
        os_prio.set(0); // another thread lowered us externally while the job ran
        finish_rank(&mut held, finish, 2, get, set);
        assert_eq!((os_prio.get(), held.unwrap().own, held.unwrap().now), (0, 0, 0));

        // External raise to 2: adopted as own=2, never lowered back to 0 when short turns off.
        os_prio.set(2);
        assert_eq!(step_rank(&mut held, 3, Some(1), Some(1), get, set), None);
        assert_eq!((os_prio.get(), held.unwrap().own, held.unwrap().now), (2, 2, 2));
        assert_eq!(step_rank(&mut held, 3, None, None, get, set), None);
        assert_eq!((os_prio.get(), held), (2, None));

        // Failed raise never schedules a finish_rank that would raise on drop.
        os_prio.set(0);
        assert_eq!(step_rank(&mut held, 3, Some(1), Some(1), get, |_| false), None);
        assert_eq!((os_prio.get(), held.unwrap().own, held.unwrap().now), (0, 0, 0));

        // Turning short off restores own=0 and clears cache; flush_rank also restores own=0.
        assert_eq!(step_rank(&mut held, 3, Some(1), Some(1), get, set), None);
        assert_eq!(os_prio.get(), 1);
        flush_rank(&mut held, 3, get, set);
        assert_eq!((os_prio.get(), held), (0, None));
    }

    #[test]
    fn rank_cache_keeps_short_rank_on_real_thread_and_restores_on_flush_or_unwind() {
        std::thread::spawn(|| {
            // SAFETY: this thread's own priority.
            let rank = || unsafe { GetThreadPriority(GetCurrentThread()) };
            let own = rank();
            let high = above_the_rest().0;
            let short = rank_of_short(above_the_rest()).0;
            assert!(short > own && high > short);

            let calls_before = RANK_CALLS.load(Relaxed);
            let gen_before = RANK_GEN.load(SeqCst);
            // 8 short jobs + 1 long job + 1 short job (would be 30 syscalls uncached).
            for i in 0..10 {
                let target = if i == 5 { Some(high) } else { Some(short) };
                let guard = enter_rank_cached(target, Some(short), true);
                assert_eq!(rank(), target.unwrap());
                drop(guard);
                assert_eq!(rank(), short, "stays at short rank between jobs (i={i})");
            }
            let calls_used = RANK_CALLS.load(Relaxed).saturating_sub(calls_before);
            let gen_bumps = RANK_GEN.load(SeqCst).saturating_sub(gen_before);
            assert!(calls_used <= 4 + gen_bumps, "expected <= {} syscalls for 10 jobs, got {calls_used}", 4 + gen_bumps);

            // Unwind during a long job must drop back from `high` to `short`.
            let panicked = std::panic::catch_unwind(|| {
                let _guard = enter_rank_cached(Some(high), Some(short), false);
                assert_eq!(rank(), high);
                panic!("simulated job unwind");
            });
            assert!(panicked.is_err());
            assert_eq!(rank(), short, "unwind restored short rank, never leaked high");

            // Turning cache off restores the thread's original base priority.
            flush_cached_rank(false);
            assert_eq!(rank(), own);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn stream_yield_gate_wakes_on_gap_urgent_waiter_backlog_and_timeout() {
        assert!(!gate_yields(0));
        assert!(gate_yields(1) && gate_yields(8));
        assert!(!gate_yields(1 | WAITER_ONE) && !gate_yields(WAITER_ONE));
        assert!(gate_yields(3 | EPOCH_ONE));

        // 1. Wakes immediately when the last recording job ends (gap opens).
        let gate = AtomicU32::new(2);
        std::thread::scope(|s| {
            let w = s.spawn(|| wait_on_gate(&gate, 2_000, || true));
            std::thread::sleep(Duration::from_millis(10));
            gate.fetch_sub(1, AcqRel);
            std::thread::sleep(Duration::from_millis(5));
            gate.fetch_sub(1, AcqRel);
            // SAFETY: local 4-byte atomic outlives scoped thread.
            unsafe { WakeByAddressAll(gate.as_ptr().cast()) };
            let waited = w.join().unwrap();
            assert!(waited < Duration::from_millis(500), "should wake on gap: {waited:?}");
        });

        // 2. Wakes immediately when an urgent waiter arrives while recording is still active.
        let gate = AtomicU32::new(4);
        std::thread::scope(|s| {
            let w = s.spawn(|| wait_on_gate(&gate, 2_000, || true));
            std::thread::sleep(Duration::from_millis(10));
            gate.fetch_add(WAITER_ONE, AcqRel);
            // SAFETY: local 4-byte atomic outlives scoped thread.
            unsafe { WakeByAddressAll(gate.as_ptr().cast()) };
            let waited = w.join().unwrap();
            assert!(waited < Duration::from_millis(500), "should wake on urgent waiter: {waited:?}");
        });

        // 3. Wakes immediately when the backlog epoch advances while recording is still active.
        let gate = AtomicU32::new(4);
        std::thread::scope(|s| {
            let w = s.spawn(|| wait_on_gate(&gate, 2_000, || true));
            std::thread::sleep(Duration::from_millis(10));
            gate.fetch_add(EPOCH_ONE, Release);
            // SAFETY: local 4-byte atomic outlives scoped thread.
            unsafe { WakeByAddressAll(gate.as_ptr().cast()) };
            let waited = w.join().unwrap();
            assert!(waited < Duration::from_millis(500), "should wake on backlog epoch: {waited:?}");
        });

        // 4. Bounded by timeout even if recording never clears (e.g. long shader hitch).
        let gate = AtomicU32::new(1);
        let waited = wait_on_gate(&gate, 15, || true);
        assert!(waited >= Duration::from_millis(5) && waited < Duration::from_millis(500), "timeout bound: {waited:?}");

        // 5. Default off: stream_yield_active is false and stream_yield_line is None unless explicitly enabled.
        if std::env::var_os("XIAOHU_NATIVE_PC_STREAM_YIELD").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert!(!stream_yield_active());
            assert_eq!(stream_yield_line(), None);
        }
    }

    #[test]
    fn early_long_promotes_medium_jobs_across_the_ring_and_skips_unready_head() {
        assert_eq!([1, 2, 3, 4, 5, 6, 8, 11, 16].map(may_go_ahead_early), [0, 1, 1, 2, 3, 4, 6, 9, 14]);
        assert!((1..=16).all(|n| may_go_ahead_early(n) < n));

        // 8-thread 60 ms ring: a 3.1 ms job is blocked by stock `choice()` (needs >= 4.0 ms) but promoted by `choice_early()` (needs >= 2.73 ms).
        let mut takes = vec![1_000u32; 57];
        takes.push(3_100);
        let waits = ready(&takes);
        assert_eq!(super::choice(&waits, 8, LONG, May::Any), 0);
        assert_eq!(choice_early(&waits, 8, EARLY_LONG_US, May::Any, true), (57, false));

        // Unready head (`head_unready`) is skipped for the oldest ready job behind it when `skip_head` is true, and kept when `skip_head` is false.
        let mut waits = ready(&[500, 400, 600]);
        waits[0].ready = false;
        waits[0].head_unready = true;
        assert_eq!(choice_early(&waits, 8, EARLY_LONG_US, May::Nothing, true), (1, true));
        assert_eq!(choice_early(&waits, 8, EARLY_LONG_US, May::Nothing, false), (0, false));

        // A head that is only gated by `from`/`own` (`head_unready == false`, `ready == false`) is NOT skipped when it reaches the head.
        waits[0].head_unready = false;
        assert_eq!(choice_early(&waits, 8, EARLY_LONG_US, May::Nothing, true), (0, false));
    }

    #[test]
    fn early_long_respects_spare_floor_learns_own_and_reports_log_line() {
        let queue = [Some(90), Some(15), Some(90)];
        let mut ring = Ring::new(0, true);
        ring.state.early_long = || true;
        ring.state.spare_left = || Some(24);
        ring.takes(&[(15, 2_700), (90, 300)]);
        ring.queue(&queue);

        // First frame: `own == 0`, so job 15 keeps its turn once and learns `own` when recorded.
        let first = queue.map(|_| ring.take().1.unwrap());
        assert_eq!(first.map(|t| (t.kind, t.ahead)), [(90, false), (15, false), (90, false)]);
        ring.state.record(first[1], None, || std::thread::sleep(Duration::from_millis(3)));
        assert!(ring.state.kinds[15].own.load(Relaxed) >= 2_500);

        // Second frame with ample spare blocks: job 15 is promoted ahead of job 90.
        ring.queue(&queue);
        assert_eq!(ring.take().1, Some(Took { kind: 15, ahead: true }));
        assert_eq!(ring.state.early_long_line(), "; early_long: 1 ahead (0 skipped unready, 0 spare-held)");
        assert_eq!(ring.state.early_long_line(), "", "counters reset after reporting");

        // Tight spare blocks (<= EARLY_SPARE_FLOOR): falls back to stock choice, does not promote a 2.7 ms job, and counts `spare-held`.
        let mut tight = Ring::new(0, true);
        tight.state.early_long = || true;
        tight.state.spare_left = || Some(EARLY_SPARE_FLOOR);
        tight.takes(&[(15, 2_700), (90, 300)]);
        tight.state.kinds[15].own.store(2_700, Relaxed);
        tight.state.kinds[90].own.store(300, Relaxed);
        tight.queue(&queue);
        assert_eq!(tight.take().1, Some(Took { kind: 90, ahead: false }));
        assert_eq!(tight.state.early_long_line(), "; early_long: 0 ahead (0 skipped unready, 1 spare-held)");
    }

    #[test]
    fn early_long_never_deadlocks_and_shortens_driving_frame() {
        // Worst-case strict-order completion: no job ends before all jobs ahead of it in the ring have ended, even with an unready head.
        for threads in [1u32, 2, 3, 4, 6, 8] {
            let mut ring = Ring::with_threads(125, true, threads);
            ring.state.early_long = || true;
            ring.state.spare_left = || Some(24);
            let kinds = [90u32, 91, 92, 1, 1, 11, 15];
            let times = [(1, 1_400), (SECOND_HALF, 4_000), (11, 3_100), (15, 2_700), (90, 300), (91, 300), (92, 300)];
            ring.queue(&kinds.map(Some));
            ring.halve(3);
            ring.state.kinds[90].ready.store(u32::MAX, Relaxed);
            for &(k, us) in &times {
                if k != 1 && k != SECOND_HALF {
                    ring.state.kinds[k].own.store(us, Relaxed);
                }
            }
            let (mut taken, mut done) = ([false; 7], [false; 7]);
            let mut held: Vec<Option<(usize, Took)>> = vec![None; threads as usize];
            while done.contains(&false) {
                let mut moved = false;
                for has in &mut held {
                    if let Some((place, took)) = *has {
                        if done[..place].contains(&false) {
                            continue;
                        }
                        ring.state.record(took, as_half(took.kind), || ());
                        (done[place], *has, moved) = (true, None, true);
                    }
                    if taken.contains(&false) {
                        ring.takes(&times);
                        let (Some(kind), Some(took)) = ring.take() else { panic!("ring exhausted early") };
                        let place = (0..kinds.len()).find(|&k| kinds[k] == kind && !taken[k]).unwrap();
                        (taken[place], *has, moved) = (true, Some((place, took)), true);
                    }
                }
                assert!(moved, "early_long deadlocked with {threads} threads");
            }
            assert_eq!((ring.state.ahead.load(Relaxed), ring.state.halves_ahead.load(Relaxed)), (0, 0));
        }

        // Realistic 8-thread driving ring (~60 ms total work, halved lighting + 2.3-3.9 ms passes late in the ring + early unready passes).
        let mut jobs: Vec<(u32, u32)> = vec![(3_900, 400), (1_400, 2_000), (1_200, 2_000), (1_500, 0)];
        jobs.extend([(700, 0); 24]);
        jobs.extend([(3_100, 500), (3_200, 500), (2_800, 500), (4_000, 0), (3_900, 0), (3_100, 500)]);
        jobs.extend([(600, 0); 20]);
        jobs.extend([(2_300, 0), (2_700, 0), (2_700, 0), (1_100, 0)]);
        let simulate = |early: bool| -> u32 {
            let mut waits: Vec<(u32, u32)> = jobs.clone();
            let mut threads = [(0u32, false); 8];
            while !waits.is_empty() {
                let free = (0..8).min_by_key(|&i| threads[i].0).unwrap();
                let now = threads[free].0;
                threads[free].1 = false;
                let ahead_now = threads.iter().filter(|t| t.1).count() as u32;
                let asked: Vec<_> = waits.iter().map(|&(takes, from)| Waits { takes, ready: from <= now, head_unready: from > now, ..Waits::default() }).collect();
                let k = if early {
                    let may = if ahead_now < may_go_ahead_early(8) { May::Any } else { May::Nothing };
                    choice_early(&asked, 8, EARLY_LONG_US, may, ahead_now + 1 < 8).0
                } else if ahead_now < may_go_ahead(8, false) {
                    super::choice(&asked, 8, LONG, May::Any)
                } else {
                    0
                };
                let (takes, from) = waits.remove(k);
                threads[free] = (now.max(from) + takes, k > 0);
            }
            threads.iter().map(|t| t.0).max().unwrap()
        };
        let (stock, with_early) = (simulate(false), simulate(true));
        assert!(with_early + 1_000 <= stock, "expected >= 1.0 ms shorter: stock={stock}, early_long={with_early}");
    }

    #[test]
    fn per_thread_taken_timestamp_is_not_clobbered_by_same_kind() {
        let ring = Ring::new(0, true);
        let s = &ring.state;
        s.begins();
        // Simulate this thread taking kind 67 at t = 0 while another worker overwrote `kinds[67].taken` with a much later timestamp.
        TAKEN_AT.set(Some((67, 0)));
        s.kinds[67].taken.store(50_000, Relaxed);
        std::thread::sleep(Duration::from_millis(2));
        s.record(Took { kind: 67, ahead: false }, None, || ());
        assert!(s.kinds[67].ready.load(Relaxed) >= 1_500, "used per-thread taken=0, not clobbered 50_000");
    }

    #[test]
    fn recording_duration_and_span_pack_without_loss() {
        for (done, span) in [(1, 1), (4_600, 22_400), (11_800, 14_400), (u32::MAX, u32::MAX)] {
            assert_eq!(unpack_recording(pack_recording(done, span)), (done, span));
        }
    }
}
