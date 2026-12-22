//! Reusable per-thread Windows high-resolution waitable deadline timer
//! (`XIAOHU_FRAME_WAITABLE_TIMER` / `VICTORY_FRAME_WAITABLE_TIMER`, default OFF).
//!
//! Replaces coarse `std::thread::sleep` + long spin tails in present and frame
//! pacing waits with a per-thread unnamed `CreateWaitableTimerExW` handle using
//! `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`, targeting a short final spin tail
//! (600 us) for sub-millisecond release accuracy at lower CPU cost. Falls back
//! cleanly to standard sleep + spin when unavailable or if a kernel wait fails.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Final busy-spin margin when a high-resolution waitable timer is active.
/// Windows high-resolution waitable timers wake at ~0.5 ms granularity, so a
/// 600 us tail absorbs timer jitter without burning a 1.5-2.0 ms spin window.
pub(super) const HIGH_RES_SPIN_TAIL: Duration = Duration::from_micros(600);

/// Periodic INFO telemetry interval in milliseconds.
const REPORT_EVERY_MS: u64 = 5_000;

static WAITS: AtomicU64 = AtomicU64::new(0);
static WAIT_US: AtomicU64 = AtomicU64::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
static LAST_REPORT_MS: AtomicU64 = AtomicU64::new(0);

/// Whether the reusable per-thread high-resolution waitable deadline timer is
/// enabled (`XIAOHU_FRAME_WAITABLE_TIMER` / `VICTORY_FRAME_WAITABLE_TIMER`,
/// default OFF).
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::perf_flags::opt_in_with_alias(
            "XIAOHU_FRAME_WAITABLE_TIMER",
            "VICTORY_FRAME_WAITABLE_TIMER",
        );
        tracing::info!(
            on,
            spin_tail_us = HIGH_RES_SPIN_TAIL.as_micros() as u64,
            "frame pacing: per-thread high-res waitable deadline timer (XIAOHU_FRAME_WAITABLE_TIMER / VICTORY_FRAME_WAITABLE_TIMER; default off)"
        );
        on
    })
}

/// Generous slack added to the rounded-up `WaitForSingleObject` timeout so
/// normal Windows scheduling jitter cannot spuriously trigger `WAIT_TIMEOUT`
/// and fall back to coarse `std::thread::sleep`.
const WAIT_TIMEOUT_SLACK_MS: u32 = 50;

/// Converts a coarse wait duration into a Windows relative due time (negative
/// 100 ns ticks) and a finite `WaitForSingleObject` timeout in milliseconds.
///
/// Rounds the coarse wait up to whole milliseconds and adds
/// [`WAIT_TIMEOUT_SLACK_MS`], rejecting zero durations (Windows treats due
/// time `0` as an absolute epoch) and overflows that would produce `INFINITE`
/// (`u32::MAX`).
pub(super) fn encode_wait_request(coarse: Duration) -> Option<(i64, u32)> {
    let ticks = i64::try_from(coarse.as_nanos().div_ceil(100)).ok()?;
    let ceil_ms = u32::try_from(coarse.as_nanos().div_ceil(1_000_000)).ok()?;
    let timeout_ms = ceil_ms.checked_add(WAIT_TIMEOUT_SLACK_MS)?;
    if ticks <= 0 || timeout_ms == u32::MAX {
        return None;
    }
    Some((-ticks, timeout_ms))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WaitOutcome {
    /// Timestamp observed when the wait finished.
    pub(super) wake: Instant,
    /// Total elapsed time spent waiting from entry to exit.
    pub(super) actual: Duration,
    /// Amount by which the wake passed `deadline` (`Duration::ZERO` if on time).
    pub(super) overshoot: Duration,
    /// True if the high-resolution waitable timer was unavailable or failed and
    /// the wait fell back to standard sleep.
    pub(super) fell_back: bool,
}

#[cfg(windows)]
mod win32 {
    use super::*;
    use std::sync::Once;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW,
        SYNCHRONIZATION_SYNCHRONIZE, SetWaitableTimer, TIMER_MODIFY_STATE, WaitForSingleObject,
    };

    /// RAII owner for one thread's private high-resolution waitable timer.
    /// Closed automatically on thread teardown; never shared across threads.
    struct ThreadTimer(HANDLE);

    impl ThreadTimer {
        fn open() -> Option<Self> {
            // SAFETY: unnamed, auto-reset high-resolution waitable timer with
            // default security attributes and least-privilege access mask.
            let handle = unsafe {
                CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
                )
            };
            if handle.is_null() {
                None
            } else {
                Some(Self(handle))
            }
        }

        #[cfg(test)]
        fn raw(&self) -> usize {
            self.0 as usize
        }
    }

    impl Drop for ThreadTimer {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: handle is uniquely owned by this TLS slot.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    thread_local! {
        static TIMER: Option<ThreadTimer> = ThreadTimer::open();
    }

    pub(super) fn sleep_until_wake(wake: Instant) -> bool {
        let ok = TIMER
            .try_with(|slot| {
                let Some(timer) = slot else {
                    return false;
                };
                // Re-sample after TLS init or OS preemption so we never arm a
                // timer for an already-elapsed wake instant.
                let coarse = wake.saturating_duration_since(Instant::now());
                if coarse.is_zero() {
                    return true;
                }
                let Some((due_100ns, timeout_ms)) = encode_wait_request(coarse) else {
                    return false;
                };
                // SAFETY: `timer.0` is private to this thread and stays valid
                // across the call; `due_100ns` is copied synchronously by the
                // kernel; no APC callback or periodic repeat is used.
                unsafe {
                    SetWaitableTimer(timer.0, &due_100ns, 0, None, std::ptr::null(), 0) != 0
                        && WaitForSingleObject(timer.0, timeout_ms) == WAIT_OBJECT_0
                }
            })
            .unwrap_or(false);
        if !ok {
            static WARNED: Once = Once::new();
            WARNED.call_once(|| {
                tracing::warn!(
                    "frame pacing: high-resolution waitable timer unavailable or failed; falling back to standard sleep"
                );
            });
        }
        ok
    }

    #[cfg(test)]
    pub(super) fn current_thread_handle_id() -> Option<usize> {
        TIMER.with(|slot| slot.as_ref().map(ThreadTimer::raw))
    }
}

/// Core testable deadline waiter.
///
/// When `kernel_wait` is provided, sleeps via the high-resolution timer up to
/// `deadline - high_res_tail` and finishes the tail with `spin_loop`. If the
/// timer fails, recomputes remaining time from `now()` (never restarting a
/// relative sleep) and falls back to `fallback_sleep` with `fallback_spin`.
pub(super) fn wait_deadline_with(
    deadline: Instant,
    high_res_tail: Duration,
    fallback_spin: Duration,
    mut now: impl FnMut() -> Instant,
    kernel_wait: Option<impl FnOnce(Instant) -> bool>,
    fallback_sleep: impl FnOnce(Duration),
) -> WaitOutcome {
    let start = now();
    if start >= deadline {
        return WaitOutcome {
            wake: start,
            actual: Duration::ZERO,
            overshoot: start.saturating_duration_since(deadline),
            fell_back: false,
        };
    }

    let mut fell_back = false;
    let use_spin_tail = match kernel_wait {
        Some(wait_fn) => {
            let rem = deadline.saturating_duration_since(start);
            if rem > high_res_tail {
                if !wait_fn(deadline - high_res_tail) {
                    fell_back = true;
                    let after_fail = now();
                    let coarse = deadline
                        .saturating_duration_since(after_fail)
                        .saturating_sub(fallback_spin);
                    if !coarse.is_zero() {
                        fallback_sleep(coarse);
                    }
                }
            }
            !fell_back || !fallback_spin.is_zero()
        }
        None => {
            let coarse = deadline
                .saturating_duration_since(start)
                .saturating_sub(fallback_spin);
            if !coarse.is_zero() {
                fallback_sleep(coarse);
            }
            !fallback_spin.is_zero()
        }
    };

    let mut end = now();
    if use_spin_tail {
        while end < deadline {
            std::hint::spin_loop();
            end = now();
        }
    }

    WaitOutcome {
        wake: end,
        actual: end.saturating_duration_since(start),
        overshoot: end.saturating_duration_since(deadline),
        fell_back,
    }
}

fn note_outcome(outcome: WaitOutcome) {
    WAITS.fetch_add(1, Relaxed);
    WAIT_US.fetch_add(outcome.actual.as_micros() as u64, Relaxed);
    if outcome.fell_back {
        FALLBACKS.fetch_add(1, Relaxed);
    }
    static START: OnceLock<Instant> = OnceLock::new();
    let now_ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1;
    let last = LAST_REPORT_MS.load(Relaxed);
    if last == 0 {
        let _ = LAST_REPORT_MS.compare_exchange(0, now_ms, Relaxed, Relaxed);
        return;
    }
    if now_ms < last.saturating_add(REPORT_EVERY_MS) {
        return;
    }
    if LAST_REPORT_MS
        .compare_exchange(last, now_ms, Relaxed, Relaxed)
        .is_ok()
    {
        let waits = WAITS.swap(0, Relaxed);
        let wait_us = WAIT_US.swap(0, Relaxed);
        let fallbacks = FALLBACKS.swap(0, Relaxed);
        if waits > 0 {
            tracing::info!(
                waits,
                wait_ms = format_args!("{:.2}", wait_us as f64 / 1000.0),
                fallbacks,
                "frame waitable timer (XIAOHU_FRAME_WAITABLE_TIMER): summary"
            );
        }
    }
}

/// Waits until `deadline` using the calling thread's reusable high-resolution
/// waitable timer when enabled and supported, falling back cleanly to
/// `std::thread::sleep` + `fallback_spin` otherwise.
pub(super) fn wait_until_deadline(deadline: Instant, fallback_spin: Duration) -> WaitOutcome {
    #[cfg(windows)]
    let outcome = wait_deadline_with(
        deadline,
        HIGH_RES_SPIN_TAIL,
        fallback_spin,
        Instant::now,
        Some(win32::sleep_until_wake),
        std::thread::sleep,
    );
    #[cfg(not(windows))]
    let outcome = {
        let mut out = wait_deadline_with(
            deadline,
            HIGH_RES_SPIN_TAIL,
            fallback_spin,
            Instant::now,
            None::<fn(Instant) -> bool>,
            std::thread::sleep,
        );
        out.fell_back = true;
        out
    };
    note_outcome(outcome);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn encode_wait_request_bounds_relative_due_time_and_finite_timeout() {
        assert_eq!(encode_wait_request(Duration::ZERO), None);
        assert_eq!(encode_wait_request(Duration::from_nanos(1)), Some((-1, 51)));
        assert_eq!(encode_wait_request(Duration::from_nanos(100)), Some((-1, 51)));
        assert_eq!(encode_wait_request(Duration::from_nanos(101)), Some((-2, 51)));
        assert_eq!(
            encode_wait_request(Duration::from_micros(7_000)),
            Some((-70_000, 57))
        );
        assert_eq!(
            encode_wait_request(Duration::from_micros(7_500)),
            Some((-75_000, 58))
        );
        assert_eq!(
            encode_wait_request(Duration::from_millis(
                u64::from(u32::MAX) - u64::from(WAIT_TIMEOUT_SLACK_MS)
            )),
            None
        );
        assert_eq!(encode_wait_request(Duration::MAX), None);
    }

    #[test]
    fn wait_deadline_with_uses_kernel_timer_and_short_spin_tail() {
        let origin = Instant::now();
        let us = Duration::from_micros;
        let deadline = origin + us(10_000);
        let clock = Cell::new(origin);
        let wake_seen = Cell::new(None);
        let outcome = wait_deadline_with(
            deadline,
            HIGH_RES_SPIN_TAIL,
            us(2_000),
            || {
                let t = clock.get();
                clock.set(t + us(10));
                t
            },
            Some(|wake: Instant| {
                wake_seen.set(Some(wake));
                clock.set(wake + us(250));
                true
            }),
            |_| panic!("fallback sleep must not run when kernel timer succeeds"),
        );
        assert_eq!(wake_seen.get(), Some(deadline - HIGH_RES_SPIN_TAIL));
        assert!(!outcome.fell_back);
        assert_eq!(outcome.overshoot, Duration::ZERO);
        assert!(outcome.actual >= us(10_000));
    }

    #[test]
    fn wait_deadline_with_skips_kernel_for_short_or_expired_waits() {
        let origin = Instant::now();
        let us = Duration::from_micros;

        // Expired deadline: returns immediately with zero wait.
        let expired = wait_deadline_with(
            origin,
            HIGH_RES_SPIN_TAIL,
            us(1_500),
            || origin + us(50),
            Some(|_| panic!("expired wait must not arm kernel timer")),
            |_| panic!("expired wait must not call fallback sleep"),
        );
        assert_eq!(expired.actual, Duration::ZERO);
        assert_eq!(expired.overshoot, us(50));
        assert!(!expired.fell_back);

        // Short wait inside spin tail: skips kernel syscall and finishes in spin.
        let clock = Cell::new(origin);
        let short_deadline = origin + us(400);
        let short = wait_deadline_with(
            short_deadline,
            HIGH_RES_SPIN_TAIL,
            us(1_500),
            || {
                let t = clock.get();
                clock.set(t + us(100));
                t
            },
            Some(|_| panic!("wait inside spin tail must not arm kernel timer")),
            |_| panic!("wait inside spin tail must not call fallback sleep"),
        );
        assert!(!short.fell_back);
        assert!(short.actual >= us(400));
    }

    #[test]
    fn wait_deadline_with_falls_back_cleanly_using_remaining_deadline() {
        let origin = Instant::now();
        let us = Duration::from_micros;
        let deadline = origin + us(8_000);
        let clock = Cell::new(origin);
        let fallback_slept = Cell::new(Duration::ZERO);
        let outcome = wait_deadline_with(
            deadline,
            HIGH_RES_SPIN_TAIL,
            us(1_500),
            || {
                let t = clock.get();
                clock.set(t + us(50));
                t
            },
            Some(|_| {
                // Simulate 1 ms elapsed before kernel timer reports failure.
                clock.set(origin + us(1_000));
                false
            }),
            |coarse| {
                fallback_slept.set(coarse);
                clock.set(clock.get() + coarse);
            },
        );
        assert!(outcome.fell_back);
        // Remaining was 7_000 us minus 1_500 us fallback spin = 5_500 us (never restarted at 8_000).
        assert_eq!(fallback_slept.get(), us(5_500));
        assert!(outcome.actual >= us(8_000));
    }

    #[cfg(windows)]
    #[test]
    fn per_thread_timer_is_reused_and_isolated_between_threads() {
        let first = win32::current_thread_handle_id();
        assert_eq!(first, win32::current_thread_handle_id());
        let other = std::thread::spawn(win32::current_thread_handle_id)
            .join()
            .unwrap();
        if let (Some(a), Some(b)) = (first, other) {
            assert_ne!(a, b);
        }
    }
}
