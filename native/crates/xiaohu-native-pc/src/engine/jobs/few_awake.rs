//! With twelve processors or fewer, no more of the engine's thirteen workers are awake at once than have room (`XIAOHU_NATIVE_PC_FEW_AWAKE=1`; off until a
//! run has shown what it is worth).
//!
//! The engine has eight workers in one pool and five in the other, for a console whose cores are the game's. Whoever puts jobs into a pool asks for as many
//! workers as the work left there keeps busy (`+0x4DA4200`: a sixteenth of what is left, rounded up), and `+0x4DA4240` wakes what that is more than are awake:
//! up to thirteen, however many processors there are. On twelve that was 790 wakes a frame of 1.6 us each for who calls, each with a sleep that belongs to
//! it, and the woken one was up 20 us later (31 Dec 2026, `opus-c424-cp1-1`); beside them eight threads record and one renders.
//!
//! **The rule.** Both pools together may have [`usual`] workers awake: all processors but two, three at the least (10 with twelve, 6 with eight, 4 with six,
//! 3 with four). The two are for the thread that renders and for sound, files and the driver together, which is what a frame has beside its jobs while nobody
//! records; fewer workers than that would leave a processor without work while jobs wait, and that costs more than a wake does. Who records stands as high as
//! the workers or higher with so few processors ([`super::super::order`]) and takes its processors anyway. A pool is held to the room that the other one's
//! awake workers leave ([`held`]), so a pool that sleeps leaves all of it to the other; but each may always have [`EACH`] awake.
//! `XIAOHU_NATIVE_PC_FEW_AWAKE_MOST=<2 to 12>` says another number, on any PC.
//!
//! **No job is left lying.** By the engine's code (build b99f876b), not by anything measured:
//!
//! * The number goes into the engine's own function, which does what it did: it wakes workers until so many of the pool are marked awake. Nobody is sent to
//!   sleep, no thread is made or ended, and the jobs stay in the engine's queues.
//! * It is never held to less than one where one or more was asked for, and one is what the engine asks for itself whenever a pool has a worker's work or less.
//! * A worker that is marked awake does not sleep before it has found its own pool and the other one empty, marked itself asleep, and found its own pool
//!   empty once more (`+0x221C254` to `+0x221C3BD`). A job is in its queue before the call that wakes for it (`+0x50F6BD0`, `+0x4DA4110`, `+0x52718E0`, and
//!   `+0x221C36B` in the worker itself). So either that last look finds it, or the call finds the mark gone and wakes the worker: the engine's own order, and
//!   it holds for one worker as for thirteen.
//! * Where the engine puts a job in without waking anybody (`+0x221C315` and `+0x221C34A`: what a finished job lets go, and a job that is to go on later), the
//!   worker that does so took the job before it from that very pool, and looks there again before it sleeps. That is as it was.
//!
//! So a job lies only as long as every worker that is awake is in a job. With fewer awake that is longer, which is what a run has to weigh.
//!
//! **The way out.** One thing is new: fewer jobs than the engine has workers for may be begun at the same time. Were all who are awake to stand inside their
//! jobs until one is done that nobody has begun, they would stand for good. Nothing of ours waits so (the second half of the lighting waits for a first one that
//! is on a thread, and those are no jobs of these pools), and the engine's jobs name what they wait for and are put in when that is done; but the engine's code
//! is long. So a thread of ours looks every [`LOOKS`]: if somebody was held back, jobs lay in a pool at two looks on end and none was taken out of it between
//! them, every worker of both pools is woken ([`look_after`]), which is more than the engine does by itself. The log's line "few awake:" says how often.
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::time::Duration;

use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};

use super::super::parts::FEW_AWAKE;
use super::super::warm_wakes::{SYSDEP_WAKE, SYSDEP_WAKE_ENTRY};
use super::{POOLS, Pool, What};

/// The engine's function that has so many of a pool's workers awake.
type Wakes = unsafe extern "system" fn(*const Pool, i32);

/// A worker's record: 0x40 bytes, and at 0x10 whether it is awake (`+0x4DA4270`, and `+0x1AD0E41` where the engine makes them).
const RECORD: usize = 0x40;
const AWAKE: usize = 0x10;

/// The workers of both pools.
const ALL: i32 = 13;
/// So many of a pool's workers may be awake whatever the other pool has: one that waits inside its job for one it has put there finds a second worker.
const EACH: i32 = 2;
/// So many processors are left to the threads that are no workers. (Reckoned from what the busiest threads were on 31 Dec 2026, not measured by a run.)
const OTHERS: usize = 2;
/// The fewest that both pools together may have awake by themselves.
const LEAST: usize = 3;
/// So many processors or fewer: with more, all thirteen have room.
const FEW: usize = xiaohu_native_core::few::TWELVE;
const MOST: &str = "XIAOHU_NATIVE_PC_FEW_AWAKE_MOST";
/// How often the thread looks whether jobs lie untaken.
const LOOKS: Duration = Duration::from_millis(2);

/// The engine's function as it was.
static ENGINES: AtomicUsize = AtomicUsize::new(0);
/// Where the engine has its two pools. Nought as long as nobody is held back: until the thread that looks after them is there.
static AT: AtomicUsize = AtomicUsize::new(0);
/// How many workers of both pools together may be awake.
static MAY: AtomicI32 = AtomicI32::new(ALL);
/// Whether somebody was held back since all were last woken.
static HELD: AtomicBool = AtomicBool::new(false);
/// Whether the engine itself has woken workers of a pool: from then on it is whole, and we may do so too.
static SEEN: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
/// How often all were woken because jobs lay untaken, and what the log's last line had of that and of the calls held back.
static WOKEN_ALL: AtomicU64 = AtomicU64::new(0);
static SAID: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// How many may be awake with so many processors.
fn usual(processors: usize) -> i32 {
    if processors > FEW { ALL } else { processors.saturating_sub(OTHERS).max(LEAST) as i32 }
}

/// What is asked for a pool, held to the room that the other one's `others` leave of `most`; never to less than [`EACH`], nor to more than was asked.
fn held(asked: i32, most: i32, others: i32) -> i32 {
    asked.min((most - others).max(EACH))
}

/// Whether jobs lay in one of the pools at two looks on end with none taken out between them. `now`: for each pool what was taken out of it so far, if jobs
/// lie in it.
fn stands(before: &mut [Option<u32>; 2], now: [Option<u32>; 2]) -> bool {
    let stands = (0..2).any(|pool| now[pool].is_some() && now[pool] == before[pool]);
    // (After that, two looks anew.)
    *before = if stands { [None; 2] } else { now };
    stands
}

/// How many of a pool's workers are marked awake.
///
/// # Safety
/// The engine's own pool, or one that is all noughts yet.
unsafe fn awake(pool: &Pool) -> i32 {
    if pool.workers == 0 {
        return 0;
    }
    // SAFETY: by contract; the engine has the records' memory before it writes where they are, and it stays as long as the pool runs.
    (0..pool.count as usize).filter(|n| unsafe { &*((pool.workers + n * RECORD + AWAKE) as *const AtomicU32) }.load(Relaxed) != 0).count() as i32
}

/// The two pools with more than one worker.
///
/// # Safety
/// `at` is where the engine has them.
unsafe fn pools(at: usize) -> &'static [Pool] {
    // SAFETY: by contract; they are in the engine's image for as long as the program is.
    unsafe { std::slice::from_raw_parts(at as *const Pool, 2) }
}

/// What is to be asked of the engine's function for `pool`, where `asked` was. `works`: whether anybody is held back just now.
///
/// # Safety
/// `at` is where the engine has its two pools.
unsafe fn to_ask(at: usize, pool: *const Pool, asked: i32, works: bool) -> i32 {
    // SAFETY: by contract.
    let pools = unsafe { pools(at) };
    // (The engine's pools with one worker are none of these two.)
    let Some(own) = pools.iter().position(|p| std::ptr::eq(p, pool)) else { return asked };
    if !SEEN[own].load(Relaxed) {
        SEEN[own].store(true, Relaxed);
    }
    if asked <= EACH || !works {
        return asked;
    }
    // (The engine holds it to the pool's own workers, too.)
    let asked = asked.min(pools[own].count as i32);
    // SAFETY: the engine's own.
    let count = held(asked, MAY.load(Relaxed), unsafe { awake(&pools[1 - own]) });
    if count < asked {
        // (Written once, not at every call: all who put jobs in read it.)
        if !HELD.load(Relaxed) {
            HELD.store(true, SeqCst);
        }
        super::count([(What::Held, 1)]);
    }
    count
}

/// In place of the engine's function.
unsafe extern "system" fn wakes(pool: *const Pool, asked: i32) {
    let at = AT.load(Relaxed);
    // SAFETY: where the engine has its pools, once that is known.
    let count = if at == 0 { asked } else { unsafe { to_ask(at, pool, asked, FEW_AWAKE.works()) } };
    // SAFETY: the function this stands in for, with its pool; the detour left it there before the first call came here.
    unsafe { std::mem::transmute::<usize, Wakes>(ENGINES.load(Acquire))(pool, count) };
}

/// What was taken out of a pool so far, if it runs and jobs lie in it.
fn lies(pool: &Pool) -> Option<u32> {
    (pool.runs.load(Relaxed) != 0 && pool.has_some()).then(|| pool.queues().iter().fold(0u32, |all, queue| all.wrapping_add(queue.taken.load(Relaxed))))
}

/// The thread that wakes all workers where somebody was held back and jobs lie untaken. It ends with the engine.
fn look_after(at: usize) {
    // SAFETY: this thread's own. (It has a microsecond's work; behind those who record it would come when nobody needs it any more.)
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    // SAFETY: the engine's own two.
    let pools = unsafe { pools(at) };
    let (mut before, mut ran) = ([None; 2], false);
    loop {
        std::thread::sleep(LOOKS);
        let runs = pools.iter().all(|pool| pool.runs.load(Relaxed) != 0);
        if ran && !runs {
            // (The engine ends its workers itself, and what its pools had is no longer there. Nobody looks after them from here on, so nobody is held back
            // any more either: without the thread all is the engine's, as before it was there.)
            AT.store(0, Release);
            return;
        }
        ran = runs;
        if !runs || !HELD.load(Relaxed) {
            before = [None; 2];
            continue;
        }
        if !stands(&mut before, [lies(&pools[0]), lies(&pools[1])]) {
            continue;
        }
        // (First this: who is held back from now on is looked after anew. A job that somebody was held back for before lay there before, and is found by
        // those woken now.)
        HELD.store(false, SeqCst);
        let engines = ENGINES.load(Acquire);
        for (pool, seen) in pools.iter().zip(&SEEN) {
            if engines != 0 && seen.load(Relaxed) && pool.runs.load(Relaxed) != 0 {
                // SAFETY: the engine's function as it was, with a pool of its own that it has woken workers of itself. (Any thread that has a job calls it.)
                unsafe { std::mem::transmute::<usize, Wakes>(engines)(pool, pool.count as i32) };
            }
        }
        let times = WOKEN_ALL.fetch_add(1, Relaxed) + 1;
        if times.is_power_of_two() {
            tracing::info!("few awake: jobs lay {} ms and nobody took one: all workers were woken, {times} times so far", LOOKS.as_millis());
        }
    }
}

/// What it did since the last line, for the log.
pub(super) fn line() -> Option<String> {
    (AT.load(Relaxed) != 0).then(|| {
        let now = [super::all_of(What::Held), WOKEN_ALL.load(Relaxed)];
        let [held, woken] = [0, 1].map(|n| now[n] - SAID[n].swap(now[n], Relaxed).min(now[n]));
        format!(
            "few awake: at most {} of its {ALL} workers are awake at once, {EACH} of each pool at the least; since the last line {held} calls for more were held to that, \
             and {woken} times all were woken because jobs lay {} ms untaken ({} so far)",
            MAY.load(Relaxed),
            LOOKS.as_millis(),
            now[1],
        )
    })
}

/// # Safety
/// As [`super::install`], and the function is as the engine has it: neither [`super::super::warm_wakes`] nor [`super::super::job_wake_graded`] is there.
pub(super) unsafe fn install(base: usize) {
    if !FEW_AWAKE.wanted() {
        return;
    }
    let processors = xiaohu_native_core::few::counted();
    let asked = std::env::var(MOST).ok();
    let said = asked.as_deref().and_then(|n| n.trim().parse::<i32>().ok()).filter(|n| (EACH..ALL).contains(n));
    if let (Some(asked), None) = (&asked, said) {
        tracing::warn!("the engine: {MOST}={asked} says nothing: {EACH} to {}", ALL - 1);
    }
    let most = said.unwrap_or_else(|| usual(processors));
    if most >= ALL {
        return FEW_AWAKE.is_not(&format!("{processors} processors have room for all of its {ALL} workers ({MOST}=<{EACH} to {}>: so many all the same)", ALL - 1));
    }
    MAY.store(most, Relaxed);
    // SAFETY: by contract; the bytes are compared, whole instructions that nothing jumps into and that name no address.
    if let Err(e) = unsafe { xiaohu_native_loader::detour(base + SYSDEP_WAKE, &SYSDEP_WAKE_ENTRY, &[], wakes as *const () as usize, &ENGINES) } {
        return FEW_AWAKE.is_not(&e.to_string());
    }
    let at = base + POOLS;
    // (Without the thread nobody is held back.)
    match std::thread::Builder::new().name("pc-few-awake".into()).spawn(move || look_after(at)) {
        Ok(_) => {
            AT.store(at, Release);
            FEW_AWAKE.is_there(&format!("at most {most} of its {ALL} workers are awake at once with {processors} processors"));
        }
        Err(e) => FEW_AWAKE.is_not(&format!("no thread to look after them: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_processors_but_two_and_three_at_the_least() {
        assert_eq!([1, 2, 4, 6, 8, 10, 12].map(usual), [3, 3, 3, 4, 6, 8, 10]);
        // With thirteen and more (six fast cores and eight slow ones have twenty) all is as the engine has it.
        assert_eq!([13, 14, 16, 20, 32].map(usual), [ALL; 5]);
    }

    #[test]
    fn a_pool_has_the_room_the_other_leaves_but_always_two() {
        // Twelve processors: the other pool sleeps, has four awake, has all five.
        assert_eq!([held(8, 10, 0), held(8, 10, 4), held(8, 10, 5), held(5, 10, 8)], [8, 6, 5, 2]);
        // Four processors: three together, and two for a pool whatever the other has.
        assert_eq!([held(8, 3, 0), held(8, 3, 1), held(8, 3, 2), held(8, 3, 8), held(5, 3, 0)], [3, 2, 2, 2, 3]);
        // Never more than was asked, never nobody where somebody was asked for, and what the engine asks for when there is little to do stays.
        for most in 2..ALL {
            for others in 0..=8 {
                for asked in -1..=20 {
                    let count = held(asked, most, others);
                    assert!(count <= asked && count >= asked.min(EACH), "{asked} {most} {others}");
                    assert!(count == asked || count + others <= most.max(EACH + others), "{asked} {most} {others}");
                }
            }
        }
    }

    #[test]
    fn jobs_that_lie_untaken_at_two_looks_on_end_get_everybody_up() {
        let mut before = [None; 2];
        // Nothing lies; then jobs lie in the first pool, and some are taken between the looks.
        assert!(!stands(&mut before, [None, None]));
        assert!(!stands(&mut before, [Some(7), None]));
        assert!(!stands(&mut before, [Some(9), None]));
        // None is taken: everybody. After that it takes two looks again.
        assert!(stands(&mut before, [Some(9), None]));
        assert!(!stands(&mut before, [Some(9), None]));
        assert!(stands(&mut before, [Some(9), Some(4)]));
        // A pool that was empty between the two looks does not count, with the same number or another.
        assert!(!stands(&mut before, [None, Some(4)]));
        assert!(!stands(&mut before, [Some(9), None]));
        assert!(!stands(&mut before, [None, Some(4)]));
        // The second pool alone is enough.
        assert!(stands(&mut before, [Some(11), Some(4)]));
    }

    /// Two pools as the engine has them, with their workers' records; so many of each are marked awake.
    fn pools_with(awake: [u32; 2]) -> &'static [Pool; 2] {
        let records = |count: u32, awake: u32| {
            let all: &'static [AtomicU32] = Vec::leak((0..count as usize * RECORD / 4).map(|_| AtomicU32::new(0)).collect());
            (0..awake as usize).for_each(|n| all[(n * RECORD + AWAKE) / 4].store(1, Relaxed));
            all.as_ptr() as usize
        };
        Box::leak(Box::new([(8, awake[0]), (5, awake[1])].map(|(count, awake)| Pool {
            workers: records(count, awake),
            queues: std::ptr::null(),
            _number: 0,
            count,
            last: -1,
            _left: AtomicU32::new(0),
            runs: AtomicU32::new(1),
            _4: 0,
            _helped_by: std::ptr::null(),
            second: std::ptr::null(),
            _8: 0,
        })))
    }

    #[test]
    fn what_is_asked_of_the_engine_goes_by_who_is_awake_in_the_other_pool() {
        MAY.store(6, Relaxed);
        let pools = pools_with([3, 5]);
        let at = pools.as_ptr() as usize;
        // SAFETY: two pools of the test's, as the engine's are.
        unsafe {
            assert_eq!((awake(&pools[0]), awake(&pools[1])), (3, 5));
            // Eight processors, six together: the second pool has five awake, so the first may have two; and the second three beside the first one's three.
            assert_eq!(to_ask(at, &raw const pools[0], 8, true), 2);
            assert_eq!(to_ask(at, &raw const pools[1], 5, true), 3);
            assert!(HELD.load(Relaxed) && SEEN.iter().all(|seen| seen.load(Relaxed)));
            // More than a pool has workers is no more than all of them, and what the engine asks for when there is little to do goes through.
            let asleep = pools_with([0, 0]);
            assert_eq!(to_ask(asleep.as_ptr() as usize, &raw const asleep[1], 20, true), 5);
            assert_eq!([0, 1, 2].map(|asked| to_ask(at, &raw const pools[0], asked, true)), [0, 1, 2]);
            // While it is held off in its turn, and for a pool that is none of the two, all is the engine's.
            assert_eq!(to_ask(at, &raw const pools[0], 8, false), 8);
            assert_eq!(to_ask(at, std::ptr::null(), 8, true), 8);
        }
        MAY.store(ALL, Relaxed);
        HELD.store(false, Relaxed);
    }

    #[test]
    fn jobs_lie_in_a_pool_that_runs_only() {
        let pools = pools_with([1, 1]);
        // (No queues yet, as before the engine has made them.)
        assert_eq!(lies(&pools[0]), None);
        pools[0].runs.store(0, Relaxed);
        assert_eq!(lies(&pools[0]), None);
    }
}
