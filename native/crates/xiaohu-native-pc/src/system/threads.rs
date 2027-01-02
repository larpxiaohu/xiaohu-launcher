//! The game's threads and the process they run in (docs/PC_SYSTEM.md, "Threads").
//!
//! The engine lays its threads out for the console: each on one of fourteen processors, some of them far above the rest. Windows knows better
//! where they run on a PC, so its wishes for places are not passed on. What its arithmetic counts on is kept: numbers next to nothing are nothing.
use std::ffi::c_void;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Media::timeBeginPeriod;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

use super::imports::Ours;
use super::tasks::lock;

pub(super) fn imports() -> Vec<Ours> {
    const THREADS: &str = "api-ms-win-core-processthreads-l1-1-0.dll";
    vec![
        (THREADS, "CreateThread", create as *const () as usize),
        (THREADS, "SetThreadPriority", priority as *const () as usize),
        ("api-ms-win-core-processthreads-l1-1-2.dll", "SetProcessPriorityBoost", boost as *const () as usize),
        ("api-ms-win-core-processtopology-l1-1-0.dll", "SetThreadGroupAffinity", place as *const () as usize),
    ]
}

/// Windows does not save power on this process in that way.
fn never(what: u32) -> bool {
    let state = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: what, StateMask: 0 };
    let bytes = size_of_val(&state) as u32;
    // SAFETY: a plain setting of this process, which outlives the call.
    unsafe { SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, (&raw const state).cast(), bytes) != 0 }
}

/// For a process without a window that somebody waits for: Windows may otherwise keep it on a processor's slow cores. One that works behind
/// everything else (idle priority) is left as it is. Whether it was asked for.
pub(crate) fn somebody_waits() -> bool {
    // SAFETY: a plain question about this process.
    unsafe { GetPriorityClass(GetCurrentProcess()) != IDLE_PRIORITY_CLASS && never(PROCESS_POWER_THROTTLING_EXECUTION_SPEED) }
}

/// Whether the PC runs on a battery now.
pub(crate) fn on_battery() -> Option<bool> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // SAFETY: a structure of numbers alone.
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: a plain question, with room for the answer.
    let answered = unsafe { GetSystemPowerStatus(&mut status) } != 0;
    match status.ACLineStatus {
        0 if answered => Some(true),
        1 if answered => Some(false),
        _ => None,
    }
}

/// What the process asks of Windows for as long as the game runs. On its first thread, before there is a window.
pub(super) fn process() {
    // SAFETY: plain settings of this process and this thread.
    unsafe {
        // It counts in the screen's own pixels.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // The engine paces itself with waits of a few milliseconds, which take up to sixteen unless one asks. And it is not slowed down when its
        // window is behind another. (Each by itself: older versions of Windows know only the first.)
        for what in [PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION] {
            never(what);
        }
        timeBeginPeriod(1);
    }
    near_nothing_is_nothing();
}

/// On this thread numbers too small to be written in the usual way count as zero, as in every thread of the game's on the console.
fn near_nothing_is_nothing() {
    const RESULTS: u32 = 0x8000;
    const OPERANDS: u32 = 0x0040;
    let mut control = 0u32;
    // SAFETY: the thread's own control word for such arithmetic.
    unsafe {
        std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut control, options(nostack));
        control |= RESULTS | OPERANDS;
        std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const control, options(nostack));
    }
}

struct Begins {
    routine: LPTHREAD_START_ROUTINE,
    own: *mut c_void,
}

unsafe extern "system" fn begins(at: *mut c_void) -> u32 {
    // SAFETY: made by `create` for this thread alone.
    let Begins { routine, own } = *unsafe { Box::from_raw(at.cast::<Begins>()) };
    near_nothing_is_nothing();
    // SAFETY: the engine's routine, with what it wants to have there.
    routine.map_or(0, |routine| unsafe { routine(own) })
}

/// Whether a new thread's start block is read before `CreateThread` runs (`XIAOHU_NATIVE_THREADS_READ_BEFORE=0` reverts).
fn read_before_start() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("XIAOHU_NATIVE_THREADS_READ_BEFORE").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")))
}

unsafe extern "system" fn create(
    security: *const SECURITY_ATTRIBUTES,
    stack: usize,
    routine: LPTHREAD_START_ROUTINE,
    own: *mut c_void,
    flags: u32,
    number: *mut u32,
) -> HANDLE {
    // (Before it begins: what it is given may be gone as soon as it runs.)
    // SAFETY: the program of the build this is for, and what the engine gives the thread.
    let is_for = keeps_kinds().then(|| unsafe { is_for(super::base(), routine.map_or(0, |r| r as usize), own as usize) });
    let at = Box::into_raw(Box::new(Begins { routine, own }));
    // SAFETY: as the engine asked, with ours in front.
    let start = || unsafe { CreateThread(security, stack, Some(begins), at.cast(), flags, number) };
    // SAFETY: `own` is what the engine gives the thread, which is not made yet.
    let thread = unsafe { started(super::base(), routine.map_or(0, |r| r as usize), own as usize, read_before_start(), start) };
    if let Some(is_for) = is_for.filter(|_| !thread.is_null()) {
        // SAFETY: the thread just made.
        lock(&KINDS).get_or_insert_default().insert(unsafe { GetThreadId(thread) }, is_for);
    }
    if thread.is_null() {
        // SAFETY: no thread was made to have it.
        drop(unsafe { Box::from_raw(at) });
    }
    thread
}

/// `start`s a thread and notes whether it is one that draws. When `read_before` is true, its block is read before: once it runs, the thread may change or free it.
///
/// # Safety
/// As [`draws`]; `start` gives a thread's handle, or null.
unsafe fn started(base: usize, routine: usize, own: usize, read_before: bool, start: impl FnOnce() -> HANDLE) -> HANDLE {
    let holds = HOLDS.load(Relaxed);
    let hybrid = super::cores::hybrid_on();
    // SAFETY: by contract.
    let draws_before = read_before && holds && base != 0 && unsafe { draws(base, routine, own) };
    // SAFETY: by contract.
    let main_draw_before = read_before && hybrid && base != 0 && unsafe { is_draw_thread(base, routine, own) };
    let thread = start();
    if !thread.is_null() {
        if holds {
            // SAFETY: by contract (`read_before=false` keeps the legacy post-start read).
            let is_draw = if read_before { draws_before } else { base != 0 && unsafe { draws(base, routine, own) } };
            // SAFETY: the thread just made.
            let which = unsafe { GetThreadId(thread) };
            let mut held = lock(&HELD);
            let held = held.get_or_insert_default();
            // (A number that was another thread's before is no longer that one's.)
            if is_draw && held.insert(which) {
                crate::engine::order::rank_changed();
                // SAFETY: the thread just made.
                unsafe { SetThreadPriority(thread, at_most(THREAD_PRIORITY_HIGHEST, processors())) };
                crate::engine::order::rank_changed();
                tracing::info!("threads: one that draws ({which}) stands as high as the game's other workers");
            } else if !is_draw {
                held.remove(&which);
            }
        }
        if hybrid {
            // SAFETY: by contract.
            let is_main_draw = if read_before { main_draw_before } else { base != 0 && unsafe { is_draw_thread(base, routine, own) } };
            if is_main_draw && super::cores::prefer_thread_fast(thread) {
                // SAFETY: the thread just made.
                let which = unsafe { GetThreadId(thread) };
                tracing::info!("threads: the engine's drawing thread ({which}) prefers the fast cores (hybrid placement)");
            }
        }
    }
    thread
}

/// What one of the engine's threads is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ThreadIsFor {
    /// A worker that takes jobs out of a pool's queues (`engine/jobs.rs`).
    Jobs,
    Records,
    Draws,
    /// The function it runs, from the beginning of the program.
    Other(usize),
}

/// By the thread's number, if somebody wants to know (`XIAOHU_NATIVE_PC_THREAD_TIMES=1`, `render/thread_times.rs`; or [`super::reads_waits`]).
/// A number Windows gives again is the new one's.
static KINDS: Mutex<Option<HashMap<u32, ThreadIsFor>>> = Mutex::new(None);

fn keeps_kinds() -> bool {
    static KEEPS: OnceLock<bool> = OnceLock::new();
    *KEEPS.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_THREAD_TIMES") || super::reads_waits::on())
}

/// What a thread of the engine's is for; none for ours, the driver's and Windows'.
pub(crate) fn thread_is_for(thread: u32) -> Option<ThreadIsFor> {
    lock(&KINDS).as_ref()?.get(&thread).copied()
}

/// # Safety
/// As [`draws`].
unsafe fn is_for(base: usize, routine: usize, own: usize) -> ThreadIsFor {
    // SAFETY: by contract; what begins there reads the same word.
    let what = if routine == base + BEGINS && own != 0 { unsafe { (own as *const usize).read_unaligned() } } else { routine };
    match what.wrapping_sub(base) {
        WORKS => ThreadIsFor::Jobs,
        RECORDS => ThreadIsFor::Records,
        DRAWS => ThreadIsFor::Draws,
        at => ThreadIsFor::Other(at),
    }
}

/// The engine begins all of its threads here, with a block whose first word is what the thread is for: one of the others.
const BEGINS: usize = 0x221_5EA0;
const DRAWS: usize = 0x23C_EFB0;
const RECORDS: usize = 0x43C_4140;
/// (The workers' loop: the calls in `engine/jobs.rs` lie in it.)
const WORKS: usize = 0x221_C1F0;

/// The engine's threads that draw and record are to stand as high as its workers, which spin while they wait.
static HOLDS: AtomicBool = AtomicBool::new(false);
static HELD: Mutex<Option<HashSet<u32>>> = Mutex::new(None);

/// Before the engine makes its threads. From Xiaohu Native's `recordside.rs` (GPL-3.0-or-later).
pub(crate) fn hold_render_threads(on: bool) {
    HOLDS.store(on, Relaxed);
}

/// Whether a thread that begins at `routine` with `own` is one of those: the engine begins all of its threads at one place, with a block whose first
/// word is what the thread is for.
///
/// # Safety
/// `base`: the program of the build this is for; `own`: what it gives the thread.
unsafe fn draws(base: usize, routine: usize, own: usize) -> bool {
    // SAFETY: by contract; what begins there reads the same word.
    routine == base + BEGINS && own != 0 && [DRAWS, RECORDS].contains(&unsafe { (own as *const usize).read_unaligned() }.wrapping_sub(base))
}

/// Whether a thread is specifically the single render/draw thread (`DRAWS`), not one of the parallel recording threads (`RECORDS`).
///
/// # Safety
/// As [`draws`].
unsafe fn is_draw_thread(base: usize, routine: usize, own: usize) -> bool {
    // SAFETY: by contract; what begins there reads the same word.
    routine == base + BEGINS && own != 0 && unsafe { (own as *const usize).read_unaligned() }.wrapping_sub(base) == DRAWS
}

/// The fast ones: beside slow cores the driver's threads are as short of them as without.
fn processors() -> usize {
    static PROCESSORS: OnceLock<usize> = OnceLock::new();
    *PROCESSORS.get_or_init(xiaohu_native_core::processors::fast)
}

/// How high a thread may stand where there are few processors: the engine's many threads far above the rest would leave the driver's none.
fn at_most(wish: i32, processors: usize) -> i32 {
    const FEW: usize = 12;
    if processors <= FEW && (THREAD_PRIORITY_ABOVE_NORMAL + 1..THREAD_PRIORITY_TIME_CRITICAL).contains(&wish) {
        THREAD_PRIORITY_ABOVE_NORMAL
    } else {
        wish
    }
}

/// Opt-in ceiling on title thread priorities (`XIAOHU_NATIVE_TITLE_PRIORITY_MAX`, `-1..=2`, unset = off).
/// Holds the title's spinning `HIGHEST` job threads at most at this level while keeping `TIME_CRITICAL`
/// (audio) and passing `THREAD_MODE_BACKGROUND_BEGIN`/`_END` (`0x10000`/`0x20000`) through untouched
/// (from upstream PR #1177, davetheshrew, GPL-3.0-or-later).
fn parse_priority_max(value: Option<&std::ffi::OsStr>) -> Option<i32> {
    value?.to_str()?.trim().parse::<i32>().ok().map(|n| n.clamp(-1, 2))
}

fn priority_max() -> Option<i32> {
    static MAX: OnceLock<Option<i32>> = OnceLock::new();
    *MAX.get_or_init(|| {
        let max = parse_priority_max(std::env::var_os("XIAOHU_NATIVE_TITLE_PRIORITY_MAX").as_deref());
        if let Some(n) = max {
            tracing::info!(max = n, "threads: title thread priorities capped at most (XIAOHU_NATIVE_TITLE_PRIORITY_MAX, time critical kept)");
        }
        max
    })
}

fn at_most_with(wish: i32, processors: usize, max: Option<i32>) -> i32 {
    let base = at_most(wish, processors);
    match max {
        Some(cap) if base <= THREAD_PRIORITY_HIGHEST => base.min(cap),
        _ => base,
    }
}

/// How low a thread may stand: the engine's "idle" and "lowest" ones, the one that loads the streamed world among them, are "below normal". On the
/// console they have what the rest of the game leaves of its processors. On a PC other programs and the driver's compiler stand there as well, and
/// with all processors busy such a thread stood ready for seconds and did not run. Below normal is still under every thread that works on a frame.
/// The rule is Xiaohu Native's (`xiaohu-native-hle` `placement.rs`, `title_priority`), as is `XIAOHU_NATIVE_TITLE_PRIORITIES=0`, which passes the wish on.
fn at_least_with(wish: i32, to_normal: bool) -> i32 {
    if to_normal && (THREAD_PRIORITY_IDLE..=THREAD_PRIORITY_BELOW_NORMAL).contains(&wish) {
        THREAD_PRIORITY_NORMAL
    } else if (THREAD_PRIORITY_IDLE..=THREAD_PRIORITY_LOWEST).contains(&wish) {
        THREAD_PRIORITY_BELOW_NORMAL
    } else {
        wish
    }
}

#[cfg(test)]
fn at_least(wish: i32) -> i32 {
    at_least_with(wish, false)
}

fn lifts_to_normal_for(asked: bool, usable: usize) -> bool {
    asked && xiaohu_native_core::few::is_four_threads(usable)
}

/// With four threads or fewer such a thread stands beside the workers that look for jobs, not behind them: the world's loader is one, and cars were missing
/// close by on such a PC. (`XIAOHU_NATIVE_STREAM_THREAD_NORMAL=0`: behind them, as on every other PC.)
fn lifts_to_normal() -> bool {
    static LIFT_NORMAL: OnceLock<bool> = OnceLock::new();
    *LIFT_NORMAL.get_or_init(|| {
        let asked = super::ram::on("XIAOHU_NATIVE_STREAM_THREAD_NORMAL");
        if !asked {
            return false;
        }
        let usable = xiaohu_native_core::processors::usable();
        let on = lifts_to_normal_for(asked, usable) || xiaohu_native_core::few::six_as_four();
        if on {
            tracing::info!("threads: lifting idle/lowest/below-normal title threads to normal on {usable} threads (XIAOHU_NATIVE_STREAM_THREAD_NORMAL=0: not)");
        }
        on
    })
}

fn lifts() -> bool {
    static LIFTS: OnceLock<bool> = OnceLock::new();
    *LIFTS.get_or_init(|| {
        let lifts = std::env::var_os("XIAOHU_NATIVE_TITLE_PRIORITIES").is_none_or(|value| value != "0");
        tracing::info!(lifts, "threads: the game's idle and lowest ones stand below normal (XIAOHU_NATIVE_TITLE_PRIORITIES=0: as it asks)");
        lifts
    })
}

extern "system" fn priority(thread: HANDLE, wish: i32) -> i32 {
    crate::engine::order::rank_changed();
    // SAFETY: the engine's thread.
    let done = unsafe {
        let held = HOLDS.load(Relaxed) && lock(&HELD).as_ref().is_some_and(|held| held.contains(&GetThreadId(thread)));
        let wish = if held { THREAD_PRIORITY_HIGHEST } else if lifts() { at_least_with(wish, lifts_to_normal()) } else { wish };
        SetThreadPriority(thread, at_most_with(wish, processors(), priority_max()))
    };
    crate::engine::order::rank_changed();
    done
}

/// (Windows lifts a thread that was just woken a little. The console's games do without.)
extern "system" fn boost(_process: HANDLE, _off: i32) -> i32 {
    1
}

/// The thread stays where Windows puts it.
extern "system" fn place(thread: HANDLE, _wish: *const GROUP_AFFINITY, before: *mut GROUP_AFFINITY) -> i32 {
    // SAFETY: the engine's thread, and its room for the answer.
    if before.is_null() { 1 } else { unsafe { GetThreadGroupAffinity(thread, before) } }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control() -> u32 {
        let mut control = 0u32;
        // SAFETY: as above.
        unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut control, options(nostack)) };
        control & 0x8040
    }

    #[test]
    fn a_thread_of_the_games_begins_with_its_arithmetic() {
        unsafe extern "system" fn routine(own: *mut c_void) -> u32 {
            // SAFETY: the test's own number.
            unsafe { own.cast::<u32>().write(control()) };
            41
        }
        let mut seen = 0u32;
        // SAFETY: a thread that is waited for.
        unsafe {
            let thread = create(std::ptr::null(), 0, Some(routine), (&raw mut seen).cast(), 0, std::ptr::null_mut());
            assert!(!thread.is_null());
            WaitForSingleObject(thread, INFINITE);
            let mut code = 0;
            assert!(GetExitCodeThread(thread, &mut code) != 0 && code == 41);
        }
        assert_eq!((seen, control()), (0x8040, 0));
    }

    #[test]
    fn the_threads_that_draw_are_known_by_what_they_are_for() {
        const BASE: usize = 0x1_4000_0000;
        let of = |begins: usize, what: usize| {
            let own = [BASE + what, 0];
            // SAFETY: a block of the test's.
            unsafe { draws(BASE, BASE + begins, own.as_ptr() as usize) }
        };
        assert!(of(0x221_5EA0, 0x23C_EFB0) && of(0x221_5EA0, 0x43C_4140));
        assert!(!of(0x221_5EA0, 0x221_C1F0) && !of(0x1234, 0x23C_EFB0));
        // Only the render/draw thread (not the parallel recording workers) matches `is_draw_thread`.
        let draw_only = |begins: usize, what: usize| {
            let own = [BASE + what, 0];
            // SAFETY: a block of the test's.
            unsafe { is_draw_thread(BASE, BASE + begins, own.as_ptr() as usize) }
        };
        assert!(draw_only(BEGINS, DRAWS) && !draw_only(BEGINS, RECORDS) && !draw_only(BEGINS, WORKS));
        // The same for the log. One that begins elsewhere goes by where it begins, and its block is not read.
        let is = |begins: usize, what: usize| {
            let own = [BASE + what, 0];
            // SAFETY: a block of the test's.
            unsafe { is_for(BASE, BASE + begins, own.as_ptr() as usize) }
        };
        use ThreadIsFor::*;
        assert_eq!([WORKS, RECORDS, DRAWS, 0x5678].map(|what| is(BEGINS, what)), [Jobs, Records, Draws, Other(0x5678)]);
        assert_eq!(is(0x1234, RECORDS), Other(0x1234));
        // SAFETY: nothing is read of a block that is not there.
        assert_eq!(unsafe { is_for(BASE, BASE + BEGINS, 0) }, Other(BEGINS));
    }

    #[test]
    fn few_processors_hold_priorities_down() {
        let all = [-15, -1, 0, 1, 2, 15];
        assert_eq!(all.map(|wish| at_most(wish, 8)), [-15, -1, 0, 1, 1, 15]);
        assert_eq!(all.map(|wish| at_most(wish, 16)), all);
    }

    #[test]
    fn priority_max_caps_title_threads_and_keeps_time_critical_and_background_modes() {
        let all = [-15, -2, -1, 0, 1, 2, 15, 0x10000, 0x20000];
        assert_eq!(all.map(|wish| at_most_with(wish, 16, None)), all);
        assert_eq!(all.map(|wish| at_most_with(wish, 16, Some(0))), [-15, -2, -1, 0, 0, 0, 15, 0x10000, 0x20000]);
        assert_eq!(all.map(|wish| at_most_with(wish, 16, Some(1))), [-15, -2, -1, 0, 1, 1, 15, 0x10000, 0x20000]);
        assert_eq!(all.map(|wish| at_most_with(wish, 16, Some(-1))), [-15, -2, -1, -1, -1, -1, 15, 0x10000, 0x20000]);
        assert_eq!(parse_priority_max(None), None);
        assert_eq!(parse_priority_max(Some(std::ffi::OsStr::new("0"))), Some(0));
        assert_eq!(parse_priority_max(Some(std::ffi::OsStr::new(" 2 "))), Some(2));
        assert_eq!(parse_priority_max(Some(std::ffi::OsStr::new("9"))), Some(2));
        assert_eq!(parse_priority_max(Some(std::ffi::OsStr::new("-9"))), Some(-1));
        assert_eq!(parse_priority_max(Some(std::ffi::OsStr::new("x"))), None);
    }

    #[test]
    fn a_thread_that_asks_for_idle_stands_below_normal() {
        assert_eq!([-15, -2, -1, 0, 1, 2, 15].map(at_least), [-1, -1, -1, 0, 1, 2, 15]);
        // What Windows is told, on a thread of the test's.
        let stands = |wish| {
            std::thread::spawn(move || {
                // SAFETY: the thread's own handle.
                unsafe {
                    assert!(priority(GetCurrentThread(), wish) != 0);
                    GetThreadPriority(GetCurrentThread())
                }
            })
            .join()
            .unwrap()
        };
        assert_eq!([THREAD_PRIORITY_IDLE, THREAD_PRIORITY_LOWEST, THREAD_PRIORITY_NORMAL].map(stands), [-1, -1, 0]);
    }

    #[test]
    fn low_threads_lift_to_normal_on_four_threads_only() {
        // With more, whatever the switch says, each wish becomes what it did before there was one.
        for wish in -15..=15 {
            let before = if (-15..=-2).contains(&wish) { -1 } else { wish };
            for (asked, usable) in [(true, 5), (true, 6), (true, 8), (true, 12), (true, 16), (true, 32), (false, 4)] {
                assert_eq!(at_least_with(wish, lifts_to_normal_for(asked, usable)), before, "{wish}, {usable}");
            }
        }
        if std::env::var_os("XIAOHU_NATIVE_STREAM_THREAD_NORMAL").is_none() {
            assert_eq!(lifts_to_normal(), xiaohu_native_core::few::four_threads());
        }
        assert_eq!([-15, -2, -1, 0, 1, 2, 15].map(|w| at_least_with(w, true)), [0, 0, 0, 0, 1, 2, 15]);
        assert_eq!([-15, -2, -1, 0, 1, 2, 15].map(|w| at_least_with(w, false)), [-1, -1, -1, 0, 1, 2, 15]);
        assert!(lifts_to_normal_for(true, 4) && lifts_to_normal_for(true, 2));
        assert!(!lifts_to_normal_for(false, 4) && !lifts_to_normal_for(true, 5) && !lifts_to_normal_for(true, 6) && !lifts_to_normal_for(true, 8));
    }

    #[test]
    fn places_are_asked_for_and_not_taken() {
        // SAFETY: this thread, and room for the answer.
        unsafe {
            let (mut now, mut before): (GROUP_AFFINITY, GROUP_AFFINITY) = (std::mem::zeroed(), std::mem::zeroed());
            let wish = GROUP_AFFINITY { Mask: 1, Group: 0, Reserved: [0; 3] };
            assert_eq!(place(GetCurrentThread(), &wish, &mut before), 1);
            assert!(GetThreadGroupAffinity(GetCurrentThread(), &mut now) != 0);
            assert!(before.Mask == now.Mask && now.Mask.count_ones() > 1);
        }
    }

    #[test]
    fn a_process_somebody_waits_for_is_not_slowed_down() {
        // SAFETY: a plain question about this process.
        let behind_everything = unsafe { GetPriorityClass(GetCurrentProcess()) } == IDLE_PRIORITY_CLASS;
        // (The tests may run at that priority themselves: then nothing is asked for.)
        assert_eq!(somebody_waits(), !behind_everything);
        assert!(never(PROCESS_POWER_THROTTLING_EXECUTION_SPEED));
        let mut state = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: 0, StateMask: 0 };
        let bytes = size_of_val(&state) as u32;
        // SAFETY: a plain question about this process.
        let said = unsafe { GetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, (&raw mut state).cast(), bytes) };
        assert!(said != 0 && state.ControlMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0);
        assert_eq!(state.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0);
    }

    #[test]
    fn a_thread_is_judged_before_it_starts_and_an_old_number_is_forgotten() {
        use std::os::windows::io::AsRawHandle;
        const BASE: usize = 0x1000_0000;
        if std::env::var_os("XIAOHU_NATIVE_THREADS_READ_BEFORE").is_none() {
            assert!(read_before_start());
        }
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || wait.recv());
        let handle: HANDLE = thread.as_raw_handle().cast();
        // SAFETY: a live thread.
        let which = unsafe { GetThreadId(handle) };
        let held = || lock(&HELD).as_ref().is_some_and(|held| held.contains(&which));
        let mut word = BASE + 0x23C_EFB0;
        let own = &raw mut word;
        let before = HOLDS.swap(true, Relaxed);
        // The thread changed its block before anyone here went on.
        let start = || {
            // SAFETY: `word` outlives the test's calls.
            unsafe { own.write(0) };
            handle
        };
        // SAFETY: the block is the word above, the handle a live thread's.
        unsafe { started(BASE, BASE + 0x221_5EA0, own as usize, true, start) };
        assert!(held());
        // SAFETY: as above; the number is now that of a thread which does not draw.
        unsafe { started(BASE, BASE + 0x221_5EA0, own as usize, true, || handle) };
        assert!(!held());
        HOLDS.store(before, Relaxed);
        done.send(()).unwrap();
        thread.join().unwrap().unwrap();
    }
}
