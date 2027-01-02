//! What the engine's own thread does with its time: it reads the pads, moves the world and builds the frame, one tick after the other.
//!
//! A frame that takes long while neither the card nor the lists are behind it takes long here. Then two things are to be told apart: the thread works
//! all the time, or it waits for somebody. The processor counts how long the thread was running; the rest of the time it was not. On a processor with
//! cores of two kinds a thread that Windows leaves on the slow ones works, and still takes twice as long, so that is counted too.
use std::sync::atomic::{AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::SystemInformation::{GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessorNumberEx, GetCurrentThread, GetCurrentThreadId, GetProcessTimes};
use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;

/// Longer than this between two ticks and the game was not in play (a load, a film, the engine's menu).
const APART_US: u64 = 500_000;

/// A thread at a moment.
#[derive(Clone, Copy)]
struct At {
    when: Instant,
    /// By the processor's own count, which goes at the speed of `clock` whatever core it is.
    ran: u64,
    clock: u64,
    thread: u32,
}

impl At {
    fn now() -> At {
        let mut ran = 0;
        // SAFETY: this thread's own count, and a counter every x64 processor has.
        unsafe {
            QueryThreadCycleTime(GetCurrentThread(), &mut ran);
            At { when: Instant::now(), ran, clock: std::arch::x86_64::_rdtsc(), thread: GetCurrentThreadId() }
        }
    }

    /// Microseconds since `earlier`, and those of them it ran.
    fn since(&self, earlier: &At) -> (u64, u64) {
        let all = self.when.saturating_duration_since(earlier.when).as_micros() as u64;
        let (ran, clock) = (self.ran.saturating_sub(earlier.ran), self.clock.saturating_sub(earlier.clock).max(1));
        (all, (all as f64 * (ran as f64 / clock as f64).min(1.0)) as u64)
    }
}

/// A stretch of the calling thread's time, from here on.
pub(crate) struct Stretch(At);

impl Stretch {
    pub(crate) fn begins() -> Stretch {
        Stretch(At::now())
    }

    /// The microseconds of it that the thread ran. (The same thread asks.)
    pub(crate) fn ran(&self) -> u32 {
        u32::try_from(At::now().since(&self.0).1).unwrap_or(u32::MAX)
    }
}

/// Since the last line: how many, their microseconds, those of them the thread ran, the longest.
#[derive(Default)]
struct Sum([AtomicU64; 4]);

impl Sum {
    const fn new() -> Sum {
        Sum([const { AtomicU64::new(0) }; 4])
    }

    fn add(&self, (all, ran): (u64, u64)) {
        for (count, more) in self.0.iter().zip([1, all, ran]) {
            count.fetch_add(more, Relaxed);
        }
        self.0[3].fetch_max(all, Relaxed);
    }

    /// How many, and in milliseconds: each, at work, not at work, the longest.
    fn take(&self) -> (u64, [f64; 4]) {
        let [n, all, ran, longest] = self.0.each_ref().map(|c| c.swap(0, Relaxed));
        let each = |us: u64| us as f64 / 1000.0 / n.max(1) as f64;
        (n, [each(all), each(ran), each(all.saturating_sub(ran)), longest as f64 / 1000.0])
    }
}

static TICKS: Sum = Sum::new();
static BETWEEN: Sum = Sum::new();
/// Ticks that began on one of the processor's slow cores.
static SLOW: AtomicU64 = AtomicU64::new(0);
static ENDED: Mutex<Option<At>> = Mutex::new(None);
/// The last ones: when they ended, their microseconds, those of them the thread ran.
static LAST: Mutex<[Option<(Instant, u64, u64)>; 8]> = Mutex::new([None; 8]);
/// Start time of an active tick, as microseconds since `EPOCH` + 1 (0: no tick running).
static EPOCH: OnceLock<Instant> = OnceLock::new();
static ACTIVE: AtomicU64 = AtomicU64::new(0);

fn epoch_us() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// The slow cores of a processor that has two kinds, by their numbers in Windows' first group; none if all are of one kind.
fn slow_cores() -> u64 {
    static CORES: OnceLock<u64> = OnceLock::new();
    *CORES.get_or_init(|| slow(&cores()))
}

/// Number and class of each (the higher the faster).
fn cores() -> Vec<(u8, u8)> {
    let mut bytes = 0;
    // SAFETY: a question for the size, then one with room for as much; the entries say how long they are.
    unsafe {
        GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, GetCurrentProcess(), 0);
        let mut room = vec![0u64; (bytes as usize).div_ceil(8)];
        if bytes == 0 || GetSystemCpuSetInformation(room.as_mut_ptr().cast(), bytes, &mut bytes, GetCurrentProcess(), 0) == 0 {
            return Vec::new();
        }
        let (mut at, mut all) = (0, Vec::new());
        while at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
            let one = room.as_ptr().cast::<u8>().add(at).cast::<SYSTEM_CPU_SET_INFORMATION>().read_unaligned();
            let set = one.Anonymous.CpuSet;
            if one.Type == 0 && set.Group == 0 {
                all.push((set.LogicalProcessorIndex, set.EfficiencyClass));
            }
            at += (one.Size as usize).max(1);
        }
        all
    }
}

fn slow(cores: &[(u8, u8)]) -> u64 {
    let fastest = cores.iter().map(|c| c.1).max().unwrap_or(0);
    cores.iter().filter(|c| c.1 < fastest && c.0 < 64).fold(0, |all, c| all | 1 << c.0)
}

/// Whether the calling thread is on a slow core just now; none where all are of one kind.
pub(crate) fn on_slow_core() -> Option<bool> {
    let slow = slow_cores();
    if slow == 0 {
        return None;
    }
    let mut on = Default::default();
    // SAFETY: a plain question about this thread.
    unsafe { GetCurrentProcessorNumberEx(&mut on) };
    Some(on.Group == 0 && slow >> on.Number & 1 != 0)
}

/// `tick`, with the time of its thread counted.
pub(super) fn timed<T>(tick: impl FnOnce() -> T) -> T {
    if crate::system::cores::hybrid_on() {
        thread_local! {
            static STEERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        if !STEERED.get() {
            STEERED.set(true);
            if crate::system::cores::prefer_fast() {
                tracing::info!("threads: the engine's main tick thread prefers the fast cores (hybrid placement)");
            }
        }
    }
    let begins = At::now();
    if let Some(ended) = ENDED.lock().unwrap_or_else(PoisonError::into_inner).take().filter(|e| e.thread == begins.thread) {
        let apart = begins.since(&ended);
        if apart.0 < APART_US {
            BETWEEN.add(apart);
        }
    }
    if on_slow_core() == Some(true) {
        SLOW.fetch_add(1, Relaxed);
    }
    struct Running;
    impl Drop for Running {
        fn drop(&mut self) {
            ACTIVE.store(0, Release);
        }
    }
    ACTIVE.store(epoch_us() + 1, Release);
    let _running = Running;
    let done = tick();
    drop(_running);
    let ends = At::now();
    let (all, ran) = ends.since(&begins);
    TICKS.add((all, ran));
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    last.rotate_right(1);
    last[0] = Some((ends.when, all, ran));
    drop(last);
    *ENDED.lock().unwrap_or_else(PoisonError::into_inner) = Some(ends);
    done
}

/// The longest of the last ticks that ended no longer ago than this, for a long frame's line.
pub(super) fn longest(within: Duration) -> Option<String> {
    longest_or_active(within, false)
}

/// Like [`longest`], and also reports an in-flight engine tick when `include_active` or `slow::more()` is set.
pub(super) fn longest_or_active(within: Duration, include_active: bool) -> Option<String> {
    let active = (include_active || super::slow::more()).then(|| ACTIVE.load(Acquire)).filter(|&s| s != 0);
    longest_with(within, active)
}

fn longest_with(within: Duration, active_started: Option<u64>) -> Option<String> {
    let last = *LAST.lock().unwrap_or_else(PoisonError::into_inner);
    let finished = last.into_iter().flatten().filter(|(ended, ..)| ended.elapsed() <= within).max_by_key(|t| t.1);
    if let Some(started) = active_started {
        let so_far = epoch_us().saturating_sub(started - 1);
        if so_far > finished.map_or(0, |t| t.1) {
            return Some(format!("the engine's thread is still in a tick ({:.1} ms so far)", so_far as f64 / 1000.0));
        }
    }
    let (_, all, ran) = finished?;
    Some(format!("the engine's thread took {:.1} ms for a tick, {:.1} of them at work", all as f64 / 1000.0, ran as f64 / 1000.0))
}

/// What all threads of this program together had of the processors since `last` (milliseconds). With what the jobs' and the recording's lines say, and the
/// driver's, it tells how much of a frame is the engine's own work: that counts where a PC has few processors.
fn program(last: &mut Option<u64>) -> Option<f64> {
    let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [born, gone, kernel, user] = &mut t;
    // SAFETY: a plain question about this process, with room for the answers.
    if unsafe { GetProcessTimes(GetCurrentProcess(), born, gone, kernel, user) } == 0 {
        return None;
    }
    let now = t[2..].iter().map(|t| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)).sum::<u64>();
    last.replace(now).map(|was| now.saturating_sub(was) as f64 / 10_000.0)
}

/// What was counted since the last line; none if there was no tick.
pub(super) fn line() -> Option<String> {
    let ((n, [each, works, waits, longest]), (_, [apart, busy, idle, _])) = (TICKS.take(), BETWEEN.take());
    let slow = SLOW.swap(0, Relaxed);
    static HAD: Mutex<Option<u64>> = Mutex::new(None);
    let all = program(&mut HAD.lock().unwrap_or_else(PoisonError::into_inner));
    (n > 0).then(|| {
        let slow = if slow_cores() == 0 { String::new() } else { format!("; {:.0} % of them began on a slow core", 100.0 * slow as f64 / n as f64) };
        let all = all.map_or_else(String::new, |ms| format!("; all threads of the program worked {:.1} ms for each", ms / n as f64));
        format!(
            "the engine's thread: {n} ticks of {each:.1} ms, {works:.1} of them at work and {waits:.1} not, the longest {longest:.1} ms; between two {apart:.1} ms, {busy:.1} at work and {idle:.1} not{slow}{all}"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_that_works_and_one_that_waits_are_told_apart() {
        let took = |what: &dyn Fn()| {
            let before = At::now();
            what();
            At::now().since(&before)
        };
        let (all, ran) = took(&|| std::thread::sleep(Duration::from_millis(60)));
        assert!(all >= 55_000 && ran < all / 4, "asleep: {ran} of {all}");
        // (Another program may have the processor for a while: the best of a few.)
        let share = (0..20)
            .map(|_| {
                let (all, ran) = took(&|| {
                    let began = Instant::now();
                    while began.elapsed() < Duration::from_millis(10) {
                        std::hint::spin_loop();
                    }
                });
                ran as f64 / all as f64
            })
            .fold(0.0, f64::max);
        assert!(share > 0.7, "at work: {share}");
    }

    #[test]
    fn what_the_program_worked_is_counted_from_the_last_time() {
        let mut last = None;
        assert_eq!(program(&mut last), None);
        let began = Instant::now();
        // (Windows counts this every few milliseconds. Another program may have the processor for a while.)
        while began.elapsed() < Duration::from_millis(200) {
            std::hint::spin_loop();
        }
        assert!(program(&mut last).unwrap() > 30.0);
    }

    #[test]
    fn ticks_are_added_up_until_the_line_and_begin_anew() {
        let sum = Sum::new();
        sum.add((20_000, 5_000));
        sum.add((40_000, 25_000));
        assert_eq!(sum.take(), (2, [30.0, 15.0, 15.0, 40.0]));
        assert_eq!(sum.take(), (0, [0.0; 4]));
    }

    #[test]
    fn only_a_processor_with_two_kinds_of_cores_has_slow_ones() {
        assert_eq!(slow(&[(0, 0), (1, 0), (2, 0)]), 0);
        assert_eq!(slow(&[(0, 1), (1, 1), (2, 0), (3, 0), (70, 0)]), 0b1100);
        assert_eq!(slow(&[]), 0);
        let all = cores();
        assert!(!all.is_empty() && all.len() <= 64 && slow_cores().count_ones() < all.len() as u32, "{all:?}");
    }

    /// (Ticks of other tests may be among the last eight: none of them takes so long.)
    #[test]
    fn the_longest_of_the_last_ticks_is_told_of() {
        timed(|| std::thread::sleep(Duration::from_millis(130)));
        timed(|| ());
        let line = longest(Duration::from_secs(5)).unwrap();
        let ms: f64 = line.split_once("took ").and_then(|l| l.1.split_once(' ')).unwrap().0.parse().unwrap();
        assert!(ms >= 125.0 && line.ends_with(" of them at work"), "{line}");
        std::thread::sleep(Duration::from_millis(20));
        assert_ne!(longest(Duration::from_millis(5)), Some(line), "too long ago");
    }

    #[test]
    fn a_tick_gives_back_what_it_made_and_the_line_names_it() {
        assert_eq!(timed(|| 7), 7);
        assert_eq!(timed(|| 8), 8);
        let line = line().unwrap();
        assert!(line.starts_with("the engine's thread: ") && line.contains(" ticks of "), "{line}");
    }

    #[test]
    fn an_in_flight_tick_is_reported_when_asked() {
        // (The clock may have begun only just now, and another test's tick may have ended this moment: so none that ended counts here.)
        let began = epoch_us() + 1;
        std::thread::sleep(Duration::from_millis(3));
        let line = longest_with(Duration::ZERO, Some(began)).unwrap();
        assert!(line.starts_with("the engine's thread is still in a tick ("), "{line}");
    }
}
