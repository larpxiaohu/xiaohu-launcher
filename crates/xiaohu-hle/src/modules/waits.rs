//! The title's `Sleep`, `SleepEx`, and `SwitchToThread`, passed to the host
//! with `Sleep`'s call site noted for frame-wait diagnostics
//! (`xiaohu_gpu::framewaits`), plus opt-in adaptive high-resolution spin-yield
//! backoff (`VICTORY_HLE_FAST=1` / `VICTORY_SPIN_BACKOFF=1` /
//! `XIAOHU_SPIN_BACKOFF=1`, strictly off when unset).
//!
//! When spin backoff is enabled:
//! - Preserves a 20-second startup pass-through window so early init DAG
//!   workers never experience timer skew.
//! - Never delays `THREAD_PRIORITY_TIME_CRITICAL` (`15`, audio) threads,
//!   caching the thread's priority against a shared epoch bumped by
//!   `kernel::SetThreadPriority`.
//! - Gives short handoff spins the full 8-yield / 150 us grace period before
//!   escalating to 150 us -> 400 us `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`
//!   ticks, slashing busy-spin CPU wattage and SMT contention while preserving
//!   sub-millisecond wake-up latency and Win32 `GetLastError()`.
//!
//! The optional `XIAOHU_WAIT_SPIN_US` (alias `VICTORY_WAIT_SPIN_US`) setting
//! lets all title-imported non-alertable single-object waits poll briefly
//! before blocking; it has no caller-RVA filter. It is off by default; see the
//! FAQ before enabling it.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::hint::spin_loop;
use std::marker::PhantomData;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, SetLastError, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThread,
    GetThreadPriority, INFINITE, SetWaitableTimerEx, TIMER_ALL_ACCESS,
    WaitForMultipleObjects as host_wait_for_multiple_objects,
    WaitForSingleObject as host_wait_for_single_object,
    WaitForSingleObjectEx as host_wait_for_single_object_ex,
};
use xiaohu_core::config::parse_saturating_u128;
use crate::modules::files::host;
use crate::{HleModule, hle_export, runtime};

/// Bumped whenever `kernel::SetThreadPriority` succeeds so per-thread
/// `TIME_CRITICAL` priority caches stay exact with zero locking.
static PRIORITY_EPOCH: AtomicU64 = AtomicU64::new(1);

#[inline]
pub(crate) fn priority_epoch() -> u64 {
    PRIORITY_EPOCH.load(Ordering::Acquire)
}

#[inline]
pub(crate) fn bump_priority_epoch() {
    PRIORITY_EPOCH.fetch_add(1, Ordering::Release);
}

fn spin_backoff_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("XIAOHU_SPIN_BACKOFF")
            .or_else(|| std::env::var_os("VICTORY_SPIN_BACKOFF"))
            .map_or_else(
                || std::env::var_os("VICTORY_HLE_FAST").is_some_and(|v| v == "1"),
                |v| v == "1",
            );
        if on {
            tracing::info!(
                "Xiaohu adaptive spin-yield backoff enabled (Sleep(0)/SleepEx(0,0)/SwitchToThread)"
            );
        }
        on
    })
}

const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
const STARTUP_BYPASS: Duration = Duration::from_secs(20);
const RESET_GAP: Duration = Duration::from_micros(64);
const MIN_STREAK: u32 = 8;
const PHASE1_AT: Duration = Duration::from_micros(150);
const PHASE2_AT: Duration = Duration::from_micros(500);
const PHASE1_WAIT_100NS: i64 = -1_500; // 150 us relative
const PHASE2_WAIT_100NS: i64 = -4_000; // 400 us relative

static STARTUP_AT: OnceLock<Instant> = OnceLock::new();

#[inline]
fn in_startup_window(now: Instant, startup: Instant) -> bool {
    now.saturating_duration_since(startup) < STARTUP_BYPASS
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Yield,
    HighResWait(i64),
}

struct BackoffState {
    last_yield: Option<Instant>,
    streak_start: Instant,
    streak: u32,
    priority_epoch: u64,
    time_critical: bool,
}

impl BackoffState {
    fn new(now: Instant) -> Self {
        Self {
            last_yield: None,
            streak_start: now,
            streak: 0,
            priority_epoch: 0,
            time_critical: false,
        }
    }

    #[inline]
    fn decide_with_startup(
        &mut self,
        now: Instant,
        is_time_critical: bool,
        in_startup: bool,
    ) -> Action {
        if is_time_critical || in_startup {
            self.last_yield = None;
            self.streak = 0;
            self.streak_start = now;
            return Action::Yield;
        }
        match self.last_yield {
            Some(prev) if now.saturating_duration_since(prev) <= RESET_GAP => {
                self.streak = self.streak.saturating_add(1);
            }
            _ => {
                self.streak = 1;
                self.streak_start = now;
            }
        }
        self.last_yield = Some(now);
        if self.streak < MIN_STREAK {
            return Action::Yield;
        }
        let elapsed = now.saturating_duration_since(self.streak_start);
        if elapsed < PHASE1_AT {
            Action::Yield
        } else if elapsed < PHASE2_AT {
            Action::HighResWait(PHASE1_WAIT_100NS)
        } else {
            Action::HighResWait(PHASE2_WAIT_100NS)
        }
    }

    #[inline]
    fn finish_wait(&mut self, after: Instant) {
        self.last_yield = Some(after);
    }
}

struct ThreadSpin {
    state: BackoffState,
    timer: HANDLE,
    timer_checked: bool,
}

impl ThreadSpin {
    fn new() -> Self {
        Self {
            state: BackoffState::new(Instant::now()),
            timer: std::ptr::null_mut(),
            timer_checked: false,
        }
    }

    #[inline]
    fn is_time_critical(&mut self) -> bool {
        let epoch = priority_epoch();
        if self.state.priority_epoch != epoch {
            // SAFETY: querying the calling thread's own priority.
            let prio = unsafe { GetThreadPriority(GetCurrentThread()) };
            self.state.time_critical = prio == THREAD_PRIORITY_TIME_CRITICAL;
            self.state.priority_epoch = epoch;
        }
        self.state.time_critical
    }

    fn wait_high_res(&mut self, due_100ns: i64) -> bool {
        // SAFETY: plain TEB last-error save/restore.
        let saved_err = unsafe { GetLastError() };
        if !self.timer_checked {
            self.timer_checked = true;
            // SAFETY: unnamed high-resolution waitable timer owned by this thread.
            self.timer = unsafe {
                CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            };
        }
        let waited = if !self.timer.is_null() {
            // SAFETY: valid timer handle and stack `due_100ns`; no completion routine.
            let ok = unsafe {
                SetWaitableTimerEx(
                    self.timer,
                    &due_100ns,
                    0,
                    None,
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                )
            };
            if ok != 0 {
                // SAFETY: waiting on our own thread-local timer.
                unsafe { host_wait_for_single_object(self.timer, INFINITE) };
                true
            } else {
                false
            }
        } else {
            false
        };
        // SAFETY: restore caller's Win32 last-error code.
        unsafe { SetLastError(saved_err) };
        waited
    }
}

impl Drop for ThreadSpin {
    fn drop(&mut self) {
        if !self.timer.is_null() {
            // SAFETY: handle created by `CreateWaitableTimerExW` for this thread alone.
            unsafe { CloseHandle(self.timer) };
            self.timer = std::ptr::null_mut();
        }
    }
}

thread_local! {
    static TLS_SPIN: RefCell<ThreadSpin> = RefCell::new(ThreadSpin::new());
}

fn maybe_backoff() -> bool {
    if !spin_backoff_enabled() {
        return false;
    }
    let now = Instant::now();
    if in_startup_window(now, *STARTUP_AT.get_or_init(Instant::now)) {
        return false;
    }
    TLS_SPIN
        .try_with(|cell| {
            let Ok(mut tls) = cell.try_borrow_mut() else {
                return false;
            };
            let tc = tls.is_time_critical();
            match tls.state.decide_with_startup(now, tc, false) {
                Action::Yield => false,
                Action::HighResWait(due_100ns) => {
                    let ok = tls.wait_high_res(due_100ns);
                    if ok {
                        tls.state.finish_wait(Instant::now());
                    }
                    ok
                }
            }
        })
        .unwrap_or(false)
}

/// The nap of [`load_poll`]: asked for 250 us, Windows gives about 520.
const LOAD_POLL_100NS: i64 = -2_500;

/// `Sleep(ms)` of one of the title's loading polls (`apps/xiaohu` `load_polls`): with `short` a
/// sleep of 1 or 2 ms (which takes about 2 and 3) becomes a high-resolution nap of about half a
/// millisecond; any other sleep, or a thread that gets no such timer, is as it was.
pub fn load_poll(ms: u32, short: bool) {
    let napped = short
        && matches!(ms, 1 | 2)
        && TLS_SPIN
            .try_with(|cell| cell.try_borrow_mut().is_ok_and(|mut tls| tls.wait_high_res(LOAD_POLL_100NS)))
            .unwrap_or(false);
    if !napped {
        // SAFETY: the title's own sleep, on its own thread.
        unsafe { windows_sys::Win32::System::Threading::Sleep(ms) };
    }
}

const PACER_SAMPLE_AT: u32 = 100;
const PACER_PROMOTE_AT: u32 = 600;
const PACER_MAX_BUSY_PERCENT: u64 = 30;
const MAX_PACER_THREADS: u32 = 3;

thread_local! {
    /// This thread's `1..=2 ms` sleep count, CPU time snapshot, and timestamp
    /// recorded at sleep [`PACER_SAMPLE_AT`].
    static SHORT: std::cell::Cell<(u32, u64, Option<Instant>)> =
        const { std::cell::Cell::new((0, 0, None)) };
}

/// Lifetime count of short-sleep audio pacer threads promoted to `"Pro Audio"`
/// (capped at [`MAX_PACER_THREADS`] per process).
static PACERS: AtomicU32 = AtomicU32::new(0);

/// Atomically claims one pacer promotion slot without exceeding `limit`.
fn try_claim_pacer_slot(counter: &AtomicU32, limit: u32) -> bool {
    counter
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < limit).then_some(n + 1))
        .is_ok()
}

/// Computes `(cpu_delta * 100) / wall` in 100 ns units using `u128` to prevent
/// multiplication overflow, returning `None` when elapsed wall time is zero.
fn pacer_busy_percent(cpu_delta_100ns: u64, wall_100ns: u64) -> Option<u64> {
    if wall_100ns == 0 {
        return None;
    }
    let pct = (u128::from(cpu_delta_100ns) * 100) / u128::from(wall_100ns);
    Some(u64::try_from(pct).unwrap_or(u64::MAX))
}

/// Calling thread's kernel + user processor time in 100 ns units (`None` on OS error).
#[cfg(windows)]
fn thread_cpu() -> Option<u64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut made, mut ended, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: `GetCurrentThread()` is valid on the calling thread and points to initialized outputs.
    if unsafe { GetThreadTimes(GetCurrentThread(), &mut made, &mut ended, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Some(ticks(kernel).saturating_add(ticks(user)))
}

#[cfg(not(windows))]
fn thread_cpu() -> Option<u64> {
    None
}

/// Detects low-CPU audio timer threads that repeatedly sleep `1..=2 ms` and
/// promotes up to [`MAX_PACER_THREADS`] into `"Pro Audio"` MMCSS (`XIAOHU_SOUND_THREADS=0` disables).
fn pacer() {
    let (n, cpu, at) = SHORT.get();
    if n >= PACER_PROMOTE_AT {
        return;
    }
    let n = n + 1;
    if n == PACER_SAMPLE_AT {
        if let Some(cpu_start) = thread_cpu() {
            SHORT.set((n, cpu_start, Some(Instant::now())));
        } else {
            SHORT.set((PACER_PROMOTE_AT, 0, None));
        }
        return;
    }
    if n < PACER_PROMOTE_AT {
        SHORT.set((n, cpu, at));
        return;
    }
    SHORT.set((PACER_PROMOTE_AT, 0, None));
    if !super::audio::sound_threads() {
        return;
    }
    let (Some(at), Some(cpu_now)) = (at, thread_cpu()) else {
        return;
    };
    let wall_100ns = u64::try_from(at.elapsed().as_nanos() / 100).unwrap_or(u64::MAX);
    let Some(busy) = pacer_busy_percent(cpu_now.saturating_sub(cpu), wall_100ns) else {
        return;
    };
    let mut class = false;
    if busy < PACER_MAX_BUSY_PERCENT && try_claim_pacer_slot(&PACERS, MAX_PACER_THREADS) {
        if super::audio::register_sound_thread() {
            class = true;
        } else {
            PACERS.fetch_sub(1, Ordering::AcqRel);
        }
    }
    #[cfg(windows)]
    // SAFETY: queries the calling thread's OS id.
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    #[cfg(not(windows))]
    let thread = 0u32;
    tracing::info!(
        thread,
        busy_percent = busy,
        class,
        "a thread of the title sleeps 1 and 2 ms over and over (sound class if `class`)"
    );
}

/// `Sleep(ms)`: the return address is the place, and it is on the stack
/// only here, before any frame of ours.
#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

/// `XIAOHU_WAITS_FAST` (or `VICTORY_WAITS_FAST`, default ON): cache the
/// `(XIAOHU_CARD_TIMES, XIAOHU_SPIN_BACKOFF)` mode in a single relaxed atomic
/// byte so `Sleep`/`SleepEx`/`SwitchToThread` skip `main_image()` and
/// cross-crate `framewaits::title_sleep` when both are off.
#[inline]
fn waits_fast_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_WAITS_FAST")
            .or_else(|_| std::env::var("VICTORY_WAITS_FAST"))
            .ok();
        !matches!(
            val.as_deref().map(str::trim),
            Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO")
        )
    })
}

const SLEEP_MODE_UNINIT: u8 = 0;
const SLEEP_MODE_DIRECT: u8 = 1;
const SLEEP_MODE_BACKOFF: u8 = 2;
const SLEEP_MODE_TIMED: u8 = 3;
const SLEEP_MODE_HITCH: u8 = 4;

static SLEEP_FAST_MODE: AtomicU8 = AtomicU8::new(SLEEP_MODE_UNINIT);

#[cold]
#[inline(never)]
fn init_sleep_fast_mode() -> u8 {
    let mode = if !waits_fast_enabled() {
        SLEEP_MODE_TIMED
    } else {
        // Probe `framewaits::title_sleep` once to see if `XIAOHU_CARD_TIMES` is off.
        // Uses `cardzones::times()` so `XIAOHU_CARD_TIMES=full` is accepted without warning.
        if xiaohu_gpu::cardzones::times() || super::audio::sound_threads() {
            SLEEP_MODE_TIMED
        } else if xiaohu_gpu::hitch_waits() {
            SLEEP_MODE_HITCH
        } else if spin_backoff_enabled() {
            SLEEP_MODE_BACKOFF
        } else {
            SLEEP_MODE_DIRECT
        }
    };
    SLEEP_FAST_MODE.store(mode, Ordering::Release);
    mode
}

#[inline(always)]
fn sleep_fast_mode() -> u8 {
    let m = SLEEP_FAST_MODE.load(Ordering::Relaxed);
    if m != SLEEP_MODE_UNINIT {
        m
    } else {
        init_sleep_fast_mode()
    }
}

/// Offset of `caller` into the title's main image, or `0` if outside/unknown.
#[inline]
fn caller_rva(caller: usize) -> usize {
    const MAX_TITLE_IMAGE_SPAN: usize = 512 << 20;
    let Some(base) = runtime::main_image() else {
        return 0;
    };
    match caller.checked_sub(base) {
        Some(rva) if rva < MAX_TITLE_IMAGE_SPAN => rva,
        _ => 0,
    }
}

/// Captures the title caller's RVA for 4+/5-argument wait hooks, invoked only
/// when a blocking wait beats the current frame's longest wait.
#[cold]
#[inline(never)]
fn capture_caller_rva() -> usize {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;

    const MAX_TITLE_IMAGE_SPAN: usize = 512 << 20;
    let Some(base) = runtime::main_image() else {
        return 0;
    };
    // SAFETY: plain TEB last-error preservation.
    let saved_err = unsafe { GetLastError() };
    let mut frames = [std::ptr::null_mut(); 4];
    // SAFETY: writes at most `frames.len()` return addresses into stack array.
    let n = unsafe {
        RtlCaptureStackBackTrace(
            1,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    };
    // SAFETY: restore caller's Win32 last-error.
    unsafe { SetLastError(saved_err) };
    for &frame in &frames[..usize::from(n)] {
        let addr = frame as usize;
        if let Some(rva) = addr.checked_sub(base)
            && rva < MAX_TITLE_IMAGE_SPAN
        {
            return rva;
        }
    }
    0
}

#[inline]
fn capture_rva_if_longest(elapsed: Duration) -> usize {
    let ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
    if xiaohu_gpu::hitch_waits_might_be_longest(ns) {
        capture_caller_rva()
    } else {
        0
    }
}

/// Armed return-address RVA of a `Sleep(0)` inside a subrender recording task
/// that should return immediately (`XIAOHU_SUBRENDER_SKIP_YIELD`); 0 = off.
static TASK_YIELD_PLACE: AtomicUsize = AtomicUsize::new(0);
static TASK_YIELDS_SKIPPED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// True while the current thread is executing inside a subrender recording task.
    static IN_RECORDING_TASK: Cell<bool> = const { Cell::new(false) };
}

/// Arms (or disarms when `place == 0`) immediate return for `Sleep(0)` calls
/// whose return address matches `place` while inside a [`RecordingTask`].
pub fn skip_task_yield_at(place: usize) {
    TASK_YIELD_PLACE.store(place, Ordering::Release);
}

/// Total number of recording-task `Sleep(0)` calls skipped so far.
pub fn task_yields_skipped() -> u64 {
    TASK_YIELDS_SKIPPED.load(Ordering::Relaxed)
}

/// RAII scope marking the current thread as inside a subrender recording task.
pub struct RecordingTask {
    prev: bool,
    _not_send: PhantomData<*const ()>,
}

impl RecordingTask {
    #[inline]
    pub fn enter() -> Self {
        Self {
            prev: IN_RECORDING_TASK.replace(true),
            _not_send: PhantomData,
        }
    }
}

impl Drop for RecordingTask {
    #[inline]
    fn drop(&mut self) {
        IN_RECORDING_TASK.set(self.prev);
    }
}

#[inline]
fn is_task_yield(ms: u32, place: usize, armed: usize, in_task: bool) -> bool {
    ms == 0 && armed != 0 && place == armed && in_task
}

#[inline]
fn skip_task_yield_at_place(ms: u32, place: usize) -> bool {
    let armed = TASK_YIELD_PLACE.load(Ordering::Acquire);
    if !is_task_yield(ms, place, armed, IN_RECORDING_TASK.get()) {
        return false;
    }
    let skipped = TASK_YIELDS_SKIPPED.fetch_add(1, Ordering::Relaxed) + 1;
    if skipped == 1 || (skipped >= 4096 && skipped.is_power_of_two()) {
        tracing::info!(
            place = format_args!("title+{place:#x}"),
            skipped,
            "waits: skipped recording-task Sleep(0) yield (XIAOHU_SUBRENDER_SKIP_YIELD)"
        );
    }
    true
}

#[inline]
fn maybe_skip_task_yield(ms: u32, caller: usize) -> bool {
    if ms != 0 {
        return false;
    }
    if TASK_YIELD_PLACE.load(Ordering::Relaxed) == 0 || !IN_RECORDING_TASK.get() {
        return false;
    }
    skip_task_yield_at_place(ms, caller_rva(caller))
}

/// Where the title gives its processor away once and goes on, without waiting for
/// anything: the return addresses behind its calls of `0x11fa20`, which claims a
/// phase's flag and ends in `Sleep(0)`. One is in the update thread's phase
/// (`0x32b59a8`) and one in a recording task (`0x986b03`), each once a frame; the
/// other two run while loading. Its loops around `Sleep(0)` are not among them.
pub const ONE_SHOT_YIELDS: [usize; 4] = [0x0098_6B03, 0x0225_7C38, 0x032B_59A8, 0x04FD_1BB7];

/// `XIAOHU_KEEP_ONE_SHOT_YIELD`, once the image's bytes have been compared.
static ONE_SHOT_ARMED: AtomicBool = AtomicBool::new(false);
static ONE_SHOT_SKIPPED: AtomicU64 = AtomicU64::new(0);

/// From now on the title's [`ONE_SHOT_YIELDS`] return at once. On a PC with a free
/// processor they do so anyway (1 to 2 us). With every processor taken, `Sleep(0)`
/// hands ours to whatever program is waiting, whatever its priority, for up to a
/// time slice, in the middle of the frame.
pub fn keep_one_shot_yields() {
    ONE_SHOT_ARMED.store(true, Ordering::Release);
}

#[inline]
fn is_one_shot_yield(ms: u32, place: usize) -> bool {
    ms == 0 && ONE_SHOT_YIELDS.contains(&place)
}

#[inline]
fn skip_one_shot_yield(ms: u32, caller: usize) -> bool {
    if ms != 0 || !ONE_SHOT_ARMED.load(Ordering::Relaxed) || !is_one_shot_yield(ms, caller_rva(caller)) {
        return false;
    }
    let skipped = ONE_SHOT_SKIPPED.fetch_add(1, Ordering::Relaxed) + 1;
    if skipped == 1 || (skipped >= 4096 && skipped.is_power_of_two()) {
        tracing::info!(skipped, "waits: the title's one-shot Sleep(0) returned at once (XIAOHU_KEEP_ONE_SHOT_YIELD)");
    }
    true
}

/// `Sleep(ms)` called from `caller`.
extern "system" fn sleep_from(ms: u32, caller: usize) {
    if skip_one_shot_yield(ms, caller) {
        return;
    }
    if maybe_skip_task_yield(ms, caller) {
        return;
    }
    match sleep_fast_mode() {
        SLEEP_MODE_DIRECT => {
            // SAFETY: plain wait; neither `XIAOHU_CARD_TIMES` nor spin backoff is enabled.
            unsafe { windows_sys::Win32::System::Threading::Sleep(ms) };
            return;
        }
        SLEEP_MODE_BACKOFF => {
            if ms == 0 && maybe_backoff() {
                return;
            }
            // SAFETY: plain wait; `XIAOHU_CARD_TIMES` is off.
            unsafe { windows_sys::Win32::System::Threading::Sleep(ms) };
            return;
        }
        SLEEP_MODE_HITCH => {
            let t0 = Instant::now();
            if !(ms == 0 && maybe_backoff()) {
                // SAFETY: plain wait; `XIAOHU_CARD_TIMES` is off.
                unsafe { windows_sys::Win32::System::Threading::Sleep(ms) };
            }
            xiaohu_gpu::hitch_wait_record(
                xiaohu_gpu::WaitKind::Sleep,
                xiaohu_gpu::WaitSignaller::Unknown,
                ms as usize,
                caller_rva(caller),
                t0.elapsed(),
            );
            return;
        }
        _ => {}
    }
    // An offset past the image's end is a caller above the title, and
    // reads as one.
    let place = runtime::main_image()
        .and_then(|base| caller.checked_sub(base))
        .unwrap_or(0);
    if (1..=2).contains(&ms) && super::audio::sound_threads() {
        pacer();
    }
    let record_hitch = xiaohu_gpu::hitch_waits();
    xiaohu_gpu::framewaits::title_sleep(place, ms, || {
        let t0 = record_hitch.then(Instant::now);
        if !(ms == 0 && maybe_backoff()) {
            // SAFETY: plain wait.
            unsafe { windows_sys::Win32::System::Threading::Sleep(ms) };
        }
        if let Some(t0) = t0 {
            xiaohu_gpu::hitch_wait_record(
                xiaohu_gpu::WaitKind::Sleep,
                xiaohu_gpu::WaitSignaller::Unknown,
                ms as usize,
                caller_rva(caller),
                t0.elapsed(),
            );
        }
    });
}

/// `SleepEx(ms, alertable)`: passes through unchanged unless opt-in spin
/// backoff or `XIAOHU_HITCH_WAITS` is active.
#[unsafe(naked)]
pub extern "system" fn SleepEx(_ms: u32, _alertable: i32) -> u32 {
    core::arch::naked_asm!("mov r8, [rsp]", "jmp {from}", from = sym sleep_ex_from)
}

extern "system" fn sleep_ex_from(ms: u32, alertable: i32, caller: usize) -> u32 {
    match sleep_fast_mode() {
        SLEEP_MODE_DIRECT => {
            // SAFETY: forwarding the title's arguments unchanged.
            unsafe { windows_sys::Win32::System::Threading::SleepEx(ms, alertable) }
        }
        SLEEP_MODE_HITCH => {
            let t0 = Instant::now();
            let res = if ms == 0 && alertable == 0 && maybe_backoff() {
                0
            } else {
                // SAFETY: forwarding the title's arguments unchanged.
                unsafe { windows_sys::Win32::System::Threading::SleepEx(ms, alertable) }
            };
            xiaohu_gpu::hitch_wait_record(
                xiaohu_gpu::WaitKind::Sleep,
                xiaohu_gpu::WaitSignaller::Unknown,
                ms as usize,
                caller_rva(caller),
                t0.elapsed(),
            );
            res
        }
        _ => {
            let t0 = xiaohu_gpu::hitch_waits().then(Instant::now);
            let res = if ms == 0 && alertable == 0 && maybe_backoff() {
                0
            } else {
                // SAFETY: forwarding the title's arguments unchanged.
                unsafe { windows_sys::Win32::System::Threading::SleepEx(ms, alertable) }
            };
            if let Some(t0) = t0 {
                xiaohu_gpu::hitch_wait_record(
                    xiaohu_gpu::WaitKind::Sleep,
                    xiaohu_gpu::WaitSignaller::Unknown,
                    ms as usize,
                    caller_rva(caller),
                    t0.elapsed(),
                );
            }
            res
        }
    }
}

/// `SwitchToThread()`: passes through unchanged unless opt-in spin backoff or
/// `XIAOHU_HITCH_WAITS` is active.
#[unsafe(naked)]
pub extern "system" fn SwitchToThread() -> i32 {
    core::arch::naked_asm!("mov rcx, [rsp]", "jmp {from}", from = sym switch_to_thread_from)
}

extern "system" fn switch_to_thread_from(caller: usize) -> i32 {
    match sleep_fast_mode() {
        SLEEP_MODE_DIRECT => {
            // SAFETY: plain yield on the calling thread.
            unsafe { windows_sys::Win32::System::Threading::SwitchToThread() }
        }
        SLEEP_MODE_HITCH => {
            let t0 = Instant::now();
            let res = if maybe_backoff() {
                1
            } else {
                // SAFETY: plain yield on the calling thread.
                unsafe { windows_sys::Win32::System::Threading::SwitchToThread() }
            };
            xiaohu_gpu::hitch_wait_record(
                xiaohu_gpu::WaitKind::Sleep,
                xiaohu_gpu::WaitSignaller::Unknown,
                0,
                caller_rva(caller),
                t0.elapsed(),
            );
            res
        }
        _ => {
            let t0 = xiaohu_gpu::hitch_waits().then(Instant::now);
            let res = if maybe_backoff() {
                1
            } else {
                // SAFETY: plain yield on the calling thread.
                unsafe { windows_sys::Win32::System::Threading::SwitchToThread() }
            };
            if let Some(t0) = t0 {
                xiaohu_gpu::hitch_wait_record(
                    xiaohu_gpu::WaitKind::Sleep,
                    xiaohu_gpu::WaitSignaller::Unknown,
                    0,
                    caller_rva(caller),
                    t0.elapsed(),
                );
            }
            res
        }
    }
}

/// Maximum spin window accepted from the environment. Longer windows
/// have already shown diminishing returns and can steal time from workers.
const MAX_WAIT_SPIN_US: u32 = 200;

/// Poll cadence while the title's wait is in its short spin window.
const WAIT_POLL_INTERVAL: Duration = Duration::from_micros(1);

/// Parse the opt-in spin window, keeping malformed values and unset values off.
/// Parsed saturating (see [`xiaohu_core::config::parse_saturating_u128`]) so a
/// value past `u32::MAX` -- or past `u128::MAX` -- clamps to the cap like
/// any other too-large value, instead of failing to parse and reading as
/// off. The cap is applied before narrowing to `u32`.
fn parse_wait_spin_us(raw: Option<&str>) -> u32 {
    let parsed = raw.and_then(parse_saturating_u128).unwrap_or(0);
    parsed.min(u128::from(MAX_WAIT_SPIN_US)) as u32
}

/// The spin window is fixed at module initialization, before title imports are resolved.
fn wait_spin_us() -> u32 {
    static SPIN_US: OnceLock<u32> = OnceLock::new();
    *SPIN_US.get_or_init(|| {
        let raw = std::env::var("XIAOHU_WAIT_SPIN_US")
            .or_else(|_| std::env::var("VICTORY_WAIT_SPIN_US"))
            .ok();
        let requested = raw.as_deref().and_then(parse_saturating_u128);
        let spin_us = parse_wait_spin_us(raw.as_deref());

        if let Some(requested) = requested {
            if requested > u128::from(MAX_WAIT_SPIN_US) {
                tracing::warn!(
                    requested_us = requested.min(u128::from(u64::MAX)) as u64,
                    max_us = MAX_WAIT_SPIN_US,
                    "XIAOHU_WAIT_SPIN_US was clamped"
                );
            }
        } else if raw.is_some() {
            tracing::warn!("invalid XIAOHU_WAIT_SPIN_US; wait polling remains disabled");
        }

        if spin_us != 0 {
            tracing::info!(
                spin_us,
                "opt-in title wait polling enabled (non-alertable single-object waits)"
            );
        }
        spin_us
    })
}

/// Poll a waitable object briefly before making the requested blocking wait.
///
/// A zero-timeout wait is not a peek: if the object is signaled, the call
/// performs the normal acquisition/auto-reset and that result belongs to
/// the caller. Only WAIT_TIMEOUT is safe to retry. If the object is signaled
/// after the last poll, it remains signaled for the final blocking wait.
///
/// A finite timeout can be extended by the spin window plus one in-flight poll;
/// INFINITE remains infinite because internal WAIT_TIMEOUT results are never returned.
#[inline]
fn wait_with_spin(timeout_ms: u32, spin_us: u32, mut wait: impl FnMut(u32) -> u32) -> u32 {
    if timeout_ms == 0 || spin_us == 0 {
        return wait(timeout_ms);
    }

    let deadline = Instant::now() + Duration::from_micros(u64::from(spin_us));
    let mut first_poll = true;
    loop {
        if !first_poll && Instant::now() >= deadline {
            break;
        }
        first_poll = false;

        let result = wait(0);
        if result != WAIT_TIMEOUT {
            return result;
        }

        let now = Instant::now();
        if now >= deadline {
            break;
        }

        let next_poll = now + WAIT_POLL_INTERVAL;
        while {
            let now = Instant::now();
            now < next_poll && now < deadline
        } {
            spin_loop();
        }
    }

    wait(timeout_ms)
}

/// Alertable waits are passed straight through so APC delivery remains exactly
/// the host API's responsibility.
#[inline]
fn wait_ex_with_spin(
    timeout_ms: u32,
    spin_us: u32,
    alertable: i32,
    mut wait: impl FnMut(u32, i32) -> u32,
) -> u32 {
    if alertable != 0 {
        return wait(timeout_ms, alertable);
    }

    wait_with_spin(timeout_ms, spin_us, |timeout| wait(timeout, alertable))
}

/// The title's `WaitForSingleObject`, with the optional poll-before-block path
/// and/or `XIAOHU_HITCH_WAITS` accounting. Only registered when at least one of
/// those switches is enabled.
#[unsafe(naked)]
extern "system" fn WaitForSingleObject(_handle: HANDLE, _timeout_ms: u32) -> u32 {
    core::arch::naked_asm!(
        "mov r8, [rsp]",
        "jmp {from}",
        from = sym wait_for_single_object_from
    )
}

extern "system" fn wait_for_single_object_from(
    handle: HANDLE,
    timeout_ms: u32,
    caller: usize,
) -> u32 {
    let record = timeout_ms != 0 && xiaohu_gpu::hitch_waits();
    let t0 = record.then(Instant::now);
    let res = wait_with_spin(timeout_ms, wait_spin_us(), |timeout| unsafe {
        host_wait_for_single_object(handle, timeout)
    });
    if let Some(t0) = t0 {
        xiaohu_gpu::hitch_wait_handle(handle as usize, caller_rva(caller), t0.elapsed());
    }
    res
}

/// The title's `WaitForSingleObjectEx`; alertable waits are never polled.
/// Only registered when `XIAOHU_WAIT_SPIN_US != 0` or `XIAOHU_HITCH_WAITS=1`.
#[unsafe(naked)]
extern "system" fn WaitForSingleObjectEx(
    _handle: HANDLE,
    _timeout_ms: u32,
    _alertable: i32,
) -> u32 {
    core::arch::naked_asm!(
        "mov r9, [rsp]",
        "jmp {from}",
        from = sym wait_for_single_object_ex_from
    )
}

extern "system" fn wait_for_single_object_ex_from(
    handle: HANDLE,
    timeout_ms: u32,
    alertable: i32,
    caller: usize,
) -> u32 {
    let record = (timeout_ms != 0 || alertable != 0) && xiaohu_gpu::hitch_waits();
    let t0 = record.then(Instant::now);
    let res = wait_ex_with_spin(
        timeout_ms,
        wait_spin_us(),
        alertable,
        |timeout, alertable| unsafe { host_wait_for_single_object_ex(handle, timeout, alertable) },
    );
    if let Some(t0) = t0 {
        xiaohu_gpu::hitch_wait_handle(handle as usize, caller_rva(caller), t0.elapsed());
    }
    res
}

const WAIT_OBJECT_0_U32: u32 = 0;
const WAIT_ABANDONED_0_U32: u32 = 0x80;
const MAXIMUM_WAIT_OBJECTS_U32: u32 = 64;

/// Picks the most informative handle from a `WaitForMultipleObjects*` handle
/// array given `wait_all` and the host return code `result`.
fn pick_multi_wait_handle(
    count: u32,
    handles: *const HANDLE,
    wait_all: i32,
    result: u32,
) -> usize {
    if handles.is_null() || count == 0 || count > MAXIMUM_WAIT_OBJECTS_U32 {
        return 0;
    }
    // SAFETY: caller passed a live array of `count` handles (`<= 64`).
    let slice = unsafe { std::slice::from_raw_parts(handles, count as usize) };
    if wait_all == 0 && result < WAIT_OBJECT_0_U32.saturating_add(count) {
        return slice[result as usize] as usize;
    }
    if result >= WAIT_ABANDONED_0_U32 && result < WAIT_ABANDONED_0_U32.saturating_add(count) {
        return slice[(result - WAIT_ABANDONED_0_U32) as usize] as usize;
    }
    for &h in slice {
        let raw = h as usize;
        if xiaohu_gpu::hitch_wait_signaller(raw) != xiaohu_gpu::WaitSignaller::Unknown {
            return raw;
        }
    }
    slice[0] as usize
}

/// The title's `WaitForMultipleObjects` (only registered when `XIAOHU_HITCH_WAITS=1`).
extern "system" fn WaitForMultipleObjects(
    count: u32,
    handles: *const HANDLE,
    wait_all: i32,
    timeout_ms: u32,
) -> u32 {
    if timeout_ms == 0 || !xiaohu_gpu::hitch_waits() {
        // SAFETY: forwarding the title's arguments unchanged.
        return unsafe { host_wait_for_multiple_objects(count, handles, wait_all, timeout_ms) };
    }
    let t0 = Instant::now();
    // SAFETY: forwarding the title's arguments unchanged.
    let res = unsafe { host_wait_for_multiple_objects(count, handles, wait_all, timeout_ms) };
    let elapsed = t0.elapsed();
    let rva = capture_rva_if_longest(elapsed);
    let handle = pick_multi_wait_handle(count, handles, wait_all, res);
    xiaohu_gpu::hitch_wait_handle(handle, rva, elapsed);
    res
}

/// The title's `WaitForMultipleObjectsEx` (only registered when `XIAOHU_HITCH_WAITS=1`).
extern "system" fn WaitForMultipleObjectsEx(
    count: u32,
    handles: *const HANDLE,
    wait_all: i32,
    timeout_ms: u32,
    alertable: i32,
) -> u32 {
    let host_fn = host!(
        "kernel32.dll",
        "WaitForMultipleObjectsEx": unsafe extern "system" fn(u32, *const HANDLE, i32, u32, i32) -> u32
    );
    if (timeout_ms == 0 && alertable == 0) || !xiaohu_gpu::hitch_waits() {
        // SAFETY: forwarding the title's arguments unchanged.
        return unsafe { host_fn(count, handles, wait_all, timeout_ms, alertable) };
    }
    let t0 = Instant::now();
    // SAFETY: forwarding the title's arguments unchanged.
    let res = unsafe { host_fn(count, handles, wait_all, timeout_ms, alertable) };
    let elapsed = t0.elapsed();
    let rva = capture_rva_if_longest(elapsed);
    let handle = pick_multi_wait_handle(count, handles, wait_all, res);
    xiaohu_gpu::hitch_wait_handle(handle, rva, elapsed);
    res
}

/// The title's `SignalObjectAndWait` (only registered when `XIAOHU_HITCH_WAITS=1`).
extern "system" fn SignalObjectAndWait(
    to_signal: HANDLE,
    to_wait: HANDLE,
    timeout_ms: u32,
    alertable: i32,
) -> u32 {
    let host_fn = host!(
        "kernel32.dll",
        "SignalObjectAndWait": unsafe extern "system" fn(HANDLE, HANDLE, u32, i32) -> u32
    );
    if (timeout_ms == 0 && alertable == 0) || !xiaohu_gpu::hitch_waits() {
        // SAFETY: forwarding the title's arguments unchanged.
        return unsafe { host_fn(to_signal, to_wait, timeout_ms, alertable) };
    }
    let t0 = Instant::now();
    // SAFETY: forwarding the title's arguments unchanged.
    let res = unsafe { host_fn(to_signal, to_wait, timeout_ms, alertable) };
    let elapsed = t0.elapsed();
    let rva = capture_rva_if_longest(elapsed);
    xiaohu_gpu::hitch_wait_handle(to_wait as usize, rva, elapsed);
    res
}

/// The title's `SleepConditionVariableCS` (only registered when `XIAOHU_HITCH_WAITS=1`).
#[unsafe(naked)]
extern "system" fn SleepConditionVariableCS(
    _cv: *mut c_void,
    _cs: *mut c_void,
    _timeout_ms: u32,
) -> i32 {
    core::arch::naked_asm!(
        "mov r9, [rsp]",
        "jmp {from}",
        from = sym sleep_cv_cs_from
    )
}

extern "system" fn sleep_cv_cs_from(
    cv: *mut c_void,
    cs: *mut c_void,
    timeout_ms: u32,
    caller: usize,
) -> i32 {
    let host_fn = host!(
        "kernel32.dll",
        "SleepConditionVariableCS": unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> i32
    );
    if timeout_ms == 0 || !xiaohu_gpu::hitch_waits() {
        // SAFETY: forwarding the title's arguments unchanged.
        return unsafe { host_fn(cv, cs, timeout_ms) };
    }
    let t0 = Instant::now();
    // SAFETY: forwarding the title's arguments unchanged.
    let res = unsafe { host_fn(cv, cs, timeout_ms) };
    xiaohu_gpu::hitch_wait_record(
        xiaohu_gpu::WaitKind::CondVar,
        xiaohu_gpu::WaitSignaller::Unknown,
        cv as usize,
        caller_rva(caller),
        t0.elapsed(),
    );
    res
}

/// The title's `SleepConditionVariableSRW` (only registered when `XIAOHU_HITCH_WAITS=1`).
extern "system" fn SleepConditionVariableSRW(
    cv: *mut c_void,
    srw: *mut c_void,
    timeout_ms: u32,
    flags: u32,
) -> i32 {
    let host_fn = host!(
        "kernel32.dll",
        "SleepConditionVariableSRW": unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32) -> i32
    );
    if timeout_ms == 0 || !xiaohu_gpu::hitch_waits() {
        // SAFETY: forwarding the title's arguments unchanged.
        return unsafe { host_fn(cv, srw, timeout_ms, flags) };
    }
    let t0 = Instant::now();
    // SAFETY: forwarding the title's arguments unchanged.
    let res = unsafe { host_fn(cv, srw, timeout_ms, flags) };
    let elapsed = t0.elapsed();
    let rva = capture_rva_if_longest(elapsed);
    xiaohu_gpu::hitch_wait_record(
        xiaohu_gpu::WaitKind::CondVar,
        xiaohu_gpu::WaitSignaller::Unknown,
        cv as usize,
        rva,
        elapsed,
    );
    res
}

type HostWaitOnAddressFn =
    unsafe extern "system" fn(*const c_void, *const c_void, usize, u32) -> i32;

fn host_wait_on_address() -> HostWaitOnAddressFn {
    static FN: OnceLock<usize> = OnceLock::new();
    let address = *FN.get_or_init(|| {
        crate::host::function("api-ms-win-core-synch-l1-2-0.dll", "WaitOnAddress")
            .or_else(|| crate::host::function("kernelbase.dll", "WaitOnAddress"))
            .expect("the host lacks WaitOnAddress")
    });
    // SAFETY: host export with exact Win32 `WaitOnAddress` signature.
    unsafe { std::mem::transmute::<usize, HostWaitOnAddressFn>(address) }
}

/// The title's `WaitOnAddress` (only registered when `XIAOHU_HITCH_WAITS=1`).
extern "system" fn WaitOnAddress(
    address: *const c_void,
    compare_address: *const c_void,
    address_size: usize,
    timeout_ms: u32,
) -> i32 {
    let host_fn = host_wait_on_address();
    if timeout_ms == 0 || !xiaohu_gpu::hitch_waits() {
        // SAFETY: forwarding the title's arguments unchanged.
        return unsafe { host_fn(address, compare_address, address_size, timeout_ms) };
    }
    let t0 = Instant::now();
    // SAFETY: forwarding the title's arguments unchanged.
    let res = unsafe { host_fn(address, compare_address, address_size, timeout_ms) };
    let elapsed = t0.elapsed();
    let rva = capture_rva_if_longest(elapsed);
    let key = address as usize;
    let by = xiaohu_gpu::hitch_wait_signaller(key);
    xiaohu_gpu::hitch_wait_record(xiaohu_gpu::WaitKind::Address, by, key, rva, elapsed);
    res
}

pub(crate) fn module() -> HleModule {
    let mut exports = vec![
        hle_export!(Sleep),
        hle_export!(SleepEx),
        hle_export!(SwitchToThread),
    ];
    // Do not install wait hooks at all unless explicitly enabled. The default
    // path therefore adds no per-wait branch or atomic read.
    let hitch_waits = xiaohu_gpu::hitch_waits();
    if wait_spin_us() != 0 || hitch_waits {
        exports.push(hle_export!(WaitForSingleObject));
        exports.push(hle_export!(WaitForSingleObjectEx));
    }
    if hitch_waits {
        exports.push(hle_export!(WaitForMultipleObjects));
        exports.push(hle_export!(WaitForMultipleObjectsEx));
        exports.push(hle_export!(SignalObjectAndWait));
        exports.push(hle_export!(SleepConditionVariableCS));
        exports.push(hle_export!(SleepConditionVariableSRW));
        exports.push(hle_export!(WaitOnAddress));
    }

    HleModule {
        name: "waits",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-synch-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, ReleaseMutex, SetEvent,
    };

    #[test]
    fn backoff_state_respects_startup_audio_grace_and_phases() {
        let t0 = Instant::now();
        let mut st = BackoffState::new(t0);

        // Startup window always yields.
        assert_eq!(st.decide_with_startup(t0, false, true), Action::Yield);
        assert_eq!(st.streak, 0);

        // TIME_CRITICAL audio always yields.
        assert_eq!(st.decide_with_startup(t0, true, false), Action::Yield);
        assert_eq!(st.streak, 0);

        // First 7 yields stay in grace period even past PHASE1_AT.
        let mut t = t0;
        for _ in 0..7 {
            assert_eq!(st.decide_with_startup(t, false, false), Action::Yield);
            t += Duration::from_micros(25);
        }
        // 8th yield at 175 us (>= 150 us) enters Phase 1 (150 us wait).
        assert_eq!(
            st.decide_with_startup(t, false, false),
            Action::HighResWait(PHASE1_WAIT_100NS)
        );
        // Continuing past 500 us enters Phase 2 (400 us wait).
        let mut t2 = t;
        for _ in 0..10 {
            t2 += Duration::from_micros(40);
            let _ = st.decide_with_startup(t2, false, false);
        }
        assert_eq!(
            st.decide_with_startup(t2 + Duration::from_micros(10), false, false),
            Action::HighResWait(PHASE2_WAIT_100NS)
        );

        // A gap > RESET_GAP resets the streak back to 1 (Yield).
        let after_work = t2 + Duration::from_micros(200);
        assert_eq!(
            st.decide_with_startup(after_work, false, false),
            Action::Yield
        );
        assert_eq!(st.streak, 1);
    }

    #[test]
    fn waits_exports_are_registered() {
        assert_eq!(
            crate::registry::lookup("kernel32.dll", "Sleep"),
            Some(Sleep as *const () as usize)
        );
        assert_eq!(
            crate::registry::lookup("kernel32.dll", "SleepEx"),
            Some(SleepEx as *const () as usize)
        );
        assert_eq!(
            crate::registry::lookup("kernel32.dll", "SwitchToThread"),
            Some(SwitchToThread as *const () as usize)
        );
    }

    #[test]
    fn spin_setting_is_off_by_default_and_bounded() {
        assert_eq!(parse_wait_spin_us(None), 0);
        assert_eq!(parse_wait_spin_us(Some("0")), 0);
        assert_eq!(parse_wait_spin_us(Some(" 50 ")), 50);
        assert_eq!(parse_wait_spin_us(Some("200")), 200);
        assert_eq!(parse_wait_spin_us(Some("201")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("4294967295")), MAX_WAIT_SPIN_US);
        // Past `u32::MAX`: clamps like the valid huge value above, not off.
        assert_eq!(parse_wait_spin_us(Some("4294967296")), MAX_WAIT_SPIN_US);
        // Past `u64::MAX`: still a positive overflow, so it saturates and
        // clamps to the cap instead of reading as off (`u64::MAX + 1`).
        assert_eq!(parse_wait_spin_us(Some("18446744073709551615")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("18446744073709551616")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("99999999999999999999999999")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("not-a-number")), 0);
        assert_eq!(parse_wait_spin_us(Some("-1")), 0);
    }

    #[test]
    fn signaled_poll_result_is_returned_without_a_second_wait() {
        let mut calls = Vec::new();
        let result = wait_with_spin(100, 50, |timeout| {
            calls.push(timeout);
            WAIT_OBJECT_0
        });

        assert_eq!(result, WAIT_OBJECT_0);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn zero_timeout_is_not_extended_by_the_spin_window() {
        let mut calls = Vec::new();
        let result = wait_with_spin(0, 50, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn disabled_spin_uses_the_original_timeout_once() {
        let mut calls = Vec::new();
        let result = wait_with_spin(17, 0, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [17]);
    }

    #[test]
    fn final_wait_keeps_the_callers_original_timeout() {
        for original_timeout in [17, u32::MAX] {
            let mut calls = Vec::new();
            let result = wait_with_spin(original_timeout, 1, |timeout| {
                calls.push(timeout);
                if timeout == 0 {
                    WAIT_TIMEOUT
                } else {
                    WAIT_OBJECT_0
                }
            });

            assert_eq!(result, WAIT_OBJECT_0);
            assert_eq!(calls.first(), Some(&0));
            assert_eq!(calls.last(), Some(&original_timeout));
        }
    }

    #[test]
    fn non_timeout_statuses_are_returned_without_retrying() {
        for status in [0x80, u32::MAX] {
            let mut calls = 0;
            let result = wait_with_spin(17, 50, |_| {
                calls += 1;
                status
            });

            assert_eq!(result, status);
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn alertable_waits_bypass_polling() {
        let mut calls = Vec::new();
        let result = wait_ex_with_spin(17, 50, 1, |timeout, alertable| {
            calls.push((timeout, alertable));
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [(17, 1)]);
    }

    #[test]
    fn auto_reset_event_poll_consumes_the_signal_exactly_once() {
        // SAFETY: create and close an event owned by this test.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        // SAFETY: event is valid and owned by this test.
        assert_ne!(unsafe { SetEvent(event) }, 0);

        let result = wait_ex_with_spin(u32::MAX, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);

        // The successful poll was the caller's wait and consumed the auto-reset
        // signal; it must not be consumed a second time.
        // SAFETY: event remains valid until CloseHandle below.
        assert_eq!(
            unsafe { host_wait_for_single_object(event, 0) },
            WAIT_TIMEOUT
        );
        // SAFETY: close the handle created above.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn abandoned_mutex_result_is_returned_and_ownership_is_granted_once() {
        // SAFETY: create and close a mutex owned by this test.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, std::ptr::null()) };
        assert!(!mutex.is_null());

        let mutex_handle = mutex as usize;
        let owner = std::thread::spawn(move || {
            // SAFETY: the parent keeps the mutex handle open until this thread joins.
            assert_eq!(
                unsafe { host_wait_for_single_object(mutex_handle as HANDLE, u32::MAX) },
                WAIT_OBJECT_0
            );
            // Exiting while owning the mutex deliberately makes it abandoned.
        });
        owner.join().expect("mutex owner thread");

        let mut calls = Vec::new();
        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| {
            calls.push(timeout);
            // SAFETY: the mutex remains valid and is not owned by another thread.
            unsafe { host_wait_for_single_object_ex(mutex, timeout, alertable) }
        });

        assert_eq!(result, 0x80); // WAIT_ABANDONED_0
        assert_eq!(calls, [0]);
        // SAFETY: WAIT_ABANDONED granted ownership to this thread.
        assert_ne!(unsafe { ReleaseMutex(mutex) }, 0);
        // SAFETY: close the mutex created above.
        assert_ne!(unsafe { CloseHandle(mutex) }, 0);
    }

    #[test]
    fn signal_after_the_spin_window_is_seen_by_the_final_wait() {
        // SAFETY: create an event shared with the signaling test thread.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());

        let signal_handle = event as usize;
        let signaler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            // SAFETY: the parent keeps the event alive until this thread joins.
            assert_ne!(unsafe { SetEvent(signal_handle as HANDLE) }, 0);
        });

        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);
        signaler.join().expect("event signaler thread");

        // SAFETY: close the handle created above after the signaler has joined.
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn cpug_waits_fast_mode_dispatch_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        // Warm up mode cache.
        let mode = sleep_fast_mode();
        assert!(matches!(
            mode,
            SLEEP_MODE_DIRECT | SLEEP_MODE_BACKOFF | SLEEP_MODE_TIMED | SLEEP_MODE_HITCH
        ));

        let iters = 500_000usize;
        let caller = 0x1_4000_1234usize;
        // Legacy wrapper overhead (excluding OS Sleep syscall).
        let t0 = Instant::now();
        for _ in 0..iters {
            let place = runtime::main_image()
                .and_then(|base| black_box(caller).checked_sub(base))
                .unwrap_or(0);
            xiaohu_gpu::framewaits::title_sleep(place, 0, || {
                black_box(maybe_backoff());
            });
        }
        let legacy_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

        // Fast-path wrapper overhead (excluding OS Sleep syscall).
        let t1 = Instant::now();
        for _ in 0..iters {
            let m = sleep_fast_mode();
            if m == SLEEP_MODE_DIRECT {
                black_box(0u32);
            } else {
                black_box(maybe_backoff());
            }
        }
        let fast_ns = t1.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!(
            "bench_cpug_sleep_from_wrapper: legacy={legacy_ns:.2} ns/call -> fast={fast_ns:.2} ns/call ({:.2}x)",
            legacy_ns / fast_ns.max(0.01)
        );
    }

    #[test]
    fn hitch_waits_hooks_are_not_installed_by_default() {
        assert!(!xiaohu_gpu::hitch_waits());
        for name in [
            "WaitForMultipleObjects",
            "WaitForMultipleObjectsEx",
            "SignalObjectAndWait",
            "SleepConditionVariableCS",
            "SleepConditionVariableSRW",
            "WaitOnAddress",
        ] {
            assert_eq!(
                crate::registry::lookup("kernel32.dll", name),
                None,
                "{name} must not be hooked when XIAOHU_HITCH_WAITS is off"
            );
        }
    }

    #[test]
    fn pick_multi_wait_handle_selects_signaled_or_abandoned_slot() {
        let handles: [HANDLE; 3] = [
            std::ptr::without_provenance_mut(0x104),
            std::ptr::without_provenance_mut(0x208),
            std::ptr::without_provenance_mut(0x30c),
        ];
        // Wait-any returns the exact signaled handle.
        assert_eq!(
            pick_multi_wait_handle(3, handles.as_ptr(), 0, WAIT_OBJECT_0_U32 + 1),
            0x208
        );
        // Abandoned returns the exact abandoned handle.
        assert_eq!(
            pick_multi_wait_handle(3, handles.as_ptr(), 0, WAIT_ABANDONED_0_U32 + 2),
            0x30c
        );
        // Wait-all or timeout falls back to slot 0 when none are known signallers.
        assert_eq!(
            pick_multi_wait_handle(3, handles.as_ptr(), 1, WAIT_OBJECT_0_U32),
            0x104
        );
        assert_eq!(
            pick_multi_wait_handle(3, handles.as_ptr(), 0, WAIT_TIMEOUT),
            0x104
        );
        // Null or empty or > 64 count safely returns 0.
        assert_eq!(pick_multi_wait_handle(0, handles.as_ptr(), 0, 0), 0);
        assert_eq!(pick_multi_wait_handle(1, std::ptr::null(), 0, 0), 0);
        assert_eq!(pick_multi_wait_handle(65, handles.as_ptr(), 0, 0), 0);
    }

    #[test]
    fn pacer_busy_percent_handles_zero_wall_thresholds_and_large_deltas() {
        assert_eq!(pacer_busy_percent(1_000, 0), None);
        assert_eq!(pacer_busy_percent(0, 1_000), Some(0));
        assert_eq!(pacer_busy_percent(299, 1_000), Some(29));
        assert_eq!(pacer_busy_percent(300, 1_000), Some(30));
        assert_eq!(pacer_busy_percent(u64::MAX / 2, u64::MAX), Some(49));
        assert_eq!(pacer_busy_percent(u64::MAX, 1), Some(u64::MAX));
    }

    #[test]
    fn try_claim_pacer_slot_caps_concurrently_at_limit_and_allows_rollback() {
        let counter = AtomicU32::new(0);
        assert!(try_claim_pacer_slot(&counter, MAX_PACER_THREADS));
        assert!(try_claim_pacer_slot(&counter, MAX_PACER_THREADS));
        assert!(try_claim_pacer_slot(&counter, MAX_PACER_THREADS));
        assert!(!try_claim_pacer_slot(&counter, MAX_PACER_THREADS));
        assert_eq!(counter.load(Ordering::Acquire), MAX_PACER_THREADS);

        counter.fetch_sub(1, Ordering::AcqRel);
        assert!(try_claim_pacer_slot(&counter, MAX_PACER_THREADS));
        assert!(!try_claim_pacer_slot(&counter, MAX_PACER_THREADS));

        let concurrent = std::sync::Arc::new(AtomicU32::new(0));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut wins = 0u32;
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let c = std::sync::Arc::clone(&concurrent);
                let b = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    b.wait();
                    u32::from(try_claim_pacer_slot(&c, MAX_PACER_THREADS))
                })
            })
            .collect();
        for h in handles {
            wins += h.join().expect("pacer slot claim thread panicked");
        }
        assert_eq!(wins, MAX_PACER_THREADS);
        assert_eq!(concurrent.load(Ordering::Acquire), MAX_PACER_THREADS);
    }

    #[test]
    fn only_the_one_shot_yields_are_kept_and_never_a_real_sleep_or_a_wait_loop() {
        for place in ONE_SHOT_YIELDS {
            assert!(is_one_shot_yield(0, place));
            assert!(!is_one_shot_yield(1, place));
            assert!(!is_one_shot_yield(u32::MAX, place));
        }
        // The title's loops around `Sleep(0)` (they wait for another thread), the
        // sound thread's pause, and a caller outside the image.
        for place in [0x002A_1BCF, 0x0257_62E4, 0x0257_6524, 0x0556_0D93, 0x0556_0DDF, 0x043A_DDEB, 0] {
            assert!(!is_one_shot_yield(0, place));
        }
        // Not armed: every call goes to Windows.
        assert!(!skip_one_shot_yield(0, ONE_SHOT_YIELDS[0]));
    }

    #[test]
    fn recording_task_yield_skip_checks_ms_place_armed_and_thread_scope() {
        const SITE: usize = 0x0098_6B03;
        assert!(is_task_yield(0, SITE, SITE, true));
        assert!(!is_task_yield(1, SITE, SITE, true));
        assert!(!is_task_yield(u32::MAX, SITE, SITE, true));
        assert!(!is_task_yield(0, SITE + 1, SITE, true));
        assert!(!is_task_yield(0, 0, SITE, true));
        assert!(!is_task_yield(0, SITE, SITE, false));
        assert!(!is_task_yield(0, SITE, 0, true));

        let before = task_yields_skipped();
        {
            let _task = RecordingTask::enter();
            assert!(!skip_task_yield_at_place(0, SITE));
        }
        skip_task_yield_at(SITE);
        assert!(!skip_task_yield_at_place(0, SITE));
        {
            let _outer = RecordingTask::enter();
            assert!(skip_task_yield_at_place(0, SITE));
            assert!(!skip_task_yield_at_place(1, SITE));
            assert!(!skip_task_yield_at_place(0, SITE + 4));
            {
                let _inner = RecordingTask::enter();
                assert!(skip_task_yield_at_place(0, SITE));
            }
            assert!(skip_task_yield_at_place(0, SITE));
            assert!(!std::thread::spawn(|| skip_task_yield_at_place(0, SITE)).join().unwrap());
        }
        assert!(!skip_task_yield_at_place(0, SITE));
        assert_eq!(task_yields_skipped(), before + 3);
        skip_task_yield_at(0);
    }
}
