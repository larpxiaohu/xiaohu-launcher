//! The engine's workers look a moment longer for the next job before they go to sleep.
//!
//! The engine cuts the work of a frame into thousands of small jobs (5,500 in the city, of 20 microseconds each), which the thirteen workers of its
//! two pools take out of queues. A worker that finds none goes to sleep at once, at an event of the system's, and whoever has a job for a pool wakes
//! as many as its jobs can keep busy, less those that are awake. On the console sleeping and waking are cheap. On a PC both together cost as much as
//! such a job or more, and half of it is paid by the thread that has the job, which is often the one a frame waits for.
//!
//! So a worker looks on for a moment ([`Look`]) before it sleeps. It counts as awake meanwhile, so nobody wakes another one for what it will find.
//! What follows is the engine's own again: it says that it sleeps, looks once more, and sleeps. How it sleeps and is woken may be ours too ([`super::bedside`]).
//!
//! `XIAOHU_NATIVE_PC_LOOK_RESTS=1` (off until it is measured): between two looks a worker rests at the queue it takes from first ([`Rest`]), until somebody
//! puts something in or [`REST_US`] are over, where it else says `pause` again and again. A thread that rests leaves the whole core to the other one on it,
//! which on a full processor is one that records. Only where the processor knows such a rest: AMD's since the first Ryzen, Intel's since the twelfth generation.
//!
//! `XIAOHU_NATIVE_PC_JOB_LOOK=<microseconds>[x<workers>]` says for how long, and how many of them at the same time; `0` leaves it as the engine has it. Several
//! of these with commas between them take turns of [`TURN`] each, so that one run tells them apart. The log says what each of them did.
//!
//! Looking is the processor's time too: 7 to 14 ms of all threads together in a frame. With thirteen fast processors and more that is time nobody else wants.
//! With twelve or fewer the threads that record, the driver's and the world's loader do: there the workers sleep at once by themselves ([`SLEEP_AT_ONCE`],
//! `XIAOHU_NATIVE_PC_JOB_SLEEP_SMALL=0` keeps them looking on for 30 us). `XIAOHU_NATIVE_PC_FEW_LOOK=1` ([`super::parts`]) has fewer of them look on, and not
//! as long, by how many fast processors the game has ([`fewer`]), for measuring against sleeping at once. And with more than twelve the processors can be
//! full as well: `XIAOHU_NATIVE_PC_LOOK_FREE=1` (off until it is measured) has the workers sleep at once for as long as they are ([`look_free`]).
use std::arch::x86_64::{_mm_pause, _rdtsc};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::bedside;
use super::own_core::Rest;
use super::parts::{FEW_AWAKE, FEW_LOOK, GAP_AWAKE, GPU_BOUND_REST, LOOK_FREE, LOOK_RESTS, WAKES, WORKERS_YIELD_RECORD};

mod few_awake;
mod look_free;

/// Above twelve processors, lets workers sleep at once while the card holds ticks back (`XIAOHU_NATIVE_PC_GPU_BOUND_REST=1`, off by itself).
mod gpu_bound_rest {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

    use super::GPU_BOUND_REST;

    /// Pre-tick GPU-wait slack (ms) at or above which workers stop spinning.
    const REST_FROM_MS: f32 = 4.5;
    /// Slack (ms) below which workers immediately resume normal spinning (`2.5 ms` hysteresis absorbs the `~1.0-1.5 ms` tick-time delta).
    const REST_UNDER_MS: f32 = 2.0;
    /// Sentinel for `SAID[2]` when no Reflex hold reading is active (`None`).
    const NO_HOLD: u32 = u32::MAX;

    static RESTING: AtomicBool = AtomicBool::new(false);
    /// Frames rested, total frames seen, and last observed hold in tenths of a millisecond (or [`NO_HOLD`]).
    static SAID: [AtomicU32; 3] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(NO_HOLD)];

    #[inline]
    pub(super) fn resting() -> bool {
        RESTING.load(Relaxed) && GPU_BOUND_REST.works()
    }

    pub(super) fn should_rest(was: bool, hold_ms: Option<f32>) -> bool {
        let Some(hold) = hold_ms.filter(|h| h.is_finite()) else { return false };
        if was { hold >= REST_UNDER_MS } else { hold >= REST_FROM_MS }
    }

    pub(super) fn frame() {
        if !GPU_BOUND_REST.is_in_place() {
            return;
        }
        let hold = crate::render::reflex::holds();
        let rest = should_rest(RESTING.load(Relaxed), hold);
        RESTING.store(rest, Relaxed);
        SAID[0].fetch_add(u32::from(rest), Relaxed);
        SAID[1].fetch_add(1, Relaxed);
        let tenths = hold.filter(|h| h.is_finite() && *h >= 0.0).map_or(NO_HOLD, |h| (h * 10.0).round() as u32);
        SAID[2].store(tenths, Relaxed);
    }

    pub(super) fn line() -> Option<String> {
        GPU_BOUND_REST.is_in_place().then(|| {
            let [rested, all] = [0, 1].map(|n| SAID[n].swap(0, Relaxed));
            let last = SAID[2].load(Relaxed);
            let hold = if last == NO_HOLD { "none".to_string() } else { format!("{:.1} ms", f64::from(last) / 10.0) };
            format!(
                "gpu bound rest: in {rested} of the last {all} frames the card held ticks (>= {REST_FROM_MS:.1} ms, or >= {REST_UNDER_MS:.1} since) \
                 and workers slept at once; last hold {hold}"
            )
        })
    }

    pub(super) fn install(said: bool, look_on: bool) {
        if !GPU_BOUND_REST.wanted() {
            return;
        }
        if said {
            return GPU_BOUND_REST.is_not("XIAOHU_NATIVE_PC_JOB_LOOK says how they look on");
        }
        if !look_on {
            return GPU_BOUND_REST.is_not("its workers sleep at once as it is");
        }
        GPU_BOUND_REST.is_there("its workers sleep at once while the card holds ticks back");
    }
}

/// A call in the engine's code, and the function it is to.
struct Call {
    at: usize,
    is: [u8; 5],
    to: usize,
}

/// A worker asks its pool for a job.
const ASKS: Call = Call { at: 0x0221_C25C, is: [0xE8, 0x8F, 0x17, 0xB8, 0x02], to: 0x04D9_D9F0 };
/// It sleeps at its event.
const SLEEPS: Call = Call { at: 0x0221_C3BD, is: [0xE8, 0x0E, 0xC1, 0xF5, 0xFD], to: 0x0017_84D0 };
/// A pool wakes one of its workers.
const WOKEN_AT: Call = Call { at: 0x04DA_42B1, is: [0xE8, 0x7A, 0x16, 0x26, 0xFB], to: 0x0000_5930 };

/// The two pools that have more than one worker. They stand one behind the other, and each takes from the other when it has nothing itself.
const POOLS: usize = 0x071B_FD00;

/// The engine's functions behind those calls.
static TAKE: AtomicUsize = AtomicUsize::new(0);
static SLEEP: AtomicUsize = AtomicUsize::new(0);
static WAKE: AtomicUsize = AtomicUsize::new(0);

type Take = unsafe extern "system" fn(*const Pool) -> usize;

/// A pool of the engine's workers.
#[repr(C)]
struct Pool {
    /// Its workers' records.
    workers: usize,
    queues: *const Queue,
    _number: u32,
    count: u32,
    /// The last queue's number, which is also the one it takes from first.
    last: i32,
    /// What is not done yet, in sixteenths of what keeps a worker busy.
    _left: AtomicU32,
    /// Nought when the engine ends.
    runs: AtomicU32,
    _4: u32,
    /// Whose workers it wakes, too, when there is more than its own can do.
    _helped_by: *const Pool,
    /// Where its workers look when it has nothing.
    second: *const Pool,
    _8: usize,
}
const _: () = assert!(size_of::<Pool>() == 0x40);

/// One of its queues, a ring of 2,048 places.
#[repr(C)]
struct Queue {
    put: AtomicU32,
    taken: AtomicU32,
    _places: [AtomicU32; 0x1800],
}
const _: () = assert!(size_of::<Queue>() == 0x6008);

impl Pool {
    fn queues(&self) -> &[Queue] {
        if self.queues.is_null() || self.last < 0 {
            return &[];
        }
        // SAFETY: the engine makes them with the pool, and they stay.
        unsafe { std::slice::from_raw_parts(self.queues, self.last as usize + 1) }
    }

    /// (Only a look: the lines are everybody's until somebody puts something in.)
    fn has_some(&self) -> bool {
        self.queues().iter().any(|q| q.put.load(Relaxed) != q.taken.load(Relaxed))
    }

    /// Snapshot of this pool's queue heads to tell whether any job arrived or was taken.
    fn quiet_position(&self) -> u64 {
        let mut sum = 0u64;
        for q in self.queues() {
            sum = sum.wrapping_add(u64::from(q.put.load(Relaxed))).wrapping_add(u64::from(q.taken.load(Relaxed)) << 32);
        }
        sum
    }
}

/// How long a worker looks on, and how many may at the same time.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    micros: u32,
    at_once: u32,
}

const USUAL: Look = Look { micros: 30, at_once: ALL };
/// As the engine has it: a worker that finds no job sleeps at once.
const SLEEP_AT_ONCE: Look = Look { micros: 0, at_once: ALL };
/// While the 112-job serial gap graph runs (`GAP_AWAKE`), recording threads stand idle, so workers stay awake longer to skip kernel wake-ups.
/// With twelve processors or fewer, at most half the processors look on at once (at least one) so spinning workers do not starve the running graph job,
/// the engine's main thread, sound, or the driver on 4 to 8 threads.
const GAP_AWAKE_US: u32 = 250;

const fn gap_awake_look(processors: usize) -> Look {
    let at_once = if processors > FEW {
        ALL
    } else if processors >= 2 {
        (processors / 2) as u32
    } else {
        1
    };
    Look { micros: GAP_AWAKE_US, at_once }
}

/// Whether [`next`] was installed by [`install`] (false when `XIAOHU_NATIVE_PC_JOB_WAKE_GRADED=1` replaced it).
pub(super) fn has_next() -> bool {
    TAKE.load(Relaxed) != 0
}
const ALL: u32 = 64;
/// So many processors or fewer: workers sleep at once by themselves. (All of them count, not the fast ones alone: beside slow cores those have room for who looks on.)
const FEW: usize = xiaohu_native_core::few::TWELVE;
const SLEEP_SMALL: &str = "XIAOHU_NATIVE_PC_JOB_SLEEP_SMALL";
static SLEEPS_BY_FEW: AtomicBool = AtomicBool::new(false);

/// Whether workers sleep at once only because this process has twelve usable processors or fewer (not on Wine).
pub(super) fn sleeps_at_once_by_few() -> bool {
    SLEEPS_BY_FEW.load(Relaxed)
}

/// Whether workers sleep at once where the game has twelve processors or fewer
/// (`XIAOHU_NATIVE_PC_JOB_SLEEP_SMALL=0` keeps them looking on for 30 us, as with more). Not on Wine by itself: nobody has measured there what waking costs.
fn sleep_on_few_threads() -> bool {
    if std::env::var_os(SLEEP_SMALL).is_some() { xiaohu_native_core::switch::on(SLEEP_SMALL) } else { !xiaohu_native_core::few::on_wine() }
}

/// What the workers do without `XIAOHU_NATIVE_PC_JOB_LOOK`, by how many processors the game has.
fn default_look(processors: usize, sleep_small: bool) -> Look {
    if sleep_small && processors <= FEW { SLEEP_AT_ONCE } else { USUAL }
}

#[cfg(test)]
pub(super) fn sleeps_at_once_for(processors: usize, sleep_small: bool) -> bool {
    default_look(processors, sleep_small) == SLEEP_AT_ONCE
}
/// Short quiet stretch before extra workers sleep and leave one tail looker per pool (`XIAOHU_NATIVE_PC_JOB_TAIL=1`).
const SHORT_US: u32 = 15;
/// A rest between two looks is no longer than this: so much later at the most a job in another queue than the first is seen.
const REST_US: u64 = 2;

/// How a worker rests between two looks; none where it does not.
fn rests() -> Option<Rest> {
    static REST: OnceLock<Option<Rest>> = OnceLock::new();
    let there = *REST.get_or_init(|| {
        if !LOOK_RESTS.wanted() {
            return None;
        }
        let rest = Rest::of_this_processor();
        if rest == Rest::Pause {
            LOOK_RESTS.is_not("this processor has no rest that a write ends");
            return None;
        }
        LOOK_RESTS.is_there("its workers rest between two looks for a job");
        Some(rest)
    });
    there.filter(|_| LOOK_RESTS.works())
}

/// Where the game has so many fast processors: one worker for each two cores looks on, for less than such a job takes. (How many and how long is reckoned,
/// not measured: `XIAOHU_NATIVE_PC_JOB_LOOK=30,15x3,10x2,10x1` measures it.)
///
/// It goes by processors and not by cores on purpose. With two threads on a core both come to the same: 3 on six cores, 2 on four. With one thread on each a
/// worker that looks has a core for itself, and one for each two cores would take half of the PC: there it is one on six and two on eight.
fn fewer(fast: usize) -> Look {
    Look { micros: 15, at_once: (fast as u32 / 4).max(1) }
}

/// So many of them can take turns, and each has so long.
const MOST: usize = 4;
const TURN: Duration = Duration::from_secs(10);
/// Until the world is drawn, what is counted goes here.
const LOADING: usize = MOST;

/// As written in the variable.
fn looks(text: &str) -> Option<Vec<Look>> {
    let one = |text: &str| {
        let (micros, at_once) = text.trim().split_once('x').map_or((text.trim(), None), |(m, n)| (m, Some(n)));
        Some(Look { micros: micros.parse().ok().filter(|&m| m <= 1000)?, at_once: at_once.map_or(Some(ALL), |n| n.parse().ok())? })
    };
    text.split(',').map(one).collect::<Option<Vec<_>>>().filter(|all| all.len() <= MOST)
}

/// What a thread counts of its own.
#[derive(Clone, Copy)]
enum What {
    /// Jobs found while looking on, looks that found none, and how long both took (in ticks of the processor's clock, as all times here).
    Found,
    Nothing,
    Looked,
    /// Times asleep, and how long it took from the call that ended it until the worker was there.
    Slept,
    Late,
    /// Workers woken, and how long that held the caller up.
    Woke,
    Waking,
    /// Calls for workers that [`few_awake`] held to fewer.
    Held,
}
const WHATS: usize = What::Held as usize + 1;

/// Every thread has one of these, by turn: a count they shared would cost them more than what it counts.
#[repr(align(128))]
#[derive(Default)]
struct Counts([[AtomicU64; WHATS]; MOST + 1]);

static COUNTS: Mutex<Vec<&'static Counts>> = Mutex::new(Vec::new());
thread_local! {
    static MINE: &'static Counts = {
        let mine: &'static Counts = Box::leak(Box::default());
        COUNTS.lock().unwrap_or_else(PoisonError::into_inner).push(mine);
        mine
    };
}

impl Counts {
    /// (Nobody else writes here.)
    fn add(&self, turn: usize, what: What, n: u64) {
        let count = &self.0[turn][what as usize];
        count.store(count.load(Relaxed) + n, Relaxed);
    }
}

/// How long the frames of a turn took: how many there were for each tenth of a millisecond.
struct Frames {
    took: [AtomicU32; 2048],
    micros: AtomicU64,
    jobs: AtomicU64,
}

impl Frames {
    const fn new() -> Frames {
        Frames { took: [const { AtomicU32::new(0) }; 2048], micros: AtomicU64::new(0), jobs: AtomicU64::new(0) }
    }

    fn one(&self, took: Duration) {
        let micros = took.as_micros() as u64;
        self.took[(micros / 100).min(2047) as usize].fetch_add(1, Relaxed);
        self.micros.fetch_add(micros, Relaxed);
    }

    fn count(&self) -> u64 {
        self.took.iter().map(|n| u64::from(n.load(Relaxed))).sum()
    }

    /// So many of a thousand frames took no longer (milliseconds).
    fn no_longer(&self, of_thousand: u64) -> f32 {
        let wanted = (self.count() * of_thousand).div_ceil(1000);
        let mut seen = 0;
        let at = self.took.iter().position(|n| {
            seen += u64::from(n.load(Relaxed));
            seen >= wanted
        });
        at.map_or(0.0, |at| at as f32 / 10.0)
    }
}

static FRAMES: [Frames; MOST + 1] = [const { Frames::new() }; MOST + 1];

struct State {
    looks: Vec<Look>,
    /// The second of the two is for as long as [`FEW_LOOK`] works.
    by_part: bool,
    /// Of the processor's clock, in a microsecond.
    ticks: u64,
    base: usize,
    /// Whose turn it is.
    now: AtomicUsize,
    /// Since when, and what had been taken out of each queue then.
    since: Mutex<(Instant, Vec<u32>)>,
    /// How many look on just now.
    looking: Alone,
    /// After [`SHORT_US`] without queue activity, at most one worker per pool keeps looking (`XIAOHU_NATIVE_PC_JOB_TAIL=1`).
    tail_only: bool,
    /// One active tail-looker slot per pool.
    tails: [Alone; 2],
    /// Look window and concurrency cap used while the gap graph runs (`GAP_AWAKE`).
    gap_look: Look,
}

/// (On a line of its own: all of the workers write it.)
#[repr(align(128))]
struct Alone(AtomicU32);

static STATE: OnceLock<State> = OnceLock::new();

fn ticks() -> u64 {
    // SAFETY: every processor of this kind has it.
    unsafe { _rdtsc() }
}

impl State {
    fn new(base: usize, looks: Vec<Look>) -> State {
        let (at, from) = (Instant::now(), ticks());
        while at.elapsed() < Duration::from_millis(2) {
            std::hint::spin_loop();
        }
        let ticks = (ticks() - from) as f64 / (at.elapsed().as_secs_f64() * 1e6);
        State {
            looks,
            by_part: false,
            ticks: ticks.max(1.0) as u64,
            base,
            now: AtomicUsize::new(LOADING),
            since: Mutex::new((at, Vec::new())),
            looking: Alone(AtomicU32::new(0)),
            tail_only: false,
            tails: [Alone(AtomicU32::new(0)), Alone(AtomicU32::new(0))],
            gap_look: gap_awake_look(xiaohu_native_core::few::counted()),
        }
    }

    fn look(&self, turn: usize) -> Look {
        self.looks[if turn == LOADING { 0 } else { turn }]
    }

    /// What has been taken out of each queue of the two pools so far.
    fn taken(&self) -> Vec<u32> {
        if self.base == 0 {
            return Vec::new();
        }
        // SAFETY: the engine's own two pools (all noughts until it makes them).
        let pools = unsafe { std::slice::from_raw_parts((self.base + POOLS) as *const Pool, 2) };
        pools.iter().flat_map(|p| p.queues()).map(|q| q.taken.load(Relaxed)).collect()
    }

    /// Puts the jobs since the last time down to the turn that is on.
    fn settle(&self, since: &mut (Instant, Vec<u32>)) {
        let now = self.taken();
        if now.len() == since.1.len() {
            let jobs: u64 = now.iter().zip(&since.1).map(|(now, then)| u64::from(now.wrapping_sub(*then))).sum();
            FRAMES[self.now.load(Relaxed)].jobs.fetch_add(jobs, Relaxed);
        }
        since.1 = now;
    }

    /// A frame of the world's was shown.
    fn frame(&self, took: Duration) {
        let turn = self.now.load(Relaxed);
        if turn != LOADING {
            FRAMES[turn].one(took);
            if self.looks.len() == 1 {
                return;
            }
        }
        if self.by_part {
            return self.goes_by(turn, FEW_LOOK.works());
        }
        let mut since = self.since.lock().unwrap_or_else(PoisonError::into_inner);
        if turn == LOADING || since.0.elapsed() >= TURN {
            self.settle(&mut since);
            since.0 = Instant::now();
            self.now.store(if turn == LOADING { 0 } else { (turn + 1) % self.looks.len() }, Relaxed);
        }
    }

    /// From the turn that is on to the one with fewer that look, or without.
    fn goes_by(&self, turn: usize, few: bool) {
        let next = usize::from(few);
        if next != turn {
            let mut since = self.since.lock().unwrap_or_else(PoisonError::into_inner);
            self.settle(&mut since);
            since.0 = Instant::now();
            self.now.store(next, Relaxed);
        }
    }

    fn line(&self, turn: usize, counts: &[&'static Counts]) -> Option<String> {
        let (look, f) = (self.look(turn), &FRAMES[turn]);
        let frames = f.count().max(u64::from(turn == LOADING));
        let of = |what: What| counts.iter().map(|c| c.0[turn][what as usize].load(Relaxed)).sum::<u64>();
        let each = |n: u64| n as f64 / frames as f64;
        let micros = |all: u64, n: u64| all as f64 / self.ticks as f64 / n.max(1) as f64;
        (frames > 0 && of(What::Slept) + of(What::Found) > 0).then(|| {
            format!(
                "jobs: {} look on for {} us: {}each with {:.0} jobs; {:.0} found so, {:.0} looks for nothing, {:.2} ms of looking; {:.0} times asleep, up {:.1} us after \
                 the call; {:.0} calls of {:.1} us, {:.2} ms",
                if look.at_once >= ALL { "all".to_string() } else { look.at_once.to_string() },
                look.micros,
                if turn == LOADING {
                    "until the world was there, all of it as one frame, ".to_string()
                } else {
                    let (half, most, nearly) = (f.no_longer(500), f.no_longer(990), f.no_longer(999));
                    format!("{frames} frames of {:.2} ms, half within {half:.1}, 99 of 100 within {most:.1}, 999 of 1000 within {nearly:.1}, ", f.micros.load(Relaxed) as f64 / 1000.0 / frames as f64)
                },
                each(f.jobs.load(Relaxed)),
                each(of(What::Found)),
                each(of(What::Nothing)),
                micros(of(What::Looked), 1000 * frames),
                each(of(What::Slept)),
                micros(of(What::Late), of(What::Slept)),
                each(of(What::Woke)),
                micros(of(What::Waking), of(What::Woke)),
                micros(of(What::Waking), 1000 * frames),
            )
        })
    }
}

/// A frame of the world's was shown, so long after the one before it.
pub(crate) fn frame(took: Duration) {
    if let Some(state) = STATE.get() {
        state.frame(took);
    }
}

/// A frame was shown, of the world's or not: the workers ask whether the processors are full ([`look_free`]) or held by the card (`gpu_bound_rest`).
pub(crate) fn any_frame() {
    look_free::frame();
    look_free::quiet_frame();
    gpu_bound_rest::frame();
}

/// What the workers did, for the log.
pub(crate) fn lines() -> Vec<String> {
    let Some(state) = STATE.get() else { return Vec::new() };
    state.settle(&mut state.since.lock().unwrap_or_else(PoisonError::into_inner));
    let mut lines: Vec<String> = {
        let counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
        (0..state.looks.len()).chain([LOADING]).filter_map(|turn| state.line(turn, &counts)).collect()
    };
    lines.extend(few_awake::line());
    lines.extend(look_free::line());
    lines.extend(look_free::quiet_line());
    lines.extend(gpu_bound_rest::line());
    // (Where the threads are: a processor of several pieces, and which of them Windows rests.)
    lines.extend(crate::system::cores::line());
    lines
}

/// What all threads counted of one kind so far, whoever's turn it was.
fn all_of(what: What) -> u64 {
    let counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    counts.iter().flat_map(|c| &c.0).map(|turn| turn[what as usize].load(Relaxed)).sum()
}

/// Look parameters while recording threads actively record a frame (`WORKERS_YIELD_RECORD`):
/// - `0` active recorders (simulation / gap): unchanged `base`;
/// - `1..=3` active recorders: cap to `<= 10 us` and `<= 2` concurrent lookers so bursty jobs keep low latency without burning cores;
/// - `>= 4` active recorders: sleep at once so the 13 `ABOVE_NORMAL` workers never steal cores or SMT siblings from parallel recording.
#[inline]
const fn record_yield_look(base: Look, active_recorders: u32) -> Look {
    if active_recorders >= 4 {
        SLEEP_AT_ONCE
    } else if active_recorders >= 1 {
        Look {
            micros: if base.micros < 10 { base.micros } else { 10 },
            at_once: if base.at_once < 2 { base.at_once } else { 2 },
        }
    } else {
        base
    }
}

/// Look parameters for a worker that found no job, combining `GAP_AWAKE`, `look_free`/`gpu_bound_rest`, and `WORKERS_YIELD_RECORD`.
#[inline]
const fn effective_look_for(base: Look, full: bool, gap_awake: bool, gap_look: Look, yield_rec: bool, active_recorders: u32) -> Look {
    if gap_awake {
        Look { micros: if base.micros > gap_look.micros { base.micros } else { gap_look.micros }, at_once: gap_look.at_once }
    } else if full {
        SLEEP_AT_ONCE
    } else if yield_rec {
        record_yield_look(base, active_recorders)
    } else {
        base
    }
}

/// Look parameters for a worker that found no job: during the gap graph with `GAP_AWAKE` active, stay awake up to `gap_look`
/// (capped by processor count so spinning workers do not starve other threads on 4 to 8 threads).
#[cfg(test)]
#[inline]
const fn effective_look(base: Look, full: bool, gap_awake: bool, gap_look: Look) -> Look {
    effective_look_for(base, full, gap_awake, gap_look, false, 0)
}

/// In place of the engine's function where a worker asks its own pool.
unsafe extern "system" fn next(pool: *const Pool) -> usize {
    // SAFETY: the function this stands in for, and the pool it was called with.
    let (take, pool) = unsafe { (std::mem::transmute::<usize, Take>(TAKE.load(Relaxed)), &*pool) };
    // SAFETY: as above.
    let job = unsafe { take(pool) };
    match STATE.get() {
        // (A pool with one worker has work now and then: that one sleeps. So do all while the processors are full, unless the gap graph runs with `GAP_AWAKE`.)
        Some(state) if job == 0 && pool.count > 1 => {
            let gap_awake = GAP_AWAKE.is_in_place() && super::gap::runs_now() && GAP_AWAKE.works();
            let turn = state.now.load(Relaxed);
            let base = state.look(turn);
            let full = look_free::full() || look_free::quiet_now() || gpu_bound_rest::resting();
            let yield_rec = WORKERS_YIELD_RECORD.is_in_place() && WORKERS_YIELD_RECORD.works();
            let active_recorders = if yield_rec { super::order::recording_active() } else { 0 };
            let look = effective_look_for(base, full, gap_awake, state.gap_look, yield_rec, active_recorders);
            if look.micros > 0 {
                let normal_micros = if full { 0 } else if yield_rec { record_yield_look(base, active_recorders).micros } else { base.micros };
                // SAFETY: as above.
                MINE.with(|mine| unsafe { look_on(state, look, gap_awake.then_some(normal_micros), pool, take, |what, n| mine.add(turn, what, n)) })
            } else {
                0
            }
        }
        _ => job,
    }
}

/// In place of the engine's function where a worker that has said that it sleeps asks its own pool once more: it asks the one it helps, too.
unsafe extern "system" fn last_look(pool: *const Pool) -> usize {
    // SAFETY: the function this stands in for, and the pool it was called with; that one's second one is the engine's, or none.
    unsafe {
        let take = std::mem::transmute::<usize, Take>(TAKE.load(Relaxed));
        let job = take(pool);
        match (*pool).second.as_ref() {
            Some(second) if job == 0 && WAKES.works() && second.has_some() => take(second),
            _ => job,
        }
    }
}

fn tail_slot(pool: &Pool) -> usize {
    (std::ptr::from_ref(pool) as usize / size_of::<Pool>()) & 1
}

/// There was nothing in `pool`: looks there and in its second one until there is something or the time is over (nought).
///
/// # Safety
/// `take` takes a job out of a pool.
unsafe fn look_on(state: &State, look: Look, gap_until_normal: Option<u32>, pool: &Pool, take: Take, count: impl Fn(What, u64)) -> usize {
    /// Between two looks: about a tenth of a microsecond, in which the processor is the neighbour's.
    const PAUSES: u32 = 8;
    if look.micros == 0 {
        return 0;
    }
    let mut found = 0;
    // (Where all may, nobody asks how many do, and the count is a line of the processor's cache that all workers write to.)
    let counted = look.at_once < ALL;
    if !counted || state.looking.0.fetch_add(1, Relaxed) < look.at_once {
        // SAFETY: the engine's own, or none.
        let second = unsafe { pool.second.as_ref() };
        let (begun, most) = (ticks(), u64::from(look.micros) * state.ticks);
        let normal_most = gap_until_normal.map(|m| u64::from(m) * state.ticks);
        let short_ticks = u64::from(SHORT_US) * state.ticks;
        let check_tail = state.tail_only && short_ticks < most;
        let slot = tail_slot(pool);
        let mut has_tail = false;
        let mut quiet_pos = if check_tail { (pool.quiet_position(), second.map_or(0, Pool::quiet_position)) } else { (0, 0) };
        let mut quiet_since = begun;
        let rest = rests().zip(pool.queues().last());
        let gone = loop {
            // (Read before the look: what is put in behind it ends the rest at once.)
            let first = rest.map(|(rest, queue)| (rest, &queue.put, queue.put.load(Acquire)));
            for from in [Some(pool), second].into_iter().flatten() {
                if from.has_some() {
                    // SAFETY: by contract. (Somebody else may have been quicker.)
                    found = unsafe { take(from) };
                    if found != 0 {
                        break;
                    }
                }
            }
            let now = ticks();
            let gone = now.saturating_sub(begun);
            if found != 0 || gone >= most || pool.runs.load(Relaxed) == 0 || normal_most.is_some_and(|n| gone >= n && !super::gap::runs_now()) {
                break gone;
            }
            if check_tail && !has_tail {
                let now_pos = (pool.quiet_position(), second.map_or(0, Pool::quiet_position));
                if now_pos != quiet_pos {
                    quiet_pos = now_pos;
                    quiet_since = now;
                } else if now.saturating_sub(quiet_since) >= short_ticks {
                    if state.tails[slot].0.compare_exchange(0, 1, Acquire, Relaxed).is_ok() {
                        has_tail = true;
                    } else {
                        break gone;
                    }
                }
            }
            if let Some((rest, put, seen)) = first {
                rest.while_it_is(put, seen, u32::try_from(REST_US * state.ticks).unwrap_or(u32::MAX));
                continue;
            }
            for _ in 0..PAUSES {
                _mm_pause();
            }
        };
        if has_tail {
            state.tails[slot].0.store(0, Release);
        }
        count(if found != 0 { What::Found } else { What::Nothing }, 1);
        count(What::Looked, gone);
    }
    if counted {
        state.looking.0.fetch_sub(1, Relaxed);
    }
    found
}

/// When the worker at an event was last woken. (Two events in the same place: a wrong time now and then in a log.)
static WOKEN: [AtomicU64; 1024] = [const { AtomicU64::new(0) }; 1024];

fn woken(event: usize) -> &'static AtomicU64 {
    &WOKEN[(event >> 2) % WOKEN.len()]
}

fn count(all: impl IntoIterator<Item = (What, u64)>) {
    if let Some(state) = STATE.get() {
        let turn = state.now.load(Relaxed);
        MINE.with(|mine| all.into_iter().for_each(|(what, n)| mine.add(turn, what, n)));
    }
}

/// A worker is awake again, so long after it was called.
fn slept(late: u64) {
    count([(What::Slept, 1), (What::Late, late)]);
    super::gap::woken(late, STATE.get().map_or(1, |s| s.ticks));
}

/// The engine's own, and what it took.
unsafe extern "system" fn sleep(event: usize) -> u32 {
    // (Nought: it was woken.)
    let mut answer = 0;
    // SAFETY: the function this stands in for, with its argument.
    bedside::sleep(event, || answer = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> u32>(SLEEP.load(Relaxed))(event) });
    let (now, called) = (ticks(), woken(event).swap(0, Relaxed));
    slept(if called == 0 { 0 } else { now.saturating_sub(called) });
    answer
}

/// Records a wake syscall and its timestamp for [`super::warm_wakes`].
pub(super) fn note_wake(key: usize, wake: impl FnOnce()) {
    let begun = ticks();
    woken(key).store(begun, Relaxed);
    wake();
    count([(What::Woke, 1), (What::Waking, ticks().saturating_sub(begun))]);
}

/// Records a completed worker sleep and wake delay for [`super::warm_wakes`].
pub(super) fn note_slept(key: usize) {
    let (now, called) = (ticks(), woken(key).swap(0, Relaxed));
    slept(if called == 0 { 0 } else { now.saturating_sub(called) });
}

/// The engine's own, and what it took.
unsafe extern "system" fn wake(event: usize) -> i32 {
    let begun = ticks();
    woken(event).store(begun, Relaxed);
    // (Anything but nought: it went well.)
    let mut answer = 1;
    // SAFETY: the function this stands in for, with its argument.
    bedside::wake(event, || answer = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> i32>(WAKE.load(Relaxed))(event) });
    count([(What::Woke, 1), (What::Waking, ticks().saturating_sub(begun))]);
    answer
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    // SAFETY: by contract; replaces worker sleep/wake with graded queue-0 spin when opted in.
    if unsafe { super::job_wake_graded::install(base)? } {
        let _ = STATE.set(State::new(base, vec![SLEEP_AT_ONCE]));
        if FEW_LOOK.wanted() {
            FEW_LOOK.is_not("XIAOHU_NATIVE_PC_JOB_WAKE_GRADED is active");
        }
        if WAKES.wanted() {
            WAKES.is_not("XIAOHU_NATIVE_PC_JOB_WAKE_GRADED is active");
        }
        if LOOK_RESTS.wanted() {
            LOOK_RESTS.is_not("XIAOHU_NATIVE_PC_JOB_WAKE_GRADED is active");
        }
        if FEW_AWAKE.wanted() {
            FEW_AWAKE.is_not("XIAOHU_NATIVE_PC_JOB_WAKE_GRADED is active");
        }
        if LOOK_FREE.wanted() {
            LOOK_FREE.is_not("XIAOHU_NATIVE_PC_JOB_WAKE_GRADED is active");
        }
        if GPU_BOUND_REST.wanted() {
            GPU_BOUND_REST.is_not("XIAOHU_NATIVE_PC_JOB_WAKE_GRADED is active");
        }
        if GAP_AWAKE.wanted() {
            GAP_AWAKE.is_not("XIAOHU_NATIVE_PC_JOB_WAKE_GRADED is active");
        }
        if WORKERS_YIELD_RECORD.wanted() {
            WORKERS_YIELD_RECORD.is_not("XIAOHU_NATIVE_PC_JOB_WAKE_GRADED is active");
        }
        let others = ["XIAOHU_NATIVE_PC_WARM_WAKES", "XIAOHU_NATIVE_PC_JOB_LOOK", "XIAOHU_NATIVE_PC_JOB_TAIL", SLEEP_SMALL];
        for other in others.into_iter().filter(|name| std::env::var_os(name).is_some()) {
            tracing::warn!("the engine: {other} does nothing beside XIAOHU_NATIVE_PC_JOB_WAKE_GRADED=1");
        }
        return Ok(());
    }
    let fast = xiaohu_native_core::processors::fast();
    let asked = std::env::var("XIAOHU_NATIVE_PC_JOB_LOOK").ok();
    let looks = asked.as_deref().and_then(looks);
    let by_part = FEW_LOOK.wanted();
    if by_part && looks.is_some() {
        FEW_LOOK.is_not("XIAOHU_NATIVE_PC_JOB_LOOK says how they look on");
    }
    let by_part = by_part && looks.is_none();
    let said = looks.is_some();
    let mut looks = looks.unwrap_or_else(|| {
        if let Some(asked) = &asked {
            tracing::warn!("the engine: XIAOHU_NATIVE_PC_JOB_LOOK={asked} says nothing: microseconds[xworkers], up to {MOST} of them");
        }
        let all = xiaohu_native_core::few::counted();
        let look = default_look(all, sleep_on_few_threads());
        if look == SLEEP_AT_ONCE {
            if std::env::var_os(SLEEP_SMALL).is_none() {
                SLEEPS_BY_FEW.store(true, Relaxed);
            }
            tracing::info!("the engine: workers sleep at once with {all} processors ({SLEEP_SMALL}=0: look on for 30 us)");
        }
        vec![look]
    });
    if by_part {
        looks.push(fewer(fast));
        FEW_LOOK.is_there("fewer of its workers look on before they sleep");
    }
    let mut tail_only = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_JOB_TAIL");
    if tail_only {
        if !looks.iter().any(|l| l.micros > SHORT_US) {
            tracing::warn!("the engine: XIAOHU_NATIVE_PC_JOB_TAIL=1 has no effect when all look times are <= {SHORT_US} us");
            tail_only = false;
        } else {
            tracing::info!("the engine: after {SHORT_US} us quiet, one worker per pool keeps looking on (XIAOHU_NATIVE_PC_JOB_TAIL=1)");
            if by_part {
                tracing::warn!("the engine: XIAOHU_NATIVE_PC_JOB_TAIL=1 is inactive while XIAOHU_NATIVE_PC_FEW_LOOK ({SHORT_US} us) is active");
            }
        }
    }
    tracing::info!("the engine: its workers look on before they sleep: {looks:?}");
    let looks_on = looks.iter().any(|look| look.micros > 0);
    look_free::install(said, looks_on);
    look_free::quiet_install(said, looks_on);
    gpu_bound_rest::install(said, looks_on);
    if WORKERS_YIELD_RECORD.wanted() {
        if said {
            WORKERS_YIELD_RECORD.is_not("XIAOHU_NATIVE_PC_JOB_LOOK says how they look on");
        } else if !looks_on {
            WORKERS_YIELD_RECORD.is_not("its workers sleep at once as it is");
        } else {
            WORKERS_YIELD_RECORD.is_there("its workers yield looking while recording threads run");
        }
    }
    let _ = STATE.set(State { by_part, tail_only, ..State::new(base, looks) });
    TAKE.store(base + ASKS.to, Release);
    // SAFETY: by contract; the bytes are compared, and ours take and give what the engine's do.
    unsafe { xiaohu_native_loader::call_site(base + ASKS.at, &ASKS.is, next as *const () as usize) }.map_err(|e| format!("the engine: its workers at +{:#x}: {e}", ASKS.at))?;
    // SAFETY: by contract; warm_wakes replaces the wake and wait sites together when opted in.
    if unsafe { super::warm_wakes::install(base)? } {
        if WAKES.wanted() {
            WAKES.is_not("XIAOHU_NATIVE_PC_WARM_WAKES is active");
        }
        if FEW_AWAKE.wanted() {
            FEW_AWAKE.is_not("XIAOHU_NATIVE_PC_WARM_WAKES is active");
        }
    } else {
        // SAFETY: by contract; the function's first bytes are the engine's own here, and the call in it that is replaced below lies behind them.
        unsafe { few_awake::install(base) };
        for (call, ours, engines) in [(&SLEEPS, sleep as *const () as usize, &SLEEP), (&WOKEN_AT, wake as *const () as usize, &WAKE)] {
            engines.store(base + call.to, Release);
            // SAFETY: by contract; the bytes are compared, and ours take and give what the engine's do.
            unsafe { xiaohu_native_loader::call_site(base + call.at, &call.is, ours) }.map_err(|e| format!("the engine: its workers at +{:#x}: {e}", call.at))?;
        }
        if WAKES.wanted() {
            // SAFETY: as above.
            match unsafe { xiaohu_native_loader::call_site(base + bedside::LOOKS_LAST.0, &bedside::LOOKS_LAST.1, last_look as *const () as usize) } {
                Ok(()) => WAKES.is_there("a worker that is not asleep yet is woken without the system"),
                Err(e) => WAKES.is_not(&e.to_string()),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_go_where_it_says() {
        for call in [ASKS, SLEEPS, WOKEN_AT] {
            let away = i32::from_le_bytes(call.is[1..].try_into().unwrap());
            assert_eq!((call.is[0], (call.at + 5).wrapping_add_signed(away as isize)), (0xE8, call.to));
        }
    }

    #[test]
    fn a_rest_between_two_looks_is_short_whether_somebody_writes_or_not() {
        let rest = Rest::of_this_processor();
        let put = AtomicU32::new(7);
        let begun = Instant::now();
        // Nobody writes: each is over by its time. Somebody has written before: it does not begin.
        (0..1_000).for_each(|_| rest.while_it_is(&put, 7, 6_000));
        (0..1_000).for_each(|_| rest.while_it_is(&put, 6, 6_000));
        // (Some 2 ms where this test has a processor; it may lose it now and then.)
        assert!(begun.elapsed() < Duration::from_secs(1), "{:?}", begun.elapsed());
        // By itself nobody rests.
        if std::env::var_os("XIAOHU_NATIVE_PC_LOOK_RESTS").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert_eq!(rests(), None);
        }
    }

    #[test]
    fn how_long_and_how_many() {
        let look = |micros, at_once| Look { micros, at_once };
        assert_eq!(looks("30"), Some(vec![look(30, ALL)]));
        assert_eq!(looks("50x4, 0,20x13"), Some(vec![look(50, 4), look(0, ALL), look(20, 13)]));
        for not in ["", "x4", "30x", "a", "30,", "1001", "1,2,3,4,5"] {
            assert_eq!(looks(not), None, "{not}");
        }
    }

    #[test]
    fn workers_sleep_at_once_with_twelve_processors_or_fewer() {
        if std::env::var_os("XIAOHU_NATIVE_PC_JOB_SLEEP_SMALL").is_none() {
            assert!(sleep_on_few_threads());
        }
        assert_eq!([1, 4, 6, 8, 12].map(|n| default_look(n, true)), [SLEEP_AT_ONCE; 5]);
        // With thirteen and more (six fast cores and eight slow ones have twenty) all is as before.
        assert_eq!([13, 14, 16, 20, 24].map(|n| default_look(n, true)), [USUAL; 5]);
        assert_eq!([1, 4, 6, 8, 12, 13, 16].map(|n| default_look(n, false)), [USUAL; 7]);
    }

    #[test]
    fn with_few_processors_few_look_on() {
        // Four, six and eight cores with two threads each; then four, six and eight with one.
        assert_eq!([8, 12, 16, 4, 6, 8].map(|fast| fewer(fast).at_once), [2, 3, 4, 1, 1, 2]);
        assert_eq!(fewer(1), Look { micros: 15, at_once: 1 });
    }

    #[test]
    fn a_part_that_turns_has_a_count_of_its_own() {
        for base in [USUAL, SLEEP_AT_ONCE] {
            let state = State { by_part: true, ..State::new(0, vec![base, fewer(12)]) };
            assert_eq!((state.now.load(Relaxed), state.look(LOADING)), (LOADING, base));
            for (few, looks) in [(true, fewer(12)), (true, fewer(12)), (false, base), (true, fewer(12))] {
                state.goes_by(state.now.load(Relaxed), few);
                assert_eq!(state.look(state.now.load(Relaxed)), looks);
            }
        }
    }

    /// Two pools as the engine has them, each the other's second.
    fn pools(counts: [u32; 2]) -> &'static [Pool; 2] {
        let queues = || -> &'static [Queue] { Vec::leak((0..7).map(|_| Queue { put: AtomicU32::new(0), taken: AtomicU32::new(0), _places: [const { AtomicU32::new(0) }; 0x1800] }).collect()) };
        let all: &'static mut [Pool; 2] = Box::leak(Box::new(counts.map(|count| Pool {
            workers: 0,
            queues: queues().as_ptr(),
            _number: 0,
            count,
            last: 6,
            _left: AtomicU32::new(0),
            runs: AtomicU32::new(1),
            _4: 0,
            _helped_by: std::ptr::null(),
            second: std::ptr::null(),
            _8: 0,
        })));
        let first = &raw const all[0];
        all[0].second = &raw const all[1];
        all[1].second = first;
        all
    }

    /// As the engine's, but a job is the number of its queue and how many there were before it.
    unsafe extern "system" fn take(pool: *const Pool) -> usize {
        for (number, q) in unsafe { &*pool }.queues().iter().enumerate().rev() {
            let one = q.taken.fetch_update(AcqRel, Acquire, |taken| (taken != q.put.load(Acquire)).then(|| taken + 1));
            if let Ok(before) = one {
                return (number + 1) * 1000 + before as usize;
            }
        }
        0
    }

    fn look_for(state: &State, look: Look, pool: &Pool) -> (usize, [u64; 3]) {
        let counted = [const { std::cell::Cell::new(0) }; 3];
        let job = unsafe { look_on(state, look, None, pool, take, |what, n| counted[what as usize].set(counted[what as usize].get() + n)) };
        (job, counted.map(|n| n.get()))
    }

    #[test]
    fn what_comes_while_it_looks_is_found_in_either_pool() {
        let state = State::new(0, vec![USUAL]);
        let long = Look { micros: 2_000_000, at_once: 1 };
        for from in [0, 1] {
            let pools = pools([8, 5]);
            let (job, counted) = std::thread::scope(|s| {
                let (state, at) = (&state, &raw const pools[0] as usize);
                let looks = s.spawn(move || look_for(state, long, unsafe { &*(at as *const Pool) }));
                while state.looking.0.load(Relaxed) == 0 {
                    std::thread::yield_now();
                }
                // One in the third queue and one in the fifth, which goes first.
                pools[from].queues()[4].put.fetch_add(1, Release);
                looks.join().unwrap()
            });
            assert_eq!((job, counted[What::Found as usize], counted[What::Nothing as usize]), (5000, 1, 0));
            assert!(counted[What::Looked as usize] < u64::from(long.micros) * state.ticks);
            assert_eq!(state.looking.0.load(Relaxed), 0);
        }
    }

    #[test]
    fn it_ends_when_its_time_is_over_or_the_engine_ends() {
        let (state, pools) = (State::new(0, vec![USUAL]), pools([8, 5]));
        let begun = Instant::now();
        let (job, counted) = look_for(&state, Look { micros: 3000, at_once: 1 }, &pools[1]);
        assert_eq!((job, counted[0], counted[1]), (0, 0, 1));
        assert!(begun.elapsed() >= Duration::from_micros(2900) && counted[2] >= 3000 * state.ticks);

        pools[1].runs.store(0, Relaxed);
        let begun = Instant::now();
        assert_eq!(look_for(&state, Look { micros: 60_000_000, at_once: 1 }, &pools[1]).0, 0);
        assert!(begun.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn only_so_many_look_on_at_the_same_time() {
        let (state, pools) = (State::new(0, vec![USUAL]), pools([8, 5]));
        pools[0].queues()[2].put.store(1, Relaxed);
        state.looking.0.store(4, Relaxed);
        assert_eq!(look_for(&state, Look { micros: 100, at_once: 4 }, &pools[0]), (0, [0; 3]));
        assert_eq!(look_for(&state, Look { micros: 0, at_once: ALL }, &pools[0]), (0, [0; 3]));
        assert_eq!(state.looking.0.load(Relaxed), 4);
        assert_eq!(look_for(&state, Look { micros: 100, at_once: 5 }, &pools[0]).0, 3000);
    }

    #[test]
    fn frames_are_told_apart_by_how_long_they_took() {
        let f = Frames::new();
        (0..980).for_each(|_| f.one(Duration::from_micros(16_640)));
        (0..15).for_each(|_| f.one(Duration::from_micros(25_000)));
        (0..5).for_each(|_| f.one(Duration::from_secs(1)));
        assert_eq!((f.count(), f.no_longer(500), f.no_longer(990), f.no_longer(999)), (1000, 16.6, 25.0, 204.7));
    }

    #[test]
    fn several_take_turns_once_the_world_is_there() {
        let state = State::new(0, vec![USUAL, Look { micros: 0, at_once: ALL }]);
        assert_eq!((state.now.load(Relaxed), state.look(LOADING)), (LOADING, USUAL));
        state.frame(Duration::from_millis(16));
        assert_eq!(state.now.load(Relaxed), 0);
        state.frame(Duration::from_millis(16));
        assert_eq!(state.now.load(Relaxed), 0);
        for turn in [1, 0, 1] {
            state.since.lock().unwrap().0 = Instant::now() - TURN;
            state.frame(Duration::from_millis(16));
            assert_eq!(state.now.load(Relaxed), turn);
        }
    }

    #[test]
    fn quiet_pool_keeps_one_tail_looker_after_short_deadline() {
        let state = State { tail_only: true, ..State::new(0, vec![USUAL]) };
        let pools = pools([8, 5]);
        let (slot0, slot1) = (tail_slot(&pools[0]), tail_slot(&pools[1]));
        assert_ne!(slot0, slot1);

        // When another worker already holds the pool's tail slot, a quiet worker stops near SHORT_US.
        state.tails[slot0].0.store(1, Relaxed);
        let (job, counted) = look_for(&state, Look { micros: 5000, at_once: ALL }, &pools[0]);
        assert_eq!((job, counted[What::Found as usize], counted[What::Nothing as usize]), (0, 0, 1));
        assert!(counted[What::Looked as usize] < 1000 * state.ticks);
        state.tails[slot0].0.store(0, Relaxed);

        // When the slot is free, one worker holds it to the full deadline and releases it on exit.
        let (job, counted) = look_for(&state, Look { micros: 500, at_once: ALL }, &pools[0]);
        assert_eq!((job, counted[What::Found as usize], counted[What::Nothing as usize]), (0, 0, 1));
        assert!(counted[What::Looked as usize] >= 500 * state.ticks);
        assert_eq!(state.tails[slot0].0.load(Relaxed), 0);
        // FEW_LOOK uses SHORT_US directly, so tail_only does not shorten it further.
        assert!(fewer(12).micros <= SHORT_US);
    }

    #[test]
    fn gap_awake_keeps_workers_looking_during_the_gap_graph_only() {
        let wide = gap_awake_look(16);
        assert_eq!(wide, Look { micros: GAP_AWAKE_US, at_once: ALL });
        assert_eq!([1, 4, 6, 8, 12, 13, 16].map(|n| gap_awake_look(n).at_once), [1, 2, 3, 4, 6, ALL, ALL]);
        // Off during normal tick/recording: identical to base / look_free.
        assert_eq!(effective_look(USUAL, false, false, wide), USUAL);
        assert_eq!(effective_look(USUAL, true, false, wide), SLEEP_AT_ONCE);
        assert_eq!(effective_look(SLEEP_AT_ONCE, false, false, wide), SLEEP_AT_ONCE);
        // Active during the gap graph: raises look window to gap_look even when normally sleeping or full, capped by processor count.
        let four = gap_awake_look(4);
        assert_eq!(effective_look(USUAL, false, true, wide), wide);
        assert_eq!(effective_look(USUAL, true, true, wide), wide);
        assert_eq!(effective_look(SLEEP_AT_ONCE, false, true, four), Look { micros: GAP_AWAKE_US, at_once: 2 });
        let longer = Look { micros: 500, at_once: 4 };
        assert_eq!(effective_look(longer, false, true, wide), Look { micros: 500, at_once: ALL });
        assert_eq!(effective_look(longer, false, true, four), Look { micros: 500, at_once: 2 });
        // Once the gap graph ends (`runs_now() == false`), a worker looking only for the gap exits immediately instead of spilling 250 us into recording.
        let (state, pools) = (State::new(0, vec![SLEEP_AT_ONCE]), pools([8, 5]));
        let begun = Instant::now();
        let job = unsafe { look_on(&state, Look { micros: 60_000, at_once: 2 }, Some(0), &pools[0], take, |_, _| {}) };
        assert_eq!(job, 0);
        assert!(begun.elapsed() < Duration::from_millis(5));
    }

    #[test]
    fn gpu_bound_rest_hysteresis_sleeps_when_held_and_resumes_immediately_when_cpu_tight() {
        // Enters resting only at >= 4.5 ms pre-tick GPU-wait slack.
        assert_eq!([None, Some(f32::NAN), Some(0.0), Some(2.0), Some(4.4), Some(4.5), Some(12.5)].map(|h| gpu_bound_rest::should_rest(false, h)), [false, false, false, false, false, true, true]);
        // Once resting, stays asleep down to 2.0 ms (2.5 ms hysteresis band), resuming immediately below 2.0 ms or when Reflex is inactive.
        assert_eq!([Some(12.5), Some(4.5), Some(2.0), Some(1.9), Some(0.0), None, Some(f32::NAN)].map(|h| gpu_bound_rest::should_rest(true, h)), [true, true, true, false, false, false, false]);
        // Integrates cleanly with GAP_AWAKE taking precedence over gpu-bound rest.
        let wide = gap_awake_look(16);
        assert_eq!(effective_look(USUAL, true, false, wide), SLEEP_AT_ONCE);
        assert_eq!(effective_look(USUAL, true, true, wide), wide);
        // Off by default unless explicitly asked for.
        if std::env::var_os("XIAOHU_NATIVE_PC_GPU_BOUND_REST").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            gpu_bound_rest::frame();
            assert!(!gpu_bound_rest::resting() && gpu_bound_rest::line().is_none());
        }
    }

    #[test]
    fn workers_yield_record_throttles_spinning_while_recording_threads_run() {
        let wide = gap_awake_look(16);
        let narrow = Look { micros: 5, at_once: 1 };
        // 0 active recorders: unchanged (full speed for simulation & gap graph).
        assert_eq!(record_yield_look(USUAL, 0), USUAL);
        assert_eq!(record_yield_look(narrow, 0), narrow);
        // 1..=3 active recorders: capped to <= 10 us and <= 2 concurrent lookers without raising a smaller base.
        for n in 1..=3 {
            assert_eq!(record_yield_look(USUAL, n), Look { micros: 10, at_once: 2 }, "n={n}");
            assert_eq!(record_yield_look(narrow, n), narrow, "n={n}");
        }
        // >= 4 active recorders: sleep at once so recording threads keep full cores & SMT siblings.
        for n in [4, 5, 8] {
            assert_eq!(record_yield_look(USUAL, n), SLEEP_AT_ONCE, "n={n}");
            assert_eq!(record_yield_look(narrow, n), SLEEP_AT_ONCE, "n={n}");
        }
        // GAP_AWAKE and full take precedence; yield_rec == false leaves base untouched.
        assert_eq!(effective_look_for(USUAL, false, false, wide, false, 8), USUAL);
        assert_eq!(effective_look_for(USUAL, false, false, wide, true, 0), USUAL);
        assert_eq!(effective_look_for(USUAL, false, false, wide, true, 2), Look { micros: 10, at_once: 2 });
        assert_eq!(effective_look_for(USUAL, false, false, wide, true, 4), SLEEP_AT_ONCE);
        assert_eq!(effective_look_for(USUAL, true, false, wide, true, 0), SLEEP_AT_ONCE);
        assert_eq!(effective_look_for(USUAL, false, true, wide, true, 6), wide);
    }
}
