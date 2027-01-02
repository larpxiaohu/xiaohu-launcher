//! Where the time goes between the last recording job of a frame and the first one of the next (`XIAOHU_NATIVE_PC_GAP=1`, for the log alone; off).
//!
//! The threads that record stand in that time. On a Ryzen 7 5700X it was 5.4 ms a frame and more (30 Dec 2026), as much as a shorter lighting could save at all.
//! Two threads of the engine's go through it by turns. The one that draws takes the last lists, records the frame's last phase itself, ends the frame in it (our books
//! are a part of that) and says that it is idle. The one that runs the ticks has waited for the word: it has the frame heaps turn, and then the engine's workers run
//! a whole graph of jobs ([`GRAPHS`], some 112 of them), in which the next frame's list of phases is made. Only when the last of them is done does that thread give
//! the list away, and the one that draws begins the frame.
//!
//! Each station on that way notes when it was passed ([`At`]), each job of the graph when it began and when it was done. The next frame's first job adds them up
//! ([`first_job`]), and the regular report has for every step the mean and what 99 of 100 frames stay under, the longest jobs, and for two frames the jobs one behind
//! the other that the graph took so long for ([`chain`]): to shorten any other job would win nothing there. A worker that had gone to sleep is up some time after
//! the call, 40 microseconds on that processor: so it is counted how many of them were called while the graph ran, and how late they were.
//!
//! Beside the recording the tick moves the world, with another graph on the same workers. On the two processors where both are known it takes as long as the
//! thread that draws needs for a frame, or longer. The longer of the two ways is the frame, and only what lies in the gap behind the hand-over is a part of both. So the report
//! also has how long each of them was, who waited for whom, the same of the tick's graph, and where the engine's thread stood in its tick ([`waits`]): of all that
//! time it works half a millisecond itself.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use xiaohu_native_game::hooks::Function;

const SWITCH: &str = "XIAOHU_NATIVE_PC_GAP";

/// What is passed on the way, in its order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum At {
    /// The last recording job is done, on whatever thread.
    Recorded,
    /// The thread that draws has all of the lists, and records the frame's last phase itself.
    LastPhase,
    /// In that phase it ends the frame (`+0x2246A53`, `+0x11FDBA`): our books first, then the engine's own end of it.
    Books,
    BooksDone,
    Ended,
    LastPhaseOver,
    /// It says that it is idle.
    Idle,
    /// The engine's thread goes on.
    Heard,
    /// It has the frame heaps turn, with what of ours belongs to that.
    Turns,
    Turned,
    /// The workers run the graph.
    Graph,
    GraphDone,
    /// The next frame's list is given away.
    Given,
    /// The thread that draws goes on.
    Taken,
    /// It records the frame's first phase itself, too.
    FirstPhase,
    /// In that phase the frame begins (`+0x2246994`, `+0x120CF3`), and in its beginning: ours.
    Posting,
    Posted,
    FirstPhaseOver,
    /// The first recording job is queued.
    Queued,
}
const STATIONS: usize = At::Queued as usize + 1;

/// What lies between a station and the next, for the log.
const STEPS: [&str; STATIONS - 1] = [
    "taking the last lists",
    "the last phase until the frame's end",
    "our books",
    "the engine's end of the frame",
    "the rest of the last phase",
    "to the word that it is over",
    "until the engine's thread goes on",
    "to the heaps' turn",
    "the heaps' turn",
    "to the graph",
    "the graph",
    "to the next list",
    "until the thread that draws goes on",
    "to the first phase",
    "the frame's beginning",
    "ours in it",
    "the rest of the first phase",
    "to the first job",
];

/// The phases the thread that draws records itself: "begin of the frame's draws" and "end of the frame's draws".
const FIRST: u32 = 62;
const LAST: u32 = 64;

/// A call in the engine's code, and the function it is to.
struct Call {
    at: usize,
    to: usize,
}

/// The tick comes to the hand-over.
const COMES: Call = Call { at: 0x81_26A2, to: 0x23C_F6A0 };
/// There it waits for the thread that draws.
const HEARS: Call = Call { at: 0x23C_F730, to: 0x23C_EEB0 };
/// It begins the graph, and waits for the end of it.
const BEGINS: Call = Call { at: 0x209_7AE3, to: 0x509_B3E0 };
const IS_DONE: Call = Call { at: 0x3D9_7373, to: 0x509_8940 };
/// It gives the next frame's list away.
const GIVES: Call = Call { at: 0x3D9_73C1, to: 0x51_1A40 };
/// The thread that draws waits for that.
const TAKES: Call = Call { at: 0x23C_F4D7, to: 0x17B_D6E0 };
/// It says that it is idle. (Where the engine ends a frame in another way it says so elsewhere: such a frame is left out here.)
const IS_IDLE: Call = Call { at: 0x23C_F547, to: 0x1F6_E8E0 };

/// What the engine calls before and behind every job of a graph, `(graph, job, ..)`: `push rsi; push rdi; sub rsp, 28h`, and `push rsi; sub rsp, 20h`.
const JOB_BEGINS: Function = Function { rva: 0x4DA_7430, entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28], rip_relative: &[] };
const JOB_ENDS: Function = Function { rva: 0x4DA_2850, entry: &[0x56, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] };
/// Its wait for an event, `(event)`: `mov edx, -1`, and a jump to the system's.
const WAIT: Function = Function { rva: 0x17_84D0, entry: &[0xBA, 0xFF, 0xFF, 0xFF, 0xFF], rip_relative: &[] };
/// Its code ends before this.
const CODE: usize = 0x5F4_1000;

/// In a job: what it runs, and its number in the graph.
const RUNS: usize = 0x50;
const NUMBER: usize = 0x88;

/// So many jobs of a graph have a place here.
const JOBS: usize = 1024;

/// When a job of a graph began and ended last, and what it runs.
struct Job {
    began: AtomicU64,
    ended: AtomicU64,
    runs: AtomicUsize,
}

/// A graph of the engine's: where it has the pointer to it, and its jobs by their numbers.
struct Graph {
    at: usize,
    jobs: [Job; JOBS],
}

impl Graph {
    const fn new(at: usize) -> Graph {
        Graph { at, jobs: [const { Job { began: AtomicU64::new(0), ended: AtomicU64::new(0), runs: AtomicUsize::new(0) } }; JOBS] }
    }

    /// What of it ran from one time to another.
    fn ran(&self, from: u64, to: u64) -> Vec<Run> {
        let run = |(number, job): (usize, &Job)| {
            let (began, ended) = (job.began.load(Relaxed), job.ended.load(Relaxed));
            (began >= from && ended >= began && began <= to).then(|| Run { number, began: ns(began - from), ended: ns(ended - from) })
        };
        self.jobs.iter().enumerate().filter_map(run).collect()
    }

    /// What the log calls a job.
    fn name(&self, number: usize) -> String {
        format!("#{number} +{:#x}", self.jobs[number].runs.load(Relaxed).wrapping_sub(BASE.load(Relaxed)))
    }
}

/// The one between two frames, and the one of the tick.
static GRAPHS: [Graph; 2] = [Graph::new(0x93F_3628), Graph::new(0x93F_35D8)];

static ON: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static PASSED: [AtomicU64; STATIONS] = [const { AtomicU64::new(0) }; STATIONS];
/// When the tick came to the hand-over (before the other thread was idle, or behind that), and how long it had taken until then.
static CAME: AtomicU64 = AtomicU64::new(0);
static TOOK: AtomicU64 = AtomicU64::new(0);
/// When the tick began, behind its sleep, and the thread it is on. (The next one may have begun when a frame's first job is queued.)
static TICKED: AtomicU64 = AtomicU64::new(0);
static TICKS: AtomicU32 = AtomicU32::new(0);
/// When the thread that draws got the list of the frame it records now.
static DRAWS: AtomicU64 = AtomicU64::new(0);
/// The engine's own functions behind ours.
static WAITS: AtomicUsize = AtomicUsize::new(0);
static BEFORE_JOB: AtomicUsize = AtomicUsize::new(0);
static BEHIND_JOB: AtomicUsize = AtomicUsize::new(0);
/// When the last of our books was done.
static BOOKED: AtomicU64 = AtomicU64::new(0);
/// The graph between two frames runs.
static RUNS_NOW: AtomicBool = AtomicBool::new(false);

/// Whether the 112-job serial graph between two frames is running right now.
#[inline]
pub(super) fn runs_now() -> bool {
    RUNS_NOW.load(Relaxed)
}
/// Workers that were woken meanwhile, and how long they took to be there, together (nanoseconds).
static WOKEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// What spares a frame work (`RECORDER_V2` by itself, the others by switches of their own), place by place. A part can be there and find nothing to do: of three that were measured on 30 Dec 2026 two
/// did something in 4 % of the frames only, and the numbers said "no gain" of what had hardly been tried.
#[derive(Clone, Copy)]
pub(crate) enum Did {
    Room,
    Raised,
    Targets,
    Tables,
    Views,
    Barriers,
    Wakes,
    Programs,
    World,
}
/// What the log calls these.
const DID: [&str; Did::World as usize + 1] = [
    "FRAME_HEAP_FAST: room out of the thread's own piece",
    "RECORDER_V2: raised bits at once",
    "RECORDER_V2: targets as they were",
    "RECORDER_V2: tables as they were",
    "VIEWS_V2: views the list has already",
    "BARRIERS_IN_PLACE: barriers without asking for memory",
    "WARM_WAKES, JOB_WAKE_GRADED: workers woken without the system",
    "PROGRAM_BOOK: other programs a recorder knew by itself",
    "WORLD_JOBS: jobs for the things of the world spared",
];

/// Every thread counts for itself, of each place: how often there was something to spare, and how often it was spared.
#[repr(align(128))]
#[derive(Default)]
struct Tally([[AtomicU64; 2]; DID.len()]);
static TALLIES: Mutex<Vec<&'static Tally>> = Mutex::new(Vec::new());

thread_local! {
    static MINE: &'static Tally = {
        let mine: &'static Tally = Box::leak(Box::<Tally>::default());
        TALLIES.lock().unwrap_or_else(PoisonError::into_inner).push(mine);
        mine
    };
}

/// One of these parts could have spared something `of` times, and did so `spared` times.
#[inline]
pub(crate) fn did(place: Did, spared: u64, of: u64) {
    if on() {
        MINE.with(|mine| {
            // (Nobody else writes here.)
            for (count, more) in mine.0[place as usize].iter().zip([of, spared]) {
                count.store(count.load(Relaxed) + more, Relaxed);
            }
        });
    }
}

/// What the parts did in so many frames, for the log: from all counts then to all counts now.
fn did_line(before: &[[u64; 2]; DID.len()], now: &[[u64; 2]; DID.len()], frames: usize) -> Option<String> {
    let each = |n: u64| n as f64 / frames.max(1) as f64;
    let places: Vec<_> = DID
        .iter()
        .zip(before.iter().zip(now))
        .filter_map(|(what, (before, now))| {
            let [of, spared] = [0, 1].map(|n| now[n].saturating_sub(before[n]));
            (of > 0).then(|| format!("{what} {:.0} of {:.0} ({:.0} %)", each(spared), each(of), spared as f64 * 100.0 / of as f64))
        })
        .collect();
    (!places.is_empty()).then(|| format!("less work, a frame: {}", places.join("; ")))
}

/// The same since the last time this was asked.
fn what_they_did(frames: usize) -> Option<String> {
    static BEFORE: Mutex<[[u64; 2]; DID.len()]> = Mutex::new([[0; 2]; DID.len()]);
    let mut now = [[0; 2]; DID.len()];
    for tally in TALLIES.lock().unwrap_or_else(PoisonError::into_inner).iter() {
        now.iter_mut().flatten().zip(tally.0.iter().flatten()).for_each(|(sum, count)| *sum += count.load(Relaxed));
    }
    let before = std::mem::replace(&mut *BEFORE.lock().unwrap_or_else(PoisonError::into_inner), now);
    did_line(&before, &now, frames)
}

/// (While nobody asks, all of this is one look at a word that nobody writes.)
#[inline]
fn on() -> bool {
    ON.load(Relaxed)
}

/// Nanoseconds since the first time this was asked; never nought.
fn now() -> u64 {
    static SINCE: OnceLock<Instant> = OnceLock::new();
    SINCE.get_or_init(Instant::now).elapsed().as_nanos() as u64 + 1
}

fn ns(ns: u64) -> u32 {
    u32::try_from(ns).unwrap_or(u32::MAX)
}

/// The calling thread passes a station.
pub(crate) fn pass(at: At) {
    if on() {
        PASSED[at as usize].store(now(), Relaxed);
    }
}

/// A tick begins on the calling thread.
pub(crate) fn ticks() {
    if on() {
        TICKED.store(now(), Relaxed);
        // SAFETY: a plain question.
        TICKS.store(unsafe { GetCurrentThreadId() }, Relaxed);
    }
}

/// A recording job is done: the last one counts.
pub(super) fn recorded() {
    if on() {
        PASSED[At::Recorded as usize].fetch_max(now(), Relaxed);
    }
}

/// A worker is awake again, so many ticks of the processor's clock after it was called, of which a microsecond has `ticks`.
pub(super) fn woken(late: u64, ticks: u64) {
    if on() && RUNS_NOW.load(Relaxed) {
        WOKEN[0].fetch_add(1, Relaxed);
        WOKEN[1].fetch_add(late.saturating_mul(1000) / ticks.max(1), Relaxed);
    }
}

/// A phase the thread that draws records itself, by `f`.
pub(super) fn phase<T>(id: Option<u32>, f: impl FnOnce() -> T) -> T {
    let of = match id {
        Some(FIRST) => Some((At::FirstPhase, At::FirstPhaseOver)),
        Some(LAST) => Some((At::LastPhase, At::LastPhaseOver)),
        _ => None,
    };
    if let Some((begins, _)) = of {
        pass(begins);
    }
    let answer = f();
    if let Some((_, over)) = of {
        pass(over);
    }
    answer
}

/// Of our books at a frame's end this was done since the last time something was, or since they began. (By the thread that draws alone.)
pub(crate) fn booked(what: &'static str) {
    if !on() {
        return;
    }
    let now = now();
    let took = now.saturating_sub(BOOKED.swap(now, Relaxed).max(PASSED[At::Books as usize].load(Relaxed)));
    let mut totals = totals();
    match totals.books.iter_mut().find(|(name, ..)| *name == what) {
        Some((_, all, most)) => (*all, *most) = (*all + took, took.max(*most)),
        None => totals.books.push((what, took, took)),
    }
}

/// The way of one frame, in nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Way {
    steps: [u32; STEPS.len()],
    /// How long the engine's thread had waited when the other one said that it was idle, or how much later it came itself.
    waited: u32,
    late: u32,
    /// The two ways that go beside each other before the gap: the thread that draws from the frame's list on until it is idle, and the tick from its beginning on
    /// until it comes to the hand-over.
    draws: u32,
    ticks: u32,
}

impl Way {
    /// `came`: when the tick came to the hand-over, and `ticks`: how long it had taken until then; `list`: when the thread that draws got the list. None if a station
    /// was not passed, or not in its order: the frame of a menu, one the engine ended in another way, or what lies between two worlds.
    fn of(passed: &[u64; STATIONS], came: u64, ticks: u64, list: u64) -> Option<Way> {
        const LONGEST: u64 = 1_000_000_000;
        if passed.contains(&0) || came == 0 || !passed.is_sorted() || passed[STATIONS - 1] - passed[0] > LONGEST {
            return None;
        }
        let idle = passed[At::Idle as usize];
        Some(Way {
            steps: std::array::from_fn(|n| ns(passed[n + 1] - passed[n])),
            waited: ns(idle.saturating_sub(came)),
            late: ns(came.saturating_sub(idle)),
            draws: ns(idle.saturating_sub(list)),
            ticks: ns(ticks),
        })
    }

    fn whole(&self) -> u32 {
        self.steps.iter().sum()
    }
}

/// Which station a frame without its whole way lacks: the first that was not passed, or (true) that was passed before the one in front of it.
fn lacks(passed: &[u64; STATIONS]) -> Option<(usize, bool)> {
    let not = passed.iter().position(|at| *at == 0).map(|n| (n, false));
    not.or_else(|| passed.windows(2).position(|two| two[1] < two[0]).map(|n| (n + 1, true)))
}

/// A job of a graph that ran once: its number, and when it began and ended (nanoseconds from the beginning of what is looked at).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    number: usize,
    began: u32,
    ended: u32,
}

/// The jobs a graph took so long for: the one that ended last, before it the one that had ended last when that one began, and so on.
fn chain(runs: &[Run]) -> Vec<Run> {
    /// More than that says no more.
    const LINKS: usize = 48;
    let mut chain: Vec<Run> = runs.iter().copied().max_by_key(|r| r.ended).into_iter().collect();
    while chain.len() < LINKS
        && let Some(&first) = chain.last()
        && let Some(before) = runs.iter().copied().filter(|r| r.ended <= first.began && r.began < first.began).max_by_key(|r| r.ended)
    {
        chain.push(before);
    }
    chain.reverse();
    chain
}

/// How long each of some jobs ran while no other one of them did, and for how long none did, of the `whole` time (nanoseconds). For what a job does alone all of the
/// others wait: to shorten that shortens the graph by as much, whatever their order is. ([`chain`] goes by the times only: a small job that ends at the right moment can
/// stand there in the place of a long one.)
fn alone(whole: u32, runs: &[Run]) -> (Vec<u64>, u64) {
    let mut turns: Vec<(u32, bool, usize)> = Vec::new();
    for (n, run) in runs.iter().enumerate().filter(|(_, run)| run.ended > run.began) {
        turns.extend([(run.began, true, n), (run.ended, false, n)]);
    }
    // (Where one ends as another begins, the end comes first.)
    turns.sort_unstable();
    let (mut alone, mut none, mut since) = (vec![0u64; runs.len()], 0u64, 0u32);
    let mut going: Vec<usize> = Vec::new();
    for (at, begins, n) in turns {
        let took = u64::from(at - since);
        match going[..] {
            [] => none += took,
            [only] => alone[only] += took,
            _ => {}
        }
        since = at;
        if begins {
            going.push(n);
        } else {
            going.retain(|other| *other != n);
        }
    }
    (alone, none + u64::from(whole.saturating_sub(since)))
}

/// The mean of some times, and what 99 of 100 of them stay under, in milliseconds.
fn of_hundred(mut all: Vec<u32>) -> (f64, f64) {
    if all.is_empty() {
        return (0.0, 0.0);
    }
    all.sort_unstable();
    let mean = all.iter().map(|&ns| f64::from(ns)).sum::<f64>() / all.len() as f64;
    (mean / 1e6, f64::from(all[(all.len() * 99).div_ceil(100) - 1]) / 1e6)
}

/// What the jobs of a graph did since the last line.
struct Jobs {
    times: u32,
    /// Of each, by its number: how often it ran, when it began, and how long it took, in sums.
    all: Vec<[u64; 3]>,
    /// How long the graph took when it took longest, and its jobs then; and the last time.
    longest: (u32, Vec<Run>),
    newest: (u32, Vec<Run>),
    /// The same of every third frame, for who held it in how many of them ([`Jobs::held`]).
    kept: Vec<(u32, Vec<Run>)>,
}

impl Jobs {
    const NONE: Jobs = Jobs { times: 0, all: Vec::new(), longest: (0, Vec::new()), newest: (0, Vec::new()), kept: Vec::new() };

    fn once(&mut self, took: u32, runs: Vec<Run>) {
        self.times += 1;
        for run in &runs {
            if self.all.len() <= run.number {
                self.all.resize(run.number + 1, [0; 3]);
            }
            let sums = &mut self.all[run.number];
            *sums = [sums[0] + 1, sums[1] + u64::from(run.began), sums[2] + u64::from(run.ended.saturating_sub(run.began))];
        }
        if took > self.longest.0 {
            self.longest = (took, runs.clone());
        }
        /// So many are enough, however long nobody asks.
        const MOST: usize = 200;
        if self.times % 3 == 1 && self.kept.len() < MOST {
            self.kept.push((took, runs.clone()));
        }
        self.newest = (took, runs);
    }

    /// Which jobs held the graph, over all the frames that were kept: in how many of them each stood in the row that it took so long for ([`chain`]), how long it took
    /// then, and how long it ran [`alone`], a frame. What is alone for long is what the frame waits for; what is in no row and never alone may take as long as it likes.
    /// (Reckoned here, by the thread that writes the log.)
    fn held(&self, of: &str, name: &dyn Fn(usize) -> String) -> Option<String> {
        /// So many are named.
        const NAMED: usize = 16;
        // Of each, by its number: how often it stood in the row, how long it took then, and how long it was alone.
        let (mut held, mut none) = (vec![[0u64; 3]; JOBS], 0u64);
        for (took, runs) in &self.kept {
            for r in chain(runs) {
                let [times, time, _] = &mut held[r.number];
                *times += 1;
                *time += u64::from(r.ended.saturating_sub(r.began));
            }
            let (alone, nobody) = alone(*took, runs);
            for (r, ns) in runs.iter().zip(alone) {
                held[r.number][2] += ns;
            }
            none += nobody;
        }
        let mut held: Vec<(usize, [u64; 3])> = held.into_iter().enumerate().filter(|(_, [times, _, alone])| times + alone > 0).collect();
        if held.is_empty() {
            return None;
        }
        held.sort_by_key(|(_, [_, took, alone])| std::cmp::Reverse(took + alone));
        let (frames, ms) = (self.kept.len() as f64, |ns: u64, of: f64| ns as f64 / 1e6 / of);
        let named: Vec<_> = held
            .iter()
            .take(NAMED)
            .map(|&(number, [times, took, alone])| {
                let times = times as f64;
                format!("{} in {:.0} %, {:.2} ms each, alone {:.2}", name(number), times * 100.0 / frames, ms(took, times.max(1.0)), ms(alone, frames))
            })
            .collect();
        Some(format!("{of}, who held it in {frames} frames: {}; for {:.2} ms a frame none of them ran", named.join("; "), ms(none, frames)))
    }

    fn lines(&self, of: &str, name: &dyn Fn(usize) -> String) -> Vec<String> {
        /// So many are named.
        const NAMED: usize = 24;
        let mut jobs: Vec<_> = self.all.iter().enumerate().filter(|(_, sums)| sums[0] > 0).collect();
        if jobs.is_empty() {
            return Vec::new();
        }
        jobs.sort_by_key(|(_, sums)| std::cmp::Reverse(sums[2]));
        let each = |sum: u64, n: u64| sum as f64 / 1e6 / n as f64;
        let all: u64 = jobs.iter().map(|(_, sums)| sums[2]).sum();
        let named: Vec<_> = jobs.iter().take(NAMED).map(|(n, s)| format!("{} {:.2} from {:.2}", name(*n), each(s[2], s[0]), each(s[1], s[0]))).collect();
        let mut lines = vec![format!("{of}: {} jobs, {:.2} ms a frame together; the longest: {}", jobs.len(), each(all, self.times.into()), named.join(", "))];
        for (when, (took, runs)) in [("when it took longest", &self.longest), ("the last time", &self.newest)] {
            let chain = chain(runs);
            let ms = |ns: u32| f64::from(ns) / 1e6;
            let work: u64 = chain.iter().map(|r| u64::from(r.ended.saturating_sub(r.began))).sum();
            let links: Vec<_> = chain.iter().map(|r| format!("{} {:.2} to {:.2}", name(r.number), ms(r.began), ms(r.ended))).collect();
            lines.push(format!(
                "{of}, what held it {when}: {:.2} ms, {:.2} of them in {} jobs one behind the other, the rest between two: {}",
                ms(*took),
                work as f64 / 1e6,
                chain.len(),
                links.join(", ")
            ));
        }
        lines.extend(self.held(of, name));
        lines
    }
}

/// All frames since the last line.
struct Totals {
    ways: Vec<Way>,
    left_out: u32,
    /// Of those left out, by the station: how often it was not passed, and how often too early ([`lacks`]).
    lacks: [[u32; 2]; STATIONS],
    /// Of each of our books: all of its time, and the most in a frame.
    books: Vec<(&'static str, u64, u64)>,
    /// Where the engine's thread stood in its ticks, by who called whom: how often, how long, and how far into the tick it began, in sums.
    stands: Vec<([u32; 3], [u64; 3])>,
    /// Of the two graphs, as [`GRAPHS`] has them.
    jobs: [Jobs; 2],
}

static TOTALS: Mutex<Totals> = Mutex::new(Totals::NONE);

fn totals() -> MutexGuard<'static, Totals> {
    TOTALS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Totals {
    const NONE: Totals = Totals { ways: Vec::new(), left_out: 0, lacks: [[0; 2]; STATIONS], books: Vec::new(), stands: Vec::new(), jobs: [Jobs::NONE; 2] };

    fn frame(&mut self, way: Option<Way>, runs: Vec<Run>) {
        /// Nobody has asked for that long: what is there stays.
        const MOST: usize = 4096;
        let Some(way) = way.filter(|_| self.ways.len() < MOST) else {
            self.left_out += 1;
            return;
        };
        self.jobs[0].once(way.steps[At::Graph as usize], runs);
        self.ways.push(way);
    }

    /// Not one frame had its whole way (on 30 Dec 2026 five runs of five minutes had this log on, and not a line of it): what they lacked, and what is known all the
    /// same, the tick's own length and its graph.
    fn why_none(&self, name: impl Fn(usize, usize) -> String) -> Vec<String> {
        if self.left_out == 0 {
            return Vec::new();
        }
        let mut lacks: Vec<(u32, String)> = Vec::new();
        for (n, [not, early]) in self.lacks.iter().enumerate() {
            let station = if n == 0 { "the last recording job" } else { STEPS[n - 1] };
            lacks.extend([(*not, format!("the end of \"{station}\" was not passed")), (*early, format!("the end of \"{station}\" was passed too early"))]);
        }
        lacks.retain(|(times, _)| *times > 0);
        lacks.sort_by_key(|(times, _)| std::cmp::Reverse(*times));
        let lacks: Vec<_> = lacks.iter().map(|(times, what)| format!("{what} in {times}")).collect();
        let (mean, most) = of_hundred(self.jobs[1].kept.iter().map(|(took, _)| *took).collect());
        let mut lines = vec![format!(
            "the gap: none of {} frames had its whole way; {}; the tick took {mean:.2} ms until the hand-over, 99 of 100 within {most:.2}",
            self.left_out,
            if lacks.is_empty() { "no tick came to the hand-over, or a second lay between".to_owned() } else { lacks.join(", ") }
        )];
        lines.extend(self.jobs[1].lines("the tick, its graph", &|number| name(1, number)));
        lines
    }

    fn lines(&self, name: impl Fn(usize, usize) -> String, [woken, late]: [u64; 2]) -> Vec<String> {
        /// So many places are named.
        const NAMED: usize = 24;
        if self.ways.is_empty() {
            return self.why_none(name);
        }
        let of = |f: &dyn Fn(&Way) -> u32| of_hundred(self.ways.iter().map(f).collect());
        let (mean, most) = of(&Way::whole);
        let steps: Vec<_> = STEPS
            .iter()
            .enumerate()
            .map(|(n, step)| {
                let (mean, most) = of(&|w| w.steps[n]);
                format!("{step} {mean:.2} ({most:.2})")
            })
            .collect();
        let [waited, behind, draws, ticks] = [of(&|w| w.waited), of(&|w| w.late), of(&|w| w.draws), of(&|w| w.ticks)];
        let frames = self.ways.len() as f64;
        let mut lines = vec![format!(
            "the gap: {} frames, {} left out; {mean:.2} ms from a frame's last recording job to the next one's first, 99 of 100 within {most:.2}: {}; before it the thread that \
             draws was {:.2} ({:.2}) on its way and the tick {:.2} ({:.2}), which had waited {:.2} ({:.2}) when the other one was idle, or came {:.2} ({:.2}) later; {:.1} workers \
             were woken while the graph ran and up {:.1} us after the call",
            self.ways.len(),
            self.left_out,
            steps.join(", "),
            draws.0,
            draws.1,
            ticks.0,
            ticks.1,
            waited.0,
            waited.1,
            behind.0,
            behind.1,
            woken as f64 / frames,
            late as f64 / 1e3 / woken.max(1) as f64
        )];
        if !self.books.is_empty() {
            let books: Vec<_> = self.books.iter().map(|(what, all, most)| format!("{what} {:.3} ({:.2})", *all as f64 / 1e6 / frames, *most as f64 / 1e6)).collect();
            lines.push(format!("the gap, our books, each a frame and at most: {}", books.join(", ")));
        }
        lines.extend(self.jobs[0].lines("the gap, its graph", &|number| name(0, number)));
        lines.extend(self.jobs[1].lines("the tick, its graph", &|number| name(1, number)));
        if !self.stands.is_empty() {
            let mut stands: Vec<_> = self.stands.iter().collect();
            stands.sort_by_key(|(_, sums)| std::cmp::Reverse(sums[1]));
            let all: u64 = stands.iter().map(|(_, sums)| sums[1]).sum();
            let ms = |ns: u64, of: f64| ns as f64 / 1e6 / of;
            let named: Vec<_> = stands
                .iter()
                .take(NAMED)
                .map(|(by, [n, took, into])| {
                    let by: Vec<_> = by.iter().filter(|at| **at != 0).map(|at| format!("+{at:#x}")).collect();
                    format!("{} {:.2} from {:.2} ({:.1} times)", by.join(" < "), ms(*took, frames), ms(*into, *n as f64), *n as f64 / frames)
                })
                .collect();
            lines.push(format!("the tick, where its thread stood, {:.2} ms a frame: {}", ms(all, frames), named.join(", ")));
        }
        lines
    }
}

/// The first recording job of a frame is about to be queued: what lies behind the last one of the frame before is over.
pub(super) fn first_job() {
    if !on() {
        return;
    }
    pass(At::Queued);
    let passed = PASSED.each_ref().map(|at| at.swap(0, Relaxed));
    let list = DRAWS.swap(passed[At::Taken as usize], Relaxed);
    let way = Way::of(&passed, CAME.swap(0, Relaxed), TOOK.load(Relaxed), list);
    let runs = if way.is_some() { GRAPHS[0].ran(passed[At::Graph as usize], passed[At::GraphDone as usize]) } else { Vec::new() };
    let mut totals = totals();
    if way.is_none()
        && let Some((station, early)) = lacks(&passed)
    {
        totals.lacks[station][usize::from(early)] += 1;
    }
    totals.frame(way, runs);
}

/// What it was since the last time, for the log.
pub(crate) fn lines() -> Vec<String> {
    if !on() {
        return Vec::new();
    }
    let all = std::mem::replace(&mut *totals(), Totals::NONE);
    let mut lines = all.lines(|graph, number| GRAPHS[graph].name(number), WOKEN.each_ref().map(|n| n.swap(0, Relaxed)));
    if !lines.is_empty() {
        lines.extend(what_they_did(all.ways.len() + all.left_out as usize));
    }
    lines
}

/// The engine's function a call was to, with the argument it has. (Some take none, and do not look at it.)
fn engines(call: &Call, argument: usize) -> usize {
    // SAFETY: the function the call is to in the program that is mapped there, on the thread and with the argument it would have been called with.
    unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> usize>(BASE.load(Relaxed) + call.to)(argument) }
}

/// The engine's thread stood from one time to another, called from here.
fn stood(from: u64, to: u64) {
    /// Less is no wait: what it was for was there.
    const LEAST: u64 = 2_000;
    if to < from + LEAST {
        return;
    }
    let mut frames = [std::ptr::null_mut(); 12];
    // SAFETY: walks this thread's own stack into the array it is given.
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    let base = BASE.load(Relaxed);
    let mut up = frames[..usize::from(n)].iter().map(|f| (*f as usize).wrapping_sub(base)).filter(|at| *at < CODE).map(|at| at as u32);
    let by: [u32; 3] = std::array::from_fn(|_| up.next().unwrap_or(0));
    let more = [1, to - from, from.saturating_sub(TICKED.load(Relaxed))];
    let mut totals = totals();
    match totals.stands.iter_mut().find(|(who, _)| *who == by) {
        Some((_, sums)) => sums.iter_mut().zip(more).for_each(|(sum, more)| *sum += more),
        None => totals.stands.push((by, more)),
    }
}

/// In place of the engine's wait for an event.
extern "system" fn waits(event: usize) -> usize {
    // SAFETY: what the detour left there: the function this stands in for, with its argument.
    let engines = || unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> usize>(WAITS.load(Acquire))(event) };
    // SAFETY: a plain question.
    if !on() || TICKS.load(Relaxed) != unsafe { GetCurrentThreadId() } {
        return engines();
    }
    let from = now();
    let answer = engines();
    stood(from, now());
    answer
}

/// (What the tick's graph did is known here: it is through.)
extern "system" fn comes(argument: usize) -> usize {
    if on() {
        let (now, ticked) = (now(), TICKED.load(Relaxed));
        let took = now.saturating_sub(ticked);
        CAME.store(now, Relaxed);
        TOOK.store(took, Relaxed);
        let runs = GRAPHS[1].ran(ticked, now);
        totals().jobs[1].once(ns(took), runs);
    }
    engines(&COMES, argument)
}

extern "system" fn hears(argument: usize) -> usize {
    let answer = engines(&HEARS, argument);
    pass(At::Heard);
    answer
}

extern "system" fn begins(graph: usize) -> usize {
    RUNS_NOW.store(true, Relaxed);
    pass(At::Graph);
    engines(&BEGINS, graph)
}

extern "system" fn is_done(graph: usize) -> usize {
    let answer = engines(&IS_DONE, graph);
    RUNS_NOW.store(false, Relaxed);
    pass(At::GraphDone);
    answer
}

/// (Before the engine's: behind it the other thread runs.)
extern "system" fn gives(argument: usize) -> usize {
    pass(At::Given);
    engines(&GIVES, argument)
}

extern "system" fn takes(argument: usize) -> usize {
    let answer = engines(&TAKES, argument);
    pass(At::Taken);
    answer
}

extern "system" fn is_idle(argument: usize) -> usize {
    pass(At::Idle);
    engines(&IS_IDLE, argument)
}

/// The place here of a job, if its graph is one of the two.
fn place(graph: usize, job: usize) -> Option<&'static Job> {
    let base = BASE.load(Relaxed);
    // SAFETY: the engine's own pointers to its graphs, which stay, and a job of the one that is running, as the engine gives them to these functions.
    unsafe {
        let of = GRAPHS.iter().find(|of| ((base + of.at) as *const usize).read() == graph)?;
        let here = of.jobs.get(((job + NUMBER) as *const u32).read() as usize)?;
        here.runs.store(((job + RUNS) as *const usize).read(), Relaxed);
        Some(here)
    }
}

extern "system" fn job_begins(graph: usize, job: usize, whose: usize) -> usize {
    if on()
        && let Some(here) = place(graph, job)
    {
        here.began.store(now(), Relaxed);
    }
    // SAFETY: what the detour left there: the function this stands in for, with its arguments.
    unsafe { std::mem::transmute::<usize, extern "system" fn(usize, usize, usize) -> usize>(BEFORE_JOB.load(Acquire))(graph, job, whose) }
}

extern "system" fn job_ends(graph: usize, job: usize, whose: usize) -> usize {
    // SAFETY: as above.
    let answer = unsafe { std::mem::transmute::<usize, extern "system" fn(usize, usize, usize) -> usize>(BEHIND_JOB.load(Acquire))(graph, job, whose) };
    if on()
        && let Some(here) = place(graph, job)
    {
        here.ended.store(now(), Relaxed);
    }
    answer
}

/// The five bytes of a call.
fn bytes(call: &Call) -> [u8; 5] {
    let [a, b, c, d] = ((call.to as i64 - (call.at as i64 + 5)) as i32).to_le_bytes();
    [0xE8, a, b, c, d]
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let log_on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_GAP");
    let awake = super::parts::GAP_AWAKE.wanted() && super::jobs::has_next();
    if !log_on && !awake {
        return;
    }
    BASE.store(base, Relaxed);
    if !log_on {
        let mut ok = true;
        // Hook `IS_DONE` before `BEGINS` so a partial hook failure cannot leave `RUNS_NOW` permanently true.
        for (call, ours) in [(&IS_DONE, is_done as *const () as usize), (&BEGINS, begins as *const () as usize)] {
            // SAFETY: by contract; the bytes are compared, and ours passes the call on with its argument.
            if let Err(why) = unsafe { xiaohu_native_loader::call_site(base + call.at, &bytes(call), ours) } {
                super::parts::GAP_AWAKE.is_not(&format!("+{:#x}: {why}", call.at));
                ok = false;
                break;
            }
        }
        if ok {
            super::parts::GAP_AWAKE.is_there("its workers stay awake while the gap's graph runs");
        }
        return;
    }
    let calls: [(&Call, usize); 7] = [
        (&COMES, comes as *const () as usize),
        (&HEARS, hears as *const () as usize),
        (&BEGINS, begins as *const () as usize),
        (&IS_DONE, is_done as *const () as usize),
        (&GIVES, gives as *const () as usize),
        (&TAKES, takes as *const () as usize),
        (&IS_IDLE, is_idle as *const () as usize),
    ];
    for (call, ours) in calls {
        // SAFETY: by contract; the bytes are compared, and ours passes the call on with its argument.
        if let Err(why) = unsafe { xiaohu_native_loader::call_site(base + call.at, &bytes(call), ours) } {
            // (Without one of them no frame has its whole way. Those that are in place do no harm.)
            tracing::warn!("the engine: the log cannot say what lies between two frames' recording jobs, +{:#x}: {why}", call.at);
            if awake {
                super::parts::GAP_AWAKE.is_not(&format!("+{:#x}: {why}", call.at));
            }
            return;
        }
    }
    if awake {
        super::parts::GAP_AWAKE.is_there("its workers stay awake while the gap's graph runs");
    }
    for (f, ours, engines, what) in [
        (&JOB_BEGINS, job_begins as *const () as usize, &BEFORE_JOB, "what it calls before a job"),
        (&JOB_ENDS, job_ends as *const () as usize, &BEHIND_JOB, "what it calls behind a job"),
        (&WAIT, waits as *const () as usize, &WAITS, "its wait for an event"),
    ] {
        // SAFETY: by contract; the bytes are compared, and ours passes the call on with its arguments.
        if let Err(why) = unsafe { super::before(base, f, ours, engines, what) } {
            tracing::warn!("{why}: the log says less of what lies between two frames");
        }
    }
    now();
    ON.store(true, Release);
    tracing::info!("the engine: the log says what lies between a frame's last recording job and the next one's first ({SWITCH}=1)");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame that passes a station every 100 microseconds.
    fn passed() -> [u64; STATIONS] {
        std::array::from_fn(|n| 1_000_000 + n as u64 * 100_000)
    }

    #[test]
    fn the_steps_are_the_whole_way() {
        let way = Way::of(&passed(), 1_000_000, 600_000, 100_000).unwrap();
        assert_eq!((way.steps, way.whole()), ([100_000; STEPS.len()], 1_800_000));
        // (It had come long before the other one was idle.)
        assert_eq!((way.waited, way.late), (600_000, 0));
        assert_eq!((way.draws, way.ticks), (1_500_000, 600_000), "from the list until idle, and from the tick's beginning until it came");
        assert_eq!(Way::of(&passed(), 1_650_000, 1_250_000, 100_000).map(|w| (w.waited, w.late, w.ticks)), Some((0, 50_000, 1_250_000)));
    }

    /// Until 31 Dec 2026 the frame's end stood behind its last phase here, and its beginning before the first one. No frame ever goes that way: the engine begins and
    /// ends a frame in the functions of these two phases. So every frame was left out, and the log had not a line.
    #[test]
    fn a_frame_begins_in_its_first_phase_and_ends_in_its_last() {
        let goes = [
            At::Recorded,
            At::LastPhase,
            At::Books,
            At::BooksDone,
            At::Ended,
            At::LastPhaseOver,
            At::Idle,
            At::Heard,
            At::Turns,
            At::Turned,
            At::Graph,
            At::GraphDone,
            At::Given,
            At::Taken,
            At::FirstPhase,
            At::Posting,
            At::Posted,
            At::FirstPhaseOver,
            At::Queued,
        ];
        let mut passed = [0; STATIONS];
        for (n, at) in goes.into_iter().enumerate() {
            passed[at as usize] = 1_000_000 + n as u64 * 100_000;
        }
        assert_eq!((lacks(&passed), Way::of(&passed, 1, 1, 1).is_some()), (None, true));
        for (one, other) in [(At::Books, At::LastPhaseOver), (At::FirstPhase, At::Posting)] {
            let mut turned = passed;
            turned.swap(one as usize, other as usize);
            assert!(Way::of(&turned, 1, 1, 1).is_none(), "{one:?} and {other:?}");
        }
        // And each step has the name of what begins there.
        let names = [At::LastPhase, At::Books, At::BooksDone, At::Turns, At::Graph, At::FirstPhase, At::Posting, At::Posted].map(|at| STEPS[at as usize]);
        assert_eq!(
            names,
            [
                "the last phase until the frame's end",
                "our books",
                "the engine's end of the frame",
                "the heaps' turn",
                "the graph",
                "the frame's beginning",
                "ours in it",
                "the rest of the first phase"
            ]
        );
    }

    #[test]
    fn a_frame_without_its_whole_way_is_left_out() {
        for station in 0..STATIONS {
            let mut one_less = passed();
            one_less[station] = 0;
            assert!(Way::of(&one_less, 1, 1, 1).is_none(), "{station}");
        }
        let mut turned = passed();
        turned.swap(At::Idle as usize, At::Heard as usize);
        assert!(Way::of(&turned, 1, 1, 1).is_none(), "one before the other");
        let mut world = passed();
        world[STATIONS - 1] += 2_000_000_000;
        assert!(Way::of(&world, 1, 1, 1).is_none() && Way::of(&passed(), 0, 1, 1).is_none());
        let mut all = Totals::NONE;
        assert!(all.lines(|_, n| n.to_string(), [0; 2]).is_empty(), "nothing to say");
        all.frame(None, Vec::new());
        assert_eq!(
            all.lines(|_, n| n.to_string(), [0; 2]),
            ["the gap: none of 1 frames had its whole way; no tick came to the hand-over, or a second lay between; the tick took 0.00 ms until the hand-over, 99 of 100 within 0.00"]
        );
        // What was lacking is said, the most frequent first, and how long the tick took.
        assert_eq!((lacks(&passed()), lacks(&turned)), (None, Some((At::Heard as usize, true))));
        let mut one_less = passed();
        one_less[At::Recorded as usize] = 0;
        assert_eq!(lacks(&one_less), Some((0, false)));
        all.lacks[0][0] = 1;
        all.lacks[At::Heard as usize][1] = 3;
        all.jobs[1].once(12_000_000, Vec::new());
        assert_eq!(
            all.lines(|_, n| n.to_string(), [0; 2]),
            ["the gap: none of 1 frames had its whole way; the end of \"until the engine's thread goes on\" was passed too early in 3, the end of \"the last recording job\" was not \
              passed in 1; the tick took 12.00 ms until the hand-over, 99 of 100 within 12.00"]
        );
    }

    fn run(number: usize, began: u32, ended: u32) -> Run {
        Run { number, began: began * 1_000, ended: ended * 1_000 }
    }

    #[test]
    fn the_chain_holds_what_the_graph_took_so_long_for() {
        // 4 waits for 2, which waits for 0. The others lie beside them.
        let runs = [run(0, 0, 300), run(1, 0, 900), run(2, 310, 1_000), run(3, 1_010, 1_200), run(4, 1_020, 2_000)];
        assert_eq!(chain(&runs).iter().map(|r| r.number).collect::<Vec<_>>(), [0, 2, 4]);
        assert!(chain(&[]).is_empty());
        // (One that took no time does not go round and round.)
        assert_eq!(chain(&[run(5, 7, 7), run(6, 7, 7)]).len(), 1);
    }

    #[test]
    fn a_graph_has_what_ran_in_its_time() {
        static GRAPH: Graph = Graph::new(0);
        for (n, (began, ended)) in [(500, 600), (1_000, 1_400), (1_200, 0), (1_300, 2_100), (2_500, 2_600)].into_iter().enumerate() {
            GRAPH.jobs[n].began.store(began, Relaxed);
            GRAPH.jobs[n].ended.store(ended, Relaxed);
        }
        // The first is of the time before, the third has not ended, the last is of the time behind.
        assert_eq!(GRAPH.ran(1_000, 2_000), [Run { number: 1, began: 0, ended: 400 }, Run { number: 3, began: 300, ended: 1_100 }]);
    }

    #[test]
    fn the_lines_have_the_steps_the_jobs_and_the_chain() {
        let mut all = Totals::NONE;
        let way = Way::of(&passed(), 1_000_000, 600_000, 100_000);
        all.frame(way, vec![run(0, 0, 30), run(7, 40, 90)]);
        all.frame(way, vec![run(0, 0, 50), run(7, 60, 90)]);
        all.books.push(("the textures", 400_000, 300_000));
        all.stands.extend([([0x111, 0, 0], [2, 200_000, 600_000]), ([0x509_8988, 0x6c_539a, 0], [2, 24_000_000, 4_000_000])]);
        let lines = all.lines(|graph, n| format!("{graph}#{n}"), [4, 160_000]);
        assert!(
            lines[0].starts_with(
                "the gap: 2 frames, 0 left out; 1.80 ms from a frame's last recording job to the next one's first, 99 of 100 within 1.80: taking the last lists 0.10 (0.10), "
            ),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].ends_with(
                "; before it the thread that draws was 1.50 (1.50) on its way and the tick 0.60 (0.60), which had waited 0.60 (0.60) when the other one was idle, or came 0.00 (0.00) \
                 later; 2.0 workers were woken while the graph ran and up 40.0 us after the call"
            ),
            "{}",
            lines[0]
        );
        assert_eq!(lines[1], "the gap, our books, each a frame and at most: the textures 0.200 (0.30)");
        assert_eq!(lines[2], "the gap, its graph: 2 jobs, 0.08 ms a frame together; the longest: 0#0 0.04 from 0.00, 0#7 0.04 from 0.05");
        assert_eq!(
            lines[3],
            "the gap, its graph, what held it when it took longest: 0.10 ms, 0.08 of them in 2 jobs one behind the other, the rest between two: 0#0 0.00 to 0.03, 0#7 0.04 to 0.09"
        );
        assert!(lines[4].starts_with("the gap, its graph, what held it the last time: 0.10 ms, 0.08 of them"), "{}", lines[4]);
        assert_eq!(
            lines[5],
            "the gap, its graph, who held it in 1 frames: 0#7 in 100 %, 0.05 ms each, alone 0.05; 0#0 in 100 %, 0.03 ms each, alone 0.03; for 0.02 ms a frame none of them ran"
        );
        assert_eq!(lines[6], "the tick, where its thread stood, 12.10 ms a frame: +0x5098988 < +0x6c539a 12.00 from 2.00 (1.0 times), +0x111 0.10 from 0.30 (1.0 times)");
        assert_eq!(lines.len(), 7, "nothing of the tick's graph: none of its jobs ran");
    }

    #[test]
    fn what_runs_alone_is_what_the_others_wait_for() {
        // 0 is alone from 200 to 300; then 1 beside it, alone from 700 on; nobody from 800 to 850, and none behind 2, which was alone all the time. 3 took no time.
        let runs = [run(0, 0, 700), run(5, 0, 200), run(1, 300, 800), run(2, 850, 900), run(3, 860, 860)];
        assert_eq!(alone(1_000_000, &runs), (vec![100_000, 0, 100_000, 50_000, 0], 150_000));
        assert_eq!(alone(7, &[]), (Vec::new(), 7));
    }

    #[test]
    fn a_part_that_does_nothing_is_seen() {
        let (before, mut now) = ([[10; 2]; DID.len()], [[10; 2]; DID.len()]);
        assert!(did_line(&before, &now, 300).is_none(), "nobody was there");
        now[Did::Targets as usize] = [10 + 600, 10 + 24];
        now[Did::World as usize] = [10 + 300, 10];
        assert_eq!(
            did_line(&before, &now, 300).unwrap(),
            "less work, a frame: RECORDER_V2: targets as they were 0 of 2 (4 %); WORLD_JOBS: jobs for the things of the world spared 0 of 1 (0 %)"
        );
    }

    #[test]
    fn who_holds_a_graph_is_told_by_how_often() {
        let mut jobs = Jobs::NONE;
        assert!(jobs.held("a graph", &|n| n.to_string()).is_none());
        // Every third counts, here the first and the fourth. 1 holds both; in the fourth 2 stands behind it; 9 is in no row, but alone between the two.
        for n in 0..6 {
            if n < 3 {
                jobs.once(440_000, vec![run(1, 0, 400), run(9, 0, 360)]);
            } else {
                jobs.once(800_000, vec![run(1, 0, 200), run(9, 0, 700), run(2, 300, 800)]);
            }
        }
        assert_eq!(jobs.kept.len(), 2);
        assert_eq!(
            jobs.held("a graph", &|n| n.to_string()).unwrap(),
            "a graph, who held it in 2 frames: 1 in 100 %, 0.30 ms each, alone 0.02; 2 in 50 %, 0.50 ms each, alone 0.05; 9 in 0 %, 0.00 ms each, alone 0.05; \
             for 0.02 ms a frame none of them ran"
        );
    }

    #[test]
    fn ninety_nine_of_a_hundred_stay_under_it() {
        let (mean, most) = of_hundred((1..=100).map(|n| n * 1_000_000).collect());
        assert!((mean - 50.5).abs() < 1e-9 && (most - 99.0).abs() < 1e-9, "{mean} {most}");
        assert_eq!((of_hundred(Vec::new()), of_hundred(vec![2_000_000])), ((0.0, 0.0), (2.0, 2.0)));
    }

    /// The calls as they stand in the program.
    #[test]
    fn the_calls_are_the_engines() {
        for (call, is) in [
            (&COMES, [0xE8, 0xF9, 0xCF, 0xBB, 0x01]),
            (&HEARS, [0xE8, 0x7B, 0xF7, 0xFF, 0xFF]),
            (&BEGINS, [0xE8, 0xF8, 0x38, 0x00, 0x03]),
            (&IS_DONE, [0xE8, 0xC8, 0x15, 0x30, 0x01]),
            (&GIVES, [0xE8, 0x7A, 0xA6, 0x77, 0xFC]),
            (&TAKES, [0xE8, 0x04, 0xE2, 0x3E, 0xFF]),
            (&IS_IDLE, [0xE8, 0x94, 0xF3, 0xB9, 0xFF]),
        ] {
            assert_eq!(bytes(call), is, "+{:#x}", call.at);
        }
    }
}
