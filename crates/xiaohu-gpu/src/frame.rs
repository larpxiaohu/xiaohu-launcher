//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! Xiaohu pacing, env aliases & telemetry:
//! - `VICTORY_FRAME_INTERVAL_MS` / `XIAOHU_FRAME_INTERVAL_MS`: override interval in ms (`0` = no wait).
//! - `VICTORY_FRAME_INTERVAL_US` / `XIAOHU_FRAME_INTERVAL_US`: override interval in us (`1000..=1_000_000`).
//! - `VICTORY_FPS_CAP` / `XIAOHU_FPS_CAP`: FPS cap (`1..=1000`, `0` = uncapped), plus live `set_fps_cap()`.
//! - `VICTORY_LATE_WAITS=1` / `XIAOHU_LATE_WAITS=1`: opt-in sleep-to-next-tick on late frames.
//! - `VICTORY_TIMER_LOG=1` / `XIAOHU_TIMER_LOG=1`: 5-second frame-beginning band histogram.
//! - `XIAOHU_FRAME_PACER=1` / `VICTORY_FRAME_PACER=1`: opt-in adaptive blocking-flip pacer (non-FG).
//! - `XIAOHU_TRUE_FRAME_LIMIT=0` / `VICTORY_TRUE_FRAME_LIMIT=0`: the chosen frame rate goes by the title's table again.
//! - `XIAOHU_FRAME_WAITABLE_TIMER=1` / `VICTORY_FRAME_WAITABLE_TIMER=1`: opt-in per-thread high-res waitable deadline timer.
//! - `pacing`: `VICTORY_SWAP_BUFFERS` / `XIAOHU_SWAP_BUFFERS` and `VICTORY_METER_ASYNC` / `XIAOHU_METER_ASYNC`.
//! - `fg_telemetry`: silent FG skip/drop logging (`skipped_gen=`) and `VICTORY_FG_RESCUE` state machine.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

mod pacer;
mod timer;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// The flip event: the blocking pacing wait before each present.
const FLIP: u32 = 2;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);
/// Limit the CPU time a single frame wait may spend spinning.
const MAX_SPIN_US: u64 = 10_000;

fn parse_spin_margin(raw: Option<&str>) -> (Duration, bool) {
    let Some(text) = raw.map(xiaohu_core::switch::unquoted).filter(|s| !s.is_empty()) else {
        return (Duration::ZERO, false);
    };
    match text.parse::<u64>() {
        Ok(us) => (Duration::from_micros(us.min(MAX_SPIN_US)), false),
        Err(_) => (Duration::ZERO, true),
    }
}

fn spin_margin() -> Duration {
    static MARGIN: OnceLock<Duration> = OnceLock::new();
    *MARGIN.get_or_init(|| {
        let raw = std::env::var_os("XIAOHU_FRAME_SPIN_US")
            .or_else(|| std::env::var_os("VICTORY_FRAME_SPIN_US"));
        let raw_text = raw.as_ref().and_then(|v| v.to_str());
        let (margin, invalid) = if raw.is_some() && raw_text.is_none() {
            (Duration::ZERO, true)
        } else {
            parse_spin_margin(raw_text)
        };
        if invalid {
            tracing::warn!(
                value = ?raw,
                "XIAOHU_FRAME_SPIN_US: invalid microsecond count, spinning disabled (said once)"
            );
        } else if !margin.is_zero() {
            tracing::info!(
                spin_us = margin.as_micros() as u64,
                "frame pacing: XIAOHU_FRAME_SPIN_US set"
            );
        }
        margin
    })
}

/// Keep the interval and spin policy together across live interval changes.
/// Spinning is strictly opt-in (`XIAOHU_FRAME_SPIN_US`), default off.
#[derive(Clone, Copy)]
struct Pacing {
    interval: Duration,
    margin: Duration,
}

#[derive(Debug, PartialEq, Eq)]
enum Wait {
    Sleep(Duration),
    Spin { coarse: Duration, total: Duration },
}

impl Pacing {
    fn for_interval(interval: Duration, spin: impl FnOnce() -> Duration) -> Self {
        let margin = if interval.is_zero() { Duration::ZERO } else { spin() };
        Self { interval, margin }
    }

    fn is_poll(self, limit: Duration) -> bool {
        limit < self.interval
    }

    fn split_wait(self, wait: Duration, limit: Duration) -> Wait {
        // Only a blocking wait on a nonzero interval that reaches its tick has a frame deadline.
        if self.margin.is_zero()
            || self.interval.is_zero()
            || wait.is_zero()
            || self.is_poll(limit)
            || wait > limit
        {
            return Wait::Sleep(wait.min(limit));
        }
        Wait::Spin { coarse: wait.saturating_sub(self.margin), total: wait }
    }
}

impl Wait {
    fn slept_us(&self) -> u64 {
        let (Self::Sleep(coarse) | Self::Spin { coarse, .. }) = self;
        coarse.as_micros() as u64
    }

    fn run(self) {
        match self {
            // Keep our existing default: skip `thread::sleep` on zero-duration waits.
            Self::Sleep(duration) => {
                if !duration.is_zero() {
                    std::thread::sleep(duration);
                }
            }
            Self::Spin { coarse, total } => {
                let Some(deadline) = Instant::now().checked_add(total) else {
                    return;
                };
                if !coarse.is_zero() {
                    std::thread::sleep(coarse);
                }
                while Instant::now() < deadline {
                    std::hint::spin_loop();
                }
            }
        }
    }
}

/// Parses milliseconds (`0.0..=1000.0`) into a `Duration` (`0` -> `Duration::ZERO`).
pub fn parse_ms(spec: &str) -> Option<Duration> {
    let ms = spec
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|ms| ms.is_finite() && (0.0..=1000.0).contains(ms))?;
    Some(Duration::from_nanos((ms * 1e6).round() as u64))
}

/// Minimum FPS cap allowed via env or runtime API (`VICTORY_FPS_CAP` / `XIAOHU_FPS_CAP` / `set_fps_cap`).
/// Caps below 10 FPS are rejected so a typo or mis-wired mode number (e.g. `3`) cannot lock the game to 3 FPS.
pub const MIN_FPS_CAP: f64 = 10.0;

/// Parses an FPS cap (`10.0..=1000.0`) into a frame interval (`0` = uncapped -> `None`).
pub fn parse_fps_cap(spec: &str) -> Option<Duration> {
    let fps = spec
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|fps| fps.is_finite() && (MIN_FPS_CAP..=1000.0).contains(fps))?;
    Some(Duration::from_nanos((1e9 / fps).round() as u64))
}

/// `VICTORY_FRAME_INTERVAL_MS` / `XIAOHU_FRAME_INTERVAL_MS` override (read once).
fn asked_ms() -> Option<Duration> {
    static ASKED: OnceLock<Option<Duration>> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let spec = std::env::var("XIAOHU_FRAME_INTERVAL_MS")
            .or_else(|_| std::env::var("VICTORY_FRAME_INTERVAL_MS"))
            .ok()?;
        let ms = parse_ms(&spec);
        match ms {
            Some(d) => {
                if d > Duration::from_millis(100) {
                    tracing::warn!(
                        interval = ?d,
                        fps = format_args!("{:.1}", 1e9 / d.as_nanos() as f64),
                        "VICTORY_FRAME_INTERVAL_MS / XIAOHU_FRAME_INTERVAL_MS sets an absurdly low frame rate (<10 fps)"
                    );
                } else {
                    tracing::info!(
                        interval = ?d,
                        "frame interval overridden (VICTORY_FRAME_INTERVAL_MS / XIAOHU_FRAME_INTERVAL_MS)"
                    );
                }
            }
            None => tracing::warn!(
                spec,
                "VICTORY_FRAME_INTERVAL_MS / XIAOHU_FRAME_INTERVAL_MS: expected 0..=1000 ms; ignored"
            ),
        }
        ms
    })
}

/// `VICTORY_FRAME_INTERVAL_US` / `XIAOHU_FRAME_INTERVAL_US` override (`1000..=1_000_000`, read once).
fn interval_override_us() -> Option<Duration> {
    static OVERRIDE: OnceLock<Option<Duration>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_FRAME_INTERVAL_US")
            .or_else(|_| std::env::var("VICTORY_FRAME_INTERVAL_US"))
            .ok()?;
        let us = raw.trim().parse::<u64>().ok()?;
        let interval = (1_000..=1_000_000)
            .contains(&us)
            .then(|| Duration::from_micros(us));
        match interval {
            Some(interval) => {
                if interval > Duration::from_millis(100) {
                    tracing::warn!(
                        ?interval,
                        fps = format_args!("{:.1}", 1e9 / interval.as_nanos() as f64),
                        "VICTORY_FRAME_INTERVAL_US / XIAOHU_FRAME_INTERVAL_US sets an absurdly low frame rate (<10 fps)"
                    );
                } else {
                    tracing::info!(
                        ?interval,
                        "frame interval overridden (VICTORY_FRAME_INTERVAL_US / XIAOHU_FRAME_INTERVAL_US)"
                    );
                }
            }
            None => tracing::warn!(
                us,
                "VICTORY_FRAME_INTERVAL_US / XIAOHU_FRAME_INTERVAL_US outside 1000..=1000000: ignored"
            ),
        }
        interval
    })
}

static PREWARM_PRESENT: OnceLock<bool> = OnceLock::new();

/// Resolve read-once pacing options and start the configured meter worker before title entry.
pub fn prewarm_present() {
    if !crate::perf_flags::prewarm_enabled(
        &PREWARM_PRESENT,
        "XIAOHU_PREWARM_PRESENT",
        "prewarm present pacing",
    ) {
        return;
    }
    let _ = asked_ms();
    let _ = interval_override_us();
    let _ = fps_cap_interval();
    let _ = true_frame_limit();
    let _ = spin_margin();
    let _ = pacer::enabled();
    let _ = timer::enabled();
    skip_missed_cap_wait();
    pace::on();
    fg_telemetry::rescue_switches();
    if crate::host::meter_async_on() {
        pacing::prewarm_meter();
    }
}

/// Runtime-updatable FPS cap interval in nanoseconds (`0` = uncapped).
/// Initialized from `VICTORY_FPS_CAP` / `XIAOHU_FPS_CAP` on first read.
static FPS_CAP_NS: AtomicU64 = AtomicU64::new(u64::MAX);

fn init_fps_cap_from_env() -> u64 {
    static INIT: OnceLock<u64> = OnceLock::new();
    *INIT.get_or_init(|| {
        let Ok(spec) = std::env::var("XIAOHU_FPS_CAP").or_else(|_| std::env::var("VICTORY_FPS_CAP"))
        else {
            return 0;
        };
        let trimmed = spec.trim();
        if trimmed.is_empty() || trimmed == "0" || trimmed.eq_ignore_ascii_case("off") {
            return 0;
        }
        match parse_fps_cap(trimmed) {
            Some(d) => {
                let ns = d.as_nanos() as u64;
                tracing::info!(
                    fps = format_args!("{:.2}", 1e9 / ns as f64),
                    interval = ?d,
                    "FPS cap enabled (VICTORY_FPS_CAP / XIAOHU_FPS_CAP)"
                );
                ns
            }
            None => {
                if let Ok(v) = trimmed.parse::<f64>()
                    && v.is_finite()
                    && v > 0.0
                    && v < MIN_FPS_CAP
                {
                    tracing::warn!(
                        spec,
                        min_fps = MIN_FPS_CAP,
                        "VICTORY_FPS_CAP / XIAOHU_FPS_CAP refused: absurdly low FPS cap (<10 fps); ignored"
                    );
                } else {
                    tracing::warn!(
                        spec,
                        "VICTORY_FPS_CAP / XIAOHU_FPS_CAP: expected 10..=1000 (or 0/off); ignored"
                    );
                }
                0
            }
        }
    })
}

/// Active FPS cap frame interval, if any (`VICTORY_FPS_CAP` / `XIAOHU_FPS_CAP` or [`set_fps_cap`]).
pub fn fps_cap_interval() -> Option<Duration> {
    let raw = FPS_CAP_NS.load(Ordering::Relaxed);
    let ns = if raw == u64::MAX {
        let env_ns = init_fps_cap_from_env();
        let _ = FPS_CAP_NS.compare_exchange(u64::MAX, env_ns, Ordering::Relaxed, Ordering::Relaxed);
        FPS_CAP_NS.load(Ordering::Relaxed)
    } else {
        raw
    };
    (ns > 0).then(|| Duration::from_nanos(ns))
}

/// Active FPS cap in frames per second, if any.
pub fn fps_cap() -> Option<f64> {
    fps_cap_interval().map(|d| 1e9 / d.as_nanos() as f64)
}

/// Updates the runtime FPS cap (`None`, `<= 0.0`, or `< 10.0` disables the cap).
pub fn set_fps_cap(fps: Option<f64>) {
    if let Some(v) = fps
        && v.is_finite()
        && v > 0.0
        && v < MIN_FPS_CAP
    {
        tracing::warn!(
            fps = v,
            min_fps = MIN_FPS_CAP,
            "set_fps_cap refused: absurdly low FPS cap (<10 fps); leaving uncapped"
        );
    }
    let ns = fps
        .filter(|v| v.is_finite() && (MIN_FPS_CAP..=1000.0).contains(v))
        .map_or(0, |v| (1e9 / v).round() as u64);
    FPS_CAP_NS.store(ns, Ordering::Relaxed);
}

/// Whether a frame late for the FPS cap goes out at once (the default) and
/// not a whole interval later, which made 29 fps of a cap of 60 with frames
/// of 18 ms.
fn skip_missed_cap_wait() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ENABLED,
        "XIAOHU_SKIP_MISSED_CAP_WAIT",
        "VICTORY_SKIP_MISSED_CAP_WAIT",
        "a frame late for the FPS cap goes out at once",
    )
}

/// Whether taking the FPS cap `now` away (`u64::MAX`: not read yet) takes away
/// the one the environment asked for, `asked` (0: none).
fn takes_asked_cap(now: u64, asked: u64) -> bool {
    asked != 0 && (now == u64::MAX || now == asked)
}

fn cap_deadline(
    previous: Option<Instant>,
    now: Instant,
    interval: Duration,
    skip_missed: bool,
) -> Instant {
    if let Some(previous) = previous {
        let due = previous + interval;
        if due > now {
            return due;
        }
    }
    // Re-anchor at arrival so a long stall cannot authorize a catch-up burst.
    if skip_missed { now } else { now + interval }
}

// A waiter can finish after another caller has already reserved the next slot.
fn record_cap_wake(next: &mut Option<Instant>, target: Instant, wake: Instant) {
    if *next == Some(target) {
        *next = Some(wake);
    }
}

static NEXT_CAP: Mutex<Option<Instant>> = Mutex::new(None);

pub(crate) fn publish_capped_real_frame(previous: &mut Option<Instant>, at: Instant, seed_late_gate: bool) {
    *previous = Some(at);
    if seed_late_gate {
        let mut next = NEXT_CAP.lock().unwrap_or_else(|e| e.into_inner());
        *next = Some(next.map_or(at, |reserved| reserved.max(at)));
    }
}

pub(crate) fn reserve_cap_target(now: impl FnOnce() -> Instant, interval: Duration, skip_missed: bool) -> Instant {
    let mut next = NEXT_CAP.lock().unwrap_or_else(|e| e.into_inner());
    let deadline = cap_deadline(*next, now(), interval, skip_missed);
    *next = Some(deadline);
    deadline
}

/// `XIAOHU_TRUE_FRAME_LIMIT` (on; `0`: as before): a frame rate chosen in the
/// menu or the launcher is kept as it was chosen, and one clock keeps it.
///
/// The title knows only whole parts of a 60 Hz television (its table at
/// `+0x61ece60`, read at `+0x247ab95`): asked for 40 it takes 16.667 ms, for
/// 25 33.333 ms, and for anything above 60 again 16.667 ms.
fn true_frame_limit() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ENABLED,
        "XIAOHU_TRUE_FRAME_LIMIT",
        "VICTORY_TRUE_FRAME_LIMIT",
        "a chosen frame rate is kept as chosen, by one clock",
    )
}

/// Whether the frame clock's `clock` interval already keeps `cap` (within a
/// microsecond, as the title's intervals are whole ones).
fn clock_holds(clock: Option<Duration>, cap: Duration) -> bool {
    clock.is_some_and(|c| !c.is_zero() && c + Duration::from_micros(1) >= cap)
}

/// Whether the title ended a wait for the frame clock's flip since the present
/// before (`flip` against `before`) and that clock keeps `cap`.
fn paced_already(flip: u64, before: u64, clock: Option<Duration>, cap: Duration) -> bool {
    flip != before && clock_holds(clock, cap)
}

/// Whether the frame about to be presented has waited for the FPS cap in
/// [`wait`]: a second wait at the present, on a clock of its own, would only
/// hold it longer. Presents without such a wait (where the title waits for no
/// flip, or `XIAOHU_FRAME_INTERVAL_MS=0`) keep the wait at the present. Once a present.
pub(crate) fn paced_by_clock() -> bool {
    static AT_PRESENT: AtomicU64 = AtomicU64::new(0);
    let Some(cap) = fps_cap_interval().filter(|_| true_frame_limit()) else {
        return false;
    };
    let flip = last(FLIP).load(Ordering::Relaxed);
    let before = AT_PRESENT.swap(flip, Ordering::Relaxed);
    paced_already(flip, before, pace_interval(), cap)
}

/// The FPS cap for a driver that would wait beside the frame clock: none where
/// that clock keeps it.
pub(crate) fn fps_cap_beside_clock() -> Option<f64> {
    fps_cap_interval()
        .filter(|&cap| !(true_frame_limit() && clock_holds(pace_interval(), cap)))
        .map(|d| 1e9 / d.as_nanos() as f64)
}

/// Optional present-side monotonic FPS-cap pacer (hybrid sleep + short spin finish).
/// No-op in one relaxed atomic load when no FPS cap is active.
pub fn pace_fps_cap() {
    let Some(interval) = fps_cap_interval() else {
        return;
    };
    static EXACT: OnceLock<bool> = OnceLock::new();
    let exact = crate::perf_flags::env_bool_default_off(
        &EXACT,
        "XIAOHU_EXACT_FPS_CAP",
        "anchor FPS cap to actual wake time",
    );
    let target = reserve_cap_target(Instant::now, interval, exact || skip_missed_cap_wait());
    let before = crate::perf_flags::reflex_cpu_pause().then(Instant::now);
    let wake = wait_for_cap_target(target);
    if let Some(before) = before {
        crate::reflex::note_paced_us(wake.saturating_duration_since(before).as_micros() as u64);
    }
    if exact && wake > target {
        record_cap_wake(&mut NEXT_CAP.lock().unwrap_or_else(|e| e.into_inner()), target, wake);
    }
}

pub(crate) fn wait_for_cap_target(target: Instant) -> Instant {
    let spin_guard = Duration::from_millis(2);
    if timer::enabled() {
        return timer::wait_until_deadline(target, spin_guard).wake;
    }
    loop {
        let now = Instant::now();
        if now >= target {
            return now;
        }
        let rem = target - now;
        if rem > spin_guard {
            std::thread::sleep(rem - spin_guard);
        } else {
            std::hint::spin_loop();
        }
    }
}

/// Waits until `target` on the calling thread's own timer of high resolution,
/// whatever `XIAOHU_FRAME_WAITABLE_TIMER` says; only the last 0.6 ms are spun.
pub(crate) fn wait_finely(target: Instant) -> Instant {
    timer::wait_until_deadline(target, Duration::from_millis(1)).wake
}

/// Runtime F1-menu override for frame pacing:
/// - `0`: not overridden by menu (env overrides / title interval apply)
/// - `1`: uncapped (`Duration::ZERO`, removes frame-rate cap live)
/// - `2`: a frame rate was chosen: [`MENU_LIMIT_NS`], or the title's interval where that is 0
///   (overrides startup `FRAME_INTERVAL_MS=0`)
static MENU_PACING: AtomicU64 = AtomicU64::new(0);
const MENU_DEFAULT: u64 = 0;
const MENU_UNCAPPED: u64 = 1;
const MENU_FOLLOW_TITLE: u64 = 2;

/// The interval of the frame rate chosen in the menu or the launcher (`0`:
/// none, or `XIAOHU_TRUE_FRAME_LIMIT=0`). Not in [`FPS_CAP_NS`]: the present
/// would wait for that one too.
static MENU_LIMIT_NS: AtomicU64 = AtomicU64::new(0);

/// The interval of a chosen frame rate, if it is one to hold.
fn limit_interval(fps: f64) -> Option<Duration> {
    (MIN_FPS_CAP..1000.0).contains(&fps).then(|| Duration::from_nanos((1e9 / fps).round() as u64))
}

fn menu_limit() -> Option<Duration> {
    let ns = MENU_LIMIT_NS.load(Ordering::Relaxed);
    (ns > 0).then(|| Duration::from_nanos(ns))
}

/// The interval the player asked for, by the menu, the launcher or
/// `XIAOHU_FPS_CAP` (the longer of the two); `None`: uncapped, or the title's own.
fn asked_interval() -> Option<Duration> {
    match MENU_PACING.load(Ordering::Relaxed) {
        MENU_UNCAPPED => None,
        MENU_FOLLOW_TITLE => fps_cap_interval().max(menu_limit()),
        _ => fps_cap_interval(),
    }
}

/// [`asked_interval`] in frames a second.
pub(crate) fn asked_fps() -> Option<f64> {
    asked_interval().map(|d| 1e9 / d.as_nanos() as f64)
}

/// Whether the graphics driver's limiter keeps the rate asked for
/// (`XIAOHU_ANTILAG2_LIMIT=1`), so that the title's flip needs no wait of ours.
pub(crate) fn driver_holds() -> bool {
    crate::antilag2::paces_frames() && true_frame_limit() && asked_interval().is_some()
}

/// Whether a frame rate chosen in the menu took the place of
/// `XIAOHU_FRAME_INTERVAL_MS`, as it takes that line out of the settings file.
static MENU_TOOK_MS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the choice `fps` takes the place of `XIAOHU_FPS_CAP` and
/// `XIAOHU_FRAME_INTERVAL_MS`: a rate to hold, or the title's own (`None`),
/// chosen while the game runs (`live`). "Uncapped" sees to the cap itself.
fn takes_over(fps: Option<f64>, live: bool, true_limit: bool) -> bool {
    live && true_limit && fps.is_none_or(|fps| limit_interval(fps).is_some())
}

/// Last frame interval explicitly requested by the title (nanoseconds).
static LAST_TITLE_INTERVAL_NS: AtomicU64 = AtomicU64::new(16_667_000);

/// Updates live frame pacing from the F1 `frame_rate` setting:
/// - `Some(1000 or more)`: remove frame-rate cap (`Duration::ZERO`, clears runtime FPS cap)
/// - `Some(fps)`: that frame rate (`XIAOHU_TRUE_FRAME_LIMIT=0`: what the title makes of it)
/// - `None`: default behavior (env overrides + title interval; `live`: the title's interval)
///
/// `live`: chosen in the menu while the game runs. Such a choice takes the
/// place of `XIAOHU_FPS_CAP` and `XIAOHU_FRAME_INTERVAL_MS` ([`takes_over`]);
/// at the start the longer interval of the rate and the cap counts.
pub fn set_menu_frame_rate(fps: Option<f64>, live: bool) {
    let limit = fps.and_then(limit_interval).filter(|_| true_frame_limit());
    MENU_LIMIT_NS.store(limit.map_or(0, |d| d.as_nanos() as u64), Ordering::Relaxed);
    if takes_over(fps, live, true_frame_limit()) {
        if takes_asked_cap(FPS_CAP_NS.load(Ordering::Relaxed), init_fps_cap_from_env()) {
            FPS_CAP_NS.store(0, Ordering::Relaxed);
            tracing::info!("XIAOHU_FPS_CAP / VICTORY_FPS_CAP does not act any more: a frame rate was chosen in the menu");
        }
        if !MENU_TOOK_MS.swap(true, Ordering::Relaxed) && asked_ms().is_some() {
            tracing::info!("XIAOHU_FRAME_INTERVAL_MS / VICTORY_FRAME_INTERVAL_MS does not act any more: a frame rate was chosen in the menu");
        }
    }
    let raw = match fps.map(|fps| fps >= 1000.0) {
        Some(true) => {
            let asked = init_fps_cap_from_env();
            if takes_asked_cap(FPS_CAP_NS.swap(0, Ordering::Relaxed), asked) {
                tracing::warn!(
                    "XIAOHU_FPS_CAP / VICTORY_FPS_CAP does not act: the game's frame rate is set to uncapped \
                     (F1 menu or launcher); choose a number there and start again to keep the cap"
                );
            }
            MENU_UNCAPPED
        }
        Some(false) => MENU_FOLLOW_TITLE,
        None => MENU_DEFAULT,
    };
    MENU_PACING.store(raw, Ordering::Relaxed);
    let title = Duration::from_nanos(LAST_TITLE_INTERVAL_NS.load(Ordering::Relaxed));
    let interval = effective_interval(title);
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    let mut guard = clock();
    if let Some(prev) = guard.as_ref()
        && !goes_on(prev, interval, crate::reflex::start::on())
    {
        let changed = prev.pacing.interval != interval;
        let keep_pacer = (!changed).then(|| prev.pacer.clone()).flatten();
        if keep_pacer.is_none() {
            ADAPTIVE_HOLDING.store(false, Ordering::Relaxed);
        }
        let mut next = Clock::new(
            Instant::now(),
            Pacing::for_interval(interval, spin_margin),
            first,
        );
        next.pacer = keep_pacer;
        *guard = Some(next);
        if changed {
            hold_to_vblanks(None);
        }
    }
    tracing::info!(?fps, ?interval, "frame pacing updated from settings menu");
}

/// Optional flip-only vblank-divisor lead interval in nanoseconds (`0` = off).
/// Kept separate from `Clock::pacing.interval` so divisor selection and origin
/// ticks always observe the configured base cap.
static VBLANK_HOLD_NS: AtomicU64 = AtomicU64::new(0);

/// Tracks whether the adaptive blocking-flip pacer (`XIAOHU_FRAME_PACER=1`) is
/// currently actively holding frames, so VSync divisor holds automatically yield.
static ADAPTIVE_HOLDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Sets or clears the flip-only lead hold period used when
/// `XIAOHU_VSYNC_DIVISOR_HOLD` is active.
pub(crate) fn hold_to_vblanks(hold: Option<Duration>) {
    let ns = hold.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    VBLANK_HOLD_NS.store(ns, Ordering::Relaxed);
}

/// Whether the adaptive blocking-flip pacer (`XIAOHU_FRAME_PACER=1`) is
/// currently holding frames.
#[inline]
pub(crate) fn adaptive_holding() -> bool {
    pacer::enabled() && ADAPTIVE_HOLDING.load(Ordering::Relaxed)
}

/// Active non-zero frame-cap interval (the longer of `XIAOHU_FPS_CAP` /
/// `set_fps_cap` and the live frame clock's base interval), or `None` when uncapped.
pub(crate) fn active_cap_interval() -> Option<Duration> {
    if MENU_PACING.load(Ordering::Relaxed) == MENU_UNCAPPED {
        return None;
    }
    fps_cap_interval().max(pace_interval().filter(|d| !d.is_zero()))
}

fn effective_interval(asked_by_title: Duration) -> Duration {
    interval_of(
        MENU_PACING.load(Ordering::Relaxed),
        asked_interval(),
        || asked_ms().filter(|_| !MENU_TOOK_MS.load(Ordering::Relaxed)).or_else(interval_override_us),
        asked_by_title,
    )
}

/// [`effective_interval`] of what it reads: the menu's mode, the interval the
/// player asked for, the interval switches and the title's own interval.
fn interval_of(
    menu: u64,
    asked: Option<Duration>,
    switches: impl FnOnce() -> Option<Duration>,
    asked_by_title: Duration,
) -> Duration {
    match menu {
        MENU_UNCAPPED => Duration::ZERO,
        MENU_FOLLOW_TITLE => asked.unwrap_or(asked_by_title),
        _ => switches().or(asked).unwrap_or(asked_by_title),
    }
}

struct Clock {
    start: Instant,
    pacing: Pacing,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
    /// Per-cap adaptive blocking-flip pacer (`XIAOHU_FRAME_PACER=1`, default off).
    pacer: Option<Arc<Mutex<pacer::AdaptivePacer>>>,
    /// Flip-event anchor and effective period (diverges from `start`/`pacing.interval`
    /// only while `XIAOHU_VSYNC_DIVISOR_HOLD` supplies a shorter lead hold).
    flip_start: Instant,
    flip_interval: Duration,
    flip_first: u64,
}

impl Clock {
    fn new(start: Instant, pacing: Pacing, first: u64) -> Self {
        Self {
            start,
            pacing,
            first,
            pacer: None,
            flip_start: start,
            flip_interval: pacing.interval,
            flip_first: first,
        }
    }

    fn flip_schedule(&mut self, last_flip: u64, hold_ns: u64) -> (Instant, u64, Duration) {
        let period = if hold_ns == 0 {
            self.pacing.interval
        } else {
            self.pacing.interval.min(Duration::from_nanos(hold_ns))
        };
        if period != self.flip_interval {
            // Keep the last flip tick's wall time fixed when toggling between
            // the base cap and the vblank lead period so releasing the hold
            // never adds seconds to the next wait.
            if let Ok(ticks) = u32::try_from(last_flip.saturating_sub(self.flip_first))
                && let Some(span) = self.flip_interval.checked_mul(ticks)
                && let Some(at) = self.flip_start.checked_add(span)
            {
                self.flip_start = at;
                self.flip_first = self.flip_first.max(last_flip);
            }
            self.flip_interval = period;
        }
        (self.flip_start, self.flip_first, self.flip_interval)
    }
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);
/// Reserved start in nanoseconds since EVEN_EPOCH, plus one (zero is unreserved).
static LAST_BEGIN: AtomicU64 = AtomicU64::new(0);
static EVEN_EPOCH: OnceLock<Instant> = OnceLock::new();

fn reserve_even(last: &AtomicU64, now: u64, interval: u64, limit: u64) -> Option<u64> {
    let mut previous = last.load(Ordering::Relaxed);
    loop {
        let target = if previous == 0 { now } else { now.max(previous.saturating_add(interval)) };
        if target - now > limit {
            return None;
        }
        match last.compare_exchange_weak(previous, target, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Some(target),
            Err(actual) => previous = actual,
        }
    }
}

/// `XIAOHU_EVEN_PACING=1`: frames begin at least one interval apart, never
/// sooner to catch up (see [`wait`]). Off unless set.
fn even_pacing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_EVEN_PACING")
            .or_else(|_| std::env::var("VICTORY_EVEN_PACING"))
            .is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("frame pacing: even (a frame begins at least one interval after the last, never sooner to catch up)");
        }
        on
    })
}

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The interval our frame clock ticks at now (zero: frames wait for nothing
/// of ours, uncapped), or `None` before the title set one.
pub fn pace_interval() -> Option<Duration> {
    clock().as_ref().map(|c| c.pacing.interval)
}

/// What the title last asked of [`set_interval`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Asked {
    interval: Duration,
    period: u32,
    flags: u32,
}

static ASKED: Mutex<Option<Asked>> = Mutex::new(None);

/// Whether the clock goes on as it is: its own interval set again, with the limit at
/// the tick (`XIAOHU_LIMIT_AT_TICK`). Begun anew it would put the next flip, and the
/// tick that goes by it, up to a frame later. Without the switch as before.
fn goes_on(clock: &Clock, interval: Duration, at_tick: bool) -> bool {
    at_tick && clock.pacing.interval == interval
}

/// Keeps `now` in `last`; whether it differs from what was there.
fn asked_anew(last: &mut Option<Asked>, now: Asked) -> bool {
    last.replace(now) != Some(now)
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    period: u32,
    flags: u32,
) -> HRESULT {
    skip_missed_cap_wait();
    let asked_by_title = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    LAST_TITLE_INTERVAL_NS.store(asked_by_title.as_nanos() as u64, Ordering::Relaxed);
    let interval = effective_interval(asked_by_title);
    let asked = Asked { interval: asked_by_title, period, flags };
    if asked_anew(&mut ASKED.lock().unwrap_or_else(|e| e.into_inner()), asked) {
        tracing::info!(
            ?interval,
            title = ?asked_by_title,
            period,
            flags = format_args!("{flags:#x}"),
            "frame interval: asked by the title (period: the intervals a frame may take to the display)"
        );
    }
    // A new interval starts from now, after the last tick handed out.
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    let mut guard = clock();
    if guard.as_ref().is_some_and(|c| goes_on(c, interval, crate::reflex::start::on())) {
        return S_OK;
    }
    let changed = guard.as_ref().is_none_or(|c| c.pacing.interval != interval);
    let keep_pacer = (!changed)
        .then(|| guard.as_ref().and_then(|prev| prev.pacer.clone()))
        .flatten();
    if keep_pacer.is_none() {
        ADAPTIVE_HOLDING.store(false, Ordering::Relaxed);
    }
    let mut next = Clock::new(
        Instant::now(),
        Pacing::for_interval(interval, spin_margin),
        first,
    );
    next.pacer = keep_pacer;
    *guard = Some(next);
    if changed {
        hold_to_vblanks(None);
    }
    S_OK
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended): on a thread that
/// translates a title list's calls later (`XIAOHU_THIN_LISTS`), the count
/// when the call was made.
///
/// The count is the SUBMIT thread's: that thread moves it when it comes to the
/// frame's token item, behind the present of the frame before. The render
/// thread posts the item and records on, so the first lists of a frame can
/// be recorded while the count still names the frame before it. By the time
/// they are submitted it has moved: they stand behind the item.
#[inline]
pub fn current() -> u64 {
    if OVERRIDE_ON.load(Ordering::Relaxed) {
        let at = FRAME_AT.get();
        if at != 0 {
            return at - 1;
        }
    }
    FRAME.load(Ordering::Relaxed)
}

/// Frames the render thread recorded anew under a token they had: their item
/// moves no count (`crate::reflex::frame_posted`), so they get no heap pass.
pub(crate) static REPEATED: AtomicU64 = AtomicU64::new(0);

/// Whether some thread may stand at another frame than [`FRAME`]
/// ([`set_override`]).
static OVERRIDE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    /// The frame this thread's work belongs to, plus one (0: [`FRAME`]).
    static FRAME_AT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Lets threads stand at a frame of their own ([`set_override`]).
pub(crate) fn enable_override() {
    OVERRIDE_ON.store(true, Ordering::SeqCst);
}

/// [`FRAME`] plus one, as [`set_override`] takes it: what the title's
/// thread sees at a call.
#[inline]
pub(crate) fn global_plus_one() -> u64 {
    FRAME.load(Ordering::Relaxed) + 1
}

/// From now on this thread's [`current`] is `plus_one - 1` (0: the count
/// itself); what it was is returned.
pub(crate) fn set_override(plus_one: u64) -> u64 {
    FRAME_AT.replace(plus_one)
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), how long until it, and the active
/// adaptive flip pacer handle when `kind == FLIP` and `XIAOHU_FRAME_PACER=1`.
fn next_tick(kind: u32) -> (u64, Duration, Pacing, Option<Arc<Mutex<pacer::AdaptivePacer>>>) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| {
        Clock::new(
            Instant::now(),
            Pacing::for_interval(effective_interval(SIXTIETH), spin_margin),
            0,
        )
    });
    let flip_pacer = if kind == FLIP && pacer::enabled() {
        Some(Arc::clone(
            c.pacer
                .get_or_insert_with(|| Arc::new(Mutex::new(pacer::AdaptivePacer::new()))),
        ))
    } else {
        None
    };
    if c.pacing.interval.is_zero() {
        // No wait: every wait ends at once, on a tick of its own.
        let tick = last(kind).load(Ordering::Relaxed) + 1;
        return (tick, Duration::ZERO, c.pacing, flip_pacer);
    }
    let last_tick = last(kind).load(Ordering::Relaxed);
    let (start, first, interval) = if kind == FLIP {
        let hold_ns = if adaptive_holding() { 0 } else { VBLANK_HOLD_NS.load(Ordering::Relaxed) };
        c.flip_schedule(last_tick, hold_ns)
    } else {
        (c.start, c.first, c.pacing.interval)
    };
    let elapsed = start.elapsed().as_nanos();
    let pacing = Pacing { interval, margin: c.pacing.margin };
    let interval_ns = pacing.interval.as_nanos().max(1);
    let tick = (first + (elapsed / interval_ns + 1) as u64).max(last_tick + 1);
    let at = u128::from(tick - first) * interval_ns;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
        pacing,
        flip_pacer,
    )
}

/// Floor frame interval used by the adaptive blocking-flip pacer.
///
/// When a non-zero effective cap is active (e.g. 60/40/30 FPS), uses that cap
/// directly. When uncapped (`interval == 0`), uses the title's requested
/// interval (at least 16.667 ms / 60 Hz) so fast menus (>60 FPS) stay unheld
/// while CPU-bound sub-60 FPS world play can still be smoothed.
fn adaptive_floor_interval(effective: Duration) -> Duration {
    if !effective.is_zero() {
        effective
    } else {
        Duration::from_nanos(LAST_TITLE_INTERVAL_NS.load(Ordering::Relaxed)).max(SIXTIETH)
    }
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    xiaohu_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let (mut tick, mut wait, pacing, flip_pacer) = next_tick(kind);
    let by_driver = kind == FLIP && driver_holds();
    if by_driver {
        // The tick stays the last one: taken again later, the clock is not ahead.
        tick = last(kind).load(Ordering::Relaxed);
        wait = Duration::ZERO;
    }
    let interval = pacing.interval;
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // For the limit at the tick (`XIAOHU_LIMIT_AT_TICK`): when the title came to
    // wait for this flip, and how long it is until the clock's next one.
    let stepped = (kind == FLIP
        && !by_driver
        && !interval.is_zero()
        && flip_pacer.is_none()
        && VBLANK_HOLD_NS.load(Ordering::Relaxed) == 0
        && crate::reflex::start::on())
    .then(|| (crate::host::now_us(), wait));
    let mut passed = false;
    // A poll: its time is up before the clock's next tick can come.
    let _timed = crate::framewaits::call(if pacing.is_poll(limit) {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    // `VICTORY_LATE_WAITS=1` / `XIAOHU_LATE_WAITS=1` sleeps to the next tick.
    static LATE_WAITS: OnceLock<bool> = OnceLock::new();
    let sleep_late = *LATE_WAITS.get_or_init(|| {
        std::env::var("XIAOHU_LATE_WAITS")
            .or_else(|_| std::env::var("VICTORY_LATE_WAITS"))
            .is_ok_and(|v| v.trim() == "1")
    });
    let even = origin && !interval.is_zero() && !pacing.is_poll(limit) && even_pacing();
    let mut reserved = None;
    if even {
        let epoch = EVEN_EPOCH.get_or_init(Instant::now);
        let now = epoch.elapsed().as_nanos() as u64 + 1;
        reserved = reserve_even(&LAST_BEGIN, now, interval.as_nanos() as u64, limit.as_nanos() as u64);
        wait = reserved.map_or(limit + Duration::from_nanos(1), |target| Duration::from_nanos(target - now));
    } else if !sleep_late && limit >= wait && tick > last(kind).load(Ordering::Relaxed) + 1 {
        tick -= 1;
        wait = Duration::ZERO;
        passed = true;
    }

    // Opt-in adaptive blocking-flip pacer (`XIAOHU_FRAME_PACER=1`, default off).
    // Only intercepts successful blocking FLIP waits (`kind == FLIP`, non-poll,
    // within `limit`) and suspends/resets automatically while FG is live, or
    // while the driver's limiter keeps the rate: the two would work against
    // each other. So it does while a minimized window is slowed down, whose
    // 30 a second it would else go on holding once the window is back.
    let native_wait = wait;
    let mut adaptive_sampled = false;
    let mut adaptive_added = Duration::ZERO;
    let mut arrival_now = None;
    if let Some(ref pacer_arc) = flip_pacer {
        let floor = adaptive_floor_interval(interval);
        let blocking_flip = limit >= floor && native_wait <= limit;
        if by_driver || crate::dlssfg::is_live() || crate::minimised::slowed() {
            let now = Instant::now();
            pacer_arc.lock().unwrap_or_else(|e| e.into_inner()).suspend_for_fg(now);
            ADAPTIVE_HOLDING.store(false, Ordering::Relaxed);
        } else if blocking_flip {
            let now = Instant::now();
            arrival_now = Some(now);
            let floor_us = floor.as_micros().min(u128::from(u32::MAX)) as u32;
            let decision = pacer_arc
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_arrival(now, floor_us);
            ADAPTIVE_HOLDING.store(decision.is_some(), Ordering::Relaxed);
            adaptive_sampled = true;
            if let Some(decision) = decision
                && decision.hold > native_wait
            {
                let total = decision.hold.min(limit);
                adaptive_added = total.saturating_sub(native_wait);
                wait = total;
            }
        }
    }

    let use_waitable = timer::enabled()
        && !wait.is_zero()
        && !pacing.is_poll(limit)
        && wait <= limit;
    let mut wake_now = None;
    let slept = if use_waitable {
        let base = arrival_now.unwrap_or_else(Instant::now);
        if let Some(deadline) = base.checked_add(wait) {
            let outcome = timer::wait_until_deadline(deadline, pacing.margin);
            wake_now = Some(outcome.wake);
            let measured = outcome.actual.as_micros() as u64;
            crate::framewaits::slept(measured);
            measured
        } else {
            0
        }
    } else {
        let plan = pacing.split_wait(wait, limit);
        let slept = plan.slept_us();
        crate::framewaits::slept(slept);
        plan.run();
        slept
    };
    if let Some((came, ahead)) = stepped
        && wait <= limit
    {
        let interval = interval.as_micros() as u64;
        let next = came + ahead.as_micros() as u64;
        crate::reflex::start::flipped(came, if passed { next.saturating_sub(interval) } else { next }, interval);
    }
    if kind == FLIP && true_frame_limit() && asked_interval().is_some() {
        // The present does not wait for that limit again, so this is the wait
        // for the cap that `XIAOHU_REFLEX_CPU_PAUSE` goes by.
        crate::reflex::note_paced_us(slept);
    }

    if adaptive_sampled
        && let Some(ref pacer_arc) = flip_pacer
    {
        let release = wake_now.unwrap_or_else(Instant::now);
        let added_us = if !adaptive_added.is_zero() {
            let total_blocked = arrival_now
                .map_or(Duration::ZERO, |start| release.saturating_duration_since(start));
            total_blocked.saturating_sub(native_wait).as_micros() as u64
        } else {
            0
        };
        pacer_arc
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_release(release, added_us, !adaptive_added.is_zero());
    }

    let hr = if wait > limit {
        TIMEOUT
    } else {
        last(kind).fetch_max(tick, Ordering::Relaxed);
        if let Some(target) = reserved {
            let now = EVEN_EPOCH.get().unwrap().elapsed().as_nanos() as u64 + 1;
            if now.saturating_sub(target) >= 2_000_000 {
                LAST_BEGIN.fetch_max(now, Ordering::Relaxed);
            }
        }
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, slept);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        if let Some(hold) = crate::perf_flags::test_frame_count_hold() {
            std::thread::sleep(hold);
        }
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        crate::drawpairs::report();
        pace::begun();
        // The title's frame as it begins one: the origin event's new token.
        xiaohu_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::cardmem::pressure_tick(frame);
        crate::rt::stale_tick(frame);
        crate::resource::idle_residency_tick(frame);
        crate::stall::start();
        crate::ramtrim::start();
        crate::ram_back::start();
        // The frame begins here for Reflex's count of frames. Its submission
        // is marked at its first work (`crate::reflex::submit_started`).
        crate::reflex::submit_begin();
        crate::xell::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// How even the frames are (`VICTORY_TIMER_LOG=1` / `XIAOHU_TIMER_LOG=1`):
/// the times between frame beginnings, logged every 5 s by bands, with the
/// pairs of a short frame next to a long one.
mod pace {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    const BANDS: [f64; 6] = [12.0, 20.0, 28.0, 38.0, 55.0, 70.0];

    struct Stats {
        since: Instant,
        last: Option<Instant>,
        last_ms: f64,
        bands: [u32; 7],
        sum_ms: f64,
        max_ms: f64,
        n: u32,
        alternations: u32,
    }

    static STATS: Mutex<Option<Stats>> = Mutex::new(None);

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            std::env::var("XIAOHU_TIMER_LOG")
                .or_else(|_| std::env::var("VICTORY_TIMER_LOG"))
                .is_ok_and(|v| v.trim() == "1")
        })
    }

    pub(super) fn begun() {
        if !on() {
            return;
        }
        let now = Instant::now();
        let mut stats = STATS.lock().unwrap_or_else(|e| e.into_inner());
        let s = stats.get_or_insert_with(|| Stats {
            since: now,
            last: None,
            last_ms: 0.0,
            bands: [0; 7],
            sum_ms: 0.0,
            max_ms: 0.0,
            n: 0,
            alternations: 0,
        });
        if let Some(last) = s.last.replace(now) {
            let ms = (now - last).as_secs_f64() * 1e3;
            let band = BANDS.iter().position(|&edge| ms < edge).unwrap_or(BANDS.len());
            s.bands[band] += 1;
            s.sum_ms += ms;
            s.max_ms = s.max_ms.max(ms);
            if s.n > 0 && (ms < 20.0 && s.last_ms > 28.0 || ms > 28.0 && s.last_ms < 20.0) {
                s.alternations += 1;
            }
            s.last_ms = ms;
            s.n += 1;
        }
        if now - s.since >= Duration::from_secs(5) && s.n > 0 {
            tracing::info!(
                frames = s.n,
                mean_ms = format_args!("{:.2}", s.sum_ms / f64::from(s.n)),
                max_ms = format_args!("{:.1}", s.max_ms),
                bands = ?s.bands,
                alternations = s.alternations,
                "frame pacing: times between frame beginnings (bands <12, <20, <28, <38, <55, <70, more ms)"
            );
            s.since = now;
            s.bands = [0; 7];
            s.sum_ms = 0.0;
            s.max_ms = 0.0;
            s.n = 0;
            s.alternations = 0;
        }
    }
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

// ============================================================================
// Present-pacing switches & async meter offload (`VICTORY_METER_ASYNC`,
// `VICTORY_SWAP_BUFFERS`), preserving Xiaohu's clean present pacer by default.
// ============================================================================

pub mod pacing {
    use std::sync::mpsc::{SyncSender, TrySendError};
    use std::sync::{Mutex, OnceLock};

    pub const MIN_SWAP_BUFFERS: u32 = 2;
    pub const MAX_SWAP_BUFFERS: u32 = 4;

    /// Bounded queue depth for the async meter worker (`VICTORY_METER_ASYNC` / `XIAOHU_METER_ASYNC`).
    const METER_QUEUE_DEPTH: usize = 16;

    /// Reads a swapchain buffer count (held within `2..=4`); `None` where the
    /// text is no number.
    pub fn parse_swap_buffers(value: &str) -> Option<u32> {
        value.trim().parse::<u32>().ok().map(|n| n.clamp(MIN_SWAP_BUFFERS, MAX_SWAP_BUFFERS))
    }

    /// The swapchain back-buffer count asked for (`XIAOHU_SWAP_BUFFERS`, else
    /// `VICTORY_SWAP_BUFFERS`); `None` where neither names one: unset, blank,
    /// or (said) no number.
    pub fn swap_buffers_asked() -> Option<u32> {
        static COUNT: OnceLock<Option<u32>> = OnceLock::new();
        *COUNT.get_or_init(|| {
            let said = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
            let raw = said("XIAOHU_SWAP_BUFFERS").or_else(|| said("VICTORY_SWAP_BUFFERS"))?;
            let count = parse_swap_buffers(&raw);
            match count {
                Some(buffers) => tracing::info!(
                    buffers,
                    "swap chain back buffers overridden (VICTORY_SWAP_BUFFERS / XIAOHU_SWAP_BUFFERS)"
                ),
                None => tracing::warn!("XIAOHU_SWAP_BUFFERS: {raw:?} is not a number, the default is kept; use 2 to 4"),
            }
            count
        })
    }

    /// Whether periodic 1 s / 5 s `Meter::frame` telemetry/logging runs off the
    /// present/submit thread (`XIAOHU_METER_ASYNC` / `VICTORY_METER_ASYNC`; ON
    /// by default).
    pub fn meter_async() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = xiaohu_core::switch::asked_either("XIAOHU_METER_ASYNC", "VICTORY_METER_ASYNC").unwrap_or(true);
            if !on {
                tracing::info!(
                    "frame meter 1s/5s telemetry and logging on the present thread (VICTORY_METER_ASYNC=0 / XIAOHU_METER_ASYNC=0)"
                );
            }
            on
        })
    }

    struct MeterWorker {
        tx: Mutex<SyncSender<Box<dyn FnOnce() + Send + 'static>>>,
    }

    impl MeterWorker {
        fn spawn(name: &str, depth: usize) -> Option<Self> {
            let (tx, rx) =
                std::sync::mpsc::sync_channel::<Box<dyn FnOnce() + Send + 'static>>(depth);
            let spawned = std::thread::Builder::new().name(name.to_owned()).spawn(move || {
                #[cfg(windows)]
                {
                    use windows_sys::Win32::System::Threading::{
                        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                    };
                    // SAFETY: current thread handle with a standard Win32 priority constant.
                    unsafe {
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    }
                }
                for job in rx {
                    job();
                }
            });
            match spawned {
                Ok(_) => Some(Self { tx: Mutex::new(tx) }),
                Err(e) => {
                    tracing::warn!(error = %e, "could not start {name} worker; running meter inline");
                    None
                }
            }
        }

        fn try_submit(
            &self,
            job: Box<dyn FnOnce() + Send + 'static>,
        ) -> Result<(), Box<dyn FnOnce() + Send + 'static>> {
            let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner());
            match tx.try_send(job) {
                Ok(()) => Ok(()),
                Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) => Err(job),
            }
        }
    }

    static METER_WORKER: OnceLock<Option<MeterWorker>> = OnceLock::new();

    fn meter_worker() -> Option<&'static MeterWorker> {
        METER_WORKER
            .get_or_init(|| MeterWorker::spawn("xiaohu-meter", METER_QUEUE_DEPTH))
            .as_ref()
    }

    pub(super) fn prewarm_meter() {
        let _ = meter_worker();
    }

    /// Submits a periodic telemetry/logging job to `"xiaohu-meter"` without blocking
    /// the submit/present thread. Falls back to inline execution if the worker could
    /// not spawn or its bounded queue is full (no report line is ever lost).
    pub fn submit_meter_job(job: impl FnOnce() + Send + 'static) {
        let boxed: Box<dyn FnOnce() + Send + 'static> = Box::new(job);
        if let Some(worker) = meter_worker() {
            if let Err(unplaced) = worker.try_submit(boxed) {
                unplaced();
            }
        } else {
            boxed();
        }
    }

    #[test]
    fn prewarm_respects_meter_mode() {
        const CHILD: &str = "XIAOHU_TEST_PREWARM_METER_EXPECTED";
        if let Ok(expected) = std::env::var(CHILD) {
            assert!(METER_WORKER.get().is_none());
            super::prewarm_present();
            match expected.as_str() {
                "1" => assert!(matches!(METER_WORKER.get(), Some(Some(_)))),
                "0" => assert!(METER_WORKER.get().is_none()),
                _ => panic!("unexpected prewarm expectation"),
            }
            return;
        }

        // Each child starts with fresh read-once process configuration.
        for (prewarm, meter, expected) in [
            ("0", None, "0"),
            ("1", Some("0"), "0"),
            ("1", None, "1"),
            ("1", Some("1"), "1"),
            ("1", Some("on"), "1"),
            ("1", Some("true"), "1"),
            ("1", Some(""), "1"),
            ("1", Some("off"), "0"),
        ] {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "frame::pacing::prewarm_respects_meter_mode"])
                .env(CHILD, expected)
                .env("XIAOHU_PREWARM_PRESENT", prewarm)
                .env_remove("VICTORY_METER_ASYNC")
                .env_remove("XIAOHU_METER_ASYNC");
            if let Some(meter) = meter {
                cmd.env("VICTORY_METER_ASYNC", meter);
            }
            assert!(cmd.status().unwrap().success(), "prewarm={prewarm} meter={meter:?}");
        }
    }

    #[test]
    fn meter_spawn_failure_runs_inline() {
        const CHILD: &str = "XIAOHU_TEST_METER_SPAWN_FAILURE";
        if std::env::var_os(CHILD).is_some() {
            // Inject the cached result of a failed spawn in this isolated process.
            assert!(METER_WORKER.set(None).is_ok());
            let caller = std::thread::current().id();
            let (tx, rx) = std::sync::mpsc::channel();
            submit_meter_job(move || tx.send(std::thread::current().id()).unwrap());
            assert_eq!(rx.try_recv().unwrap(), caller);
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "frame::pacing::meter_spawn_failure_runs_inline"])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(test)]
    pub(super) fn test_worker_fifo_and_overflow() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};

        let worker = MeterWorker::spawn("test-xiaohu-meter", 2).expect("spawn worker");
        let order = Arc::new(Mutex::new(Vec::new()));
        let gate_enter = Arc::new(Barrier::new(2));
        let gate_release = Arc::new(Barrier::new(2));
        {
            let order = Arc::clone(&order);
            let enter = Arc::clone(&gate_enter);
            let release = Arc::clone(&gate_release);
            assert!(
                worker
                    .try_submit(Box::new(move || {
                        order.lock().unwrap().push(1);
                        enter.wait();
                        release.wait();
                    }))
                    .is_ok()
            );
        }
        gate_enter.wait();
        for id in [2usize, 3] {
            let order = Arc::clone(&order);
            assert!(
                worker
                    .try_submit(Box::new(move || {
                        order.lock().unwrap().push(id);
                    }))
                    .is_ok()
            );
        }
        let overflow = Arc::new(AtomicUsize::new(0));
        let overflow_c = Arc::clone(&overflow);
        let err = worker.try_submit(Box::new(move || {
            overflow_c.fetch_add(1, Ordering::SeqCst);
        }));
        assert!(err.is_err());
        if let Err(fallback) = err {
            fallback();
        }
        assert_eq!(overflow.load(Ordering::SeqCst), 1);
        gate_release.wait();
        let done = Arc::new(Barrier::new(2));
        let done_w = Arc::clone(&done);
        loop {
            let done_c = Arc::clone(&done_w);
            if worker.try_submit(Box::new(move || { done_c.wait(); })).is_ok() {
                break;
            }
            std::thread::yield_now();
        }
        done.wait();
        assert_eq!(*order.lock().unwrap(), vec![1, 2, 3]);
    }
}

// ============================================================================
// Silent FG skip/drop telemetry (`skipped_gen=`) & FG rescue state machine
// so `REPORT.cmd` always surfaces why frame generation dropped.
// ============================================================================

pub mod fg_telemetry {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Mutex, OnceLock};
    use std::time::Instant;

    const EVERY_MS: u64 = 1_000;

    /// Atomic 1-line-per-second rate limiter for FG drop warnings.
    pub struct Limit {
        count: AtomicU64,
        last_ms: AtomicU64,
    }

    impl Limit {
        pub const fn new() -> Self {
            Self {
                count: AtomicU64::new(0),
                last_ms: AtomicU64::new(0),
            }
        }

        pub fn note(&self, now_ms: u64) -> Option<u64> {
            self.count.fetch_add(1, Relaxed);
            let now = now_ms + 1;
            let last = self.last_ms.load(Relaxed);
            if last != 0 && now < last.saturating_add(EVERY_MS) {
                return None;
            }
            self.last_ms
                .compare_exchange(last, now, Relaxed, Relaxed)
                .ok()?;
            Some(self.count.swap(0, Relaxed))
        }
    }

    impl Default for Limit {
        fn default() -> Self {
            Self::new()
        }
    }

    static UNTAGGED_LIMIT: Limit = Limit::new();
    static UNTAGGED_TOTAL: AtomicU64 = AtomicU64::new(0);
    static ONE_SHOWN_LIMIT: Limit = Limit::new();
    static ONE_SHOWN_TOTAL: AtomicU64 = AtomicU64::new(0);
    static SHORTFALL_LIMIT: Limit = Limit::new();
    static SKIPPED_GEN_TOTAL: AtomicU64 = AtomicU64::new(0);
    static LAST_REASON: Mutex<Option<&'static str>> = Mutex::new(None);

    fn now_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    fn note_reason(reason: &'static str) {
        *LAST_REASON.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
    }

    /// Returns the most recently recorded FG skip/drop reason, if any.
    pub fn last_drop_reason() -> Option<&'static str> {
        *LAST_REASON.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Cumulative generated-frame drop counts since startup: `(one_shown_total, untagged_total)`.
    pub fn totals() -> (u64, u64) {
        (ONE_SHOWN_TOTAL.load(Relaxed), UNTAGGED_TOTAL.load(Relaxed))
    }

    /// Cumulative individual generated frames silently skipped or dropped while
    /// frame generation was active (`skipped_gen=`).
    pub fn skipped_gen_total() -> u64 {
        SKIPPED_GEN_TOTAL.load(Relaxed)
    }

    /// Expected total frames shown per rendered frame given `requested_times` (2..=6)
    /// and the adapter's reported `generate_max` (0 if unknown).
    pub const fn expected_shown(requested_times: u32, generate_max: u32) -> u32 {
        let req = if requested_times < 2 { 2 } else { requested_times };
        if generate_max > 0 {
            let cap = generate_max.saturating_add(1);
            let min = if req < cap { req } else { cap };
            if min < 2 { 2 } else { min }
        } else {
            req
        }
    }

    /// Classifies a present with FG on from state query `(code, shown, expected)`:
    /// returns `(full_drop_present, skipped_generated_frames)`.
    /// - `code == 0 || code == 39` (`ok` or `eWarnOutOfVRAM`): `shown <= 1` is a full
    ///   drop (`expected - 1` lost); `1 < shown < expected` is a partial MFG shortfall.
    /// - Any other non-zero `code`: treat as full drop (`expected - 1` lost) so VRAM
    ///   exhaustion never silently reports `0 dropped`.
    pub const fn classify_fg_loss(code: i32, shown: u32, expected: u32) -> (bool, u64) {
        let expected = if expected < 2 { 2 } else { expected };
        if code != 0 && code != 39 {
            return (true, (expected - 1) as u64);
        }
        if shown <= 1 {
            (true, (expected - 1) as u64)
        } else if shown < expected {
            (false, (expected - shown) as u64)
        } else {
            (false, 0)
        }
    }

    /// Records a present that ran with FG on without depth/motion vector inputs tagged.
    pub fn record_untagged(frame: u64, path: &'static str, why: &'static str) {
        note_reason(why);
        let total = UNTAGGED_TOTAL.fetch_add(1, Relaxed) + 1;
        if let Some(count) = UNTAGGED_LIMIT.note(now_ms()) {
            tracing::warn!(
                frame,
                path,
                why,
                count,
                total,
                "DLSS Frame Generation asked for a present without depth or motion vectors tagged (count: since the last such line)"
            );
        }
    }

    /// Names the currently active frame generator for shortfall warning lines.
    pub(crate) fn dropped_gen_label(running: Option<crate::dlssfg::Generator>) -> &'static str {
        match running {
            Some(crate::dlssfg::Generator::Dlss) => "DLSS Frame Generation",
            Some(crate::dlssfg::Generator::Fsr) => "FSR Frame Generation",
            Some(crate::dlssfg::Generator::Mvfg) => "MVFG Frame Generation",
            None => "Frame Generation",
        }
    }

    /// Records generated frames dropped directly by the pacer/queue (e.g. resize,
    /// late frame overwrite, no inputs, no camera, or generation failure) so
    /// `skipped_gen=` surfaces exact drop causes even without Streamline `GetState`.
    pub fn record_dropped_gen(frame: u64, count: u64, reason: &'static str) {
        if count == 0 {
            return;
        }
        note_reason(reason);
        let skipped_total = SKIPPED_GEN_TOTAL.fetch_add(count, Relaxed) + count;
        if let Some(burst) = SHORTFALL_LIMIT.note(now_ms()) {
            let label = dropped_gen_label(crate::dlssfg::running());
            tracing::warn!(
                target: "xiaohu_gpu::streamline::untagged",
                frame,
                reason,
                dropped = count,
                events = burst,
                skipped_total,
                skipped_gen = skipped_total,
                "{label}: showed fewer generated frames than requested (skipped_total={skipped_total}, skipped_gen={skipped_total}, reason={reason})"
            );
        }
    }

    /// Records a present with FG on that showed no generated frame (`shown <= 1`).
    pub fn record_one_shown(frame: u64, path: &'static str, shown: u32) {
        note_reason("one_shown");
        let total = ONE_SHOWN_TOTAL.fetch_add(1, Relaxed) + 1;
        if let Some(count) = ONE_SHOWN_LIMIT.note(now_ms()) {
            let thread = std::thread::current();
            #[cfg(windows)]
            let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            #[cfg(not(windows))]
            let tid = 0u32;
            tracing::warn!(
                frame,
                path,
                shown,
                tid,
                thread = thread.name().unwrap_or("unnamed"),
                count,
                total,
                skipped_gen = skipped_gen_total(),
                "DLSS Frame Generation: a present with it on showed no generated frame (count: since the last such line)"
            );
        }
    }

    /// Records any generated frames silently skipped or dropped on a present with FG on.
    /// Fast path touches no atomics when `code` is `0`/`39` and `shown >= expected`.
    pub fn record_loss(frame: u64, path: &'static str, code: i32, shown: u32, expected: u32) {
        let (full_drop, skipped) = classify_fg_loss(code, shown, expected);
        if skipped == 0 {
            return;
        }
        let reason = if code == 39 {
            "vram_warn"
        } else if code != 0 {
            "state_error"
        } else if full_drop {
            "full_drop"
        } else {
            "mfg_shortfall"
        };
        note_reason(reason);
        let skipped_total = SKIPPED_GEN_TOTAL.fetch_add(skipped, Relaxed) + skipped;
        if full_drop {
            record_one_shown(frame, path, if code == 0 || code == 39 { shown } else { 0 });
        } else if let Some(count) = SHORTFALL_LIMIT.note(now_ms()) {
            tracing::warn!(
                frame,
                path,
                code,
                shown,
                expected,
                reason,
                count,
                skipped_gen = skipped_total,
                "DLSS Frame Generation: a present with it on showed fewer generated frames than requested (count: since the last such line)"
            );
        }
    }

    /// Emits the periodic summary line in the exact format parsed by `REPORT.cmd`
    /// (`skipped_gen=` always surfaced alongside `drops_total=` and `untagged=`).
    pub fn log_summary(
        on: u64,
        off: u64,
        shown: u64,
        status: u32,
        reflex_on: bool,
        pcl_on: bool,
        extra: &str,
    ) {
        let (drops_total, untagged_total) = totals();
        let skipped_gen = skipped_gen_total();
        tracing::info!(
            "DLSS Frame Generation: {on} presents with it on, {off} off, {shown} frames shown by it (status {status:#x}, drops_total={drops_total}, untagged={untagged_total}, reflex={reflex_on}, pcl={pcl_on}, skipped_gen={skipped_gen}){extra}"
        );
    }

    // ------------------------------------------------------------------------
    // Frame-generation rescue state machine (`VICTORY_FG_RESCUE` / `XIAOHU_FG_RESCUE`)
    // ------------------------------------------------------------------------

    pub const RESCUE_COUNT: usize = 4;
    pub const RESCUE_WINDOW_MS: u64 = 60_000;
    pub const RESCUE_EVERY_MS: u64 = 30_000;
    pub const RESCUE_TAG_AGE_MS: u64 = 1_000;
    pub const RESCUE_OFF_FIRST_MS: u64 = 500;
    pub const RESCUE_OFF_SECOND_MS: u64 = 2_000;
    pub const RESCUE_WATCH_MS: u64 = 10_000;

    pub struct RescueSwitches {
        pub on: bool,
        pub at_ms: Option<u64>,
        pub at_long_ms: Option<u64>,
    }

    impl RescueSwitches {
        pub const fn any(&self) -> bool {
            self.on || self.at_ms.is_some() || self.at_long_ms.is_some()
        }
    }

    fn seconds_env(primary: &str, alias: &str) -> Option<u64> {
        std::env::var(primary)
            .or_else(|_| std::env::var(alias))
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(|s| (s * 1000.0) as u64)
    }

    pub fn rescue_switches() -> &'static RescueSwitches {
        static SWITCHES: OnceLock<RescueSwitches> = OnceLock::new();
        SWITCHES.get_or_init(|| {
            let on = std::env::var("XIAOHU_FG_RESCUE")
                .or_else(|_| std::env::var("VICTORY_FG_RESCUE"))
                .is_ok_and(|v| v.trim() == "1");
            let at_ms = seconds_env("XIAOHU_FG_RESCUE_AT", "VICTORY_FG_RESCUE_AT");
            let at_long_ms = seconds_env("XIAOHU_FG_RESCUE_AT_LONG", "VICTORY_FG_RESCUE_AT_LONG");
            let s = |ms: Option<u64>| ms.map(|ms| ms as f64 / 1000.0);
            tracing::info!(
                on,
                at_s = s(at_ms),
                at_long_s = s(at_long_ms),
                count = RESCUE_COUNT,
                window_s = RESCUE_WINDOW_MS / 1000,
                every_s = RESCUE_EVERY_MS / 1000,
                first_off_s = RESCUE_OFF_FIRST_MS as f64 / 1000.0,
                second_off_s = RESCUE_OFF_SECOND_MS as f64 / 1000.0,
                watch_s = RESCUE_WATCH_MS / 1000,
                "frame generation rescue: off for a moment and on again when presents keep showing one frame with a missing tag (VICTORY_FG_RESCUE / XIAOHU_FG_RESCUE)"
            );
            RescueSwitches { on, at_ms, at_long_ms }
        })
    }

    static TAG_MISSES: AtomicU64 = AtomicU64::new(0);
    static TAG_MISSED_MS: AtomicU64 = AtomicU64::new(0);

    /// Records a missing-tag error reported by the FG runtime (lock-free, any thread).
    pub fn note_tag_error(text: &str) {
        if rescue_switches().any() && text.contains("Failed to find global tag") {
            TAG_MISSED_MS.store(crate::host::now_ms(), Relaxed);
            TAG_MISSES.fetch_add(1, Relaxed);
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RescueWhy {
        Kept { count: usize, span_ms: u64 },
        CameBack { after_ms: u64 },
        Forced { after_ms: u64 },
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum RescuePhase {
        #[default]
        Idle,
        Off { attempt: u8, began_ms: u64, until_ms: u64 },
        Back { attempt: u8 },
        Watch { attempt: u8, on_ms: u64 },
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RescueStep {
        Began { attempt: u8, off_ms: u64, why: RescueWhy },
        OffOver { attempt: u8, held_ms: u64 },
        CameBack { attempt: u8, after_ms: u64 },
        StayedAway { attempt: u8 },
    }

    #[derive(Default)]
    pub struct Rescue {
        seen: Vec<u64>,
        tags_taken: u64,
        short_ms: Option<u64>,
        cycle_ms: Option<u64>,
        world_ms: Option<u64>,
        forced_done: bool,
        forced_long_done: bool,
        pub phase: RescuePhase,
    }

    impl Rescue {
        pub const fn new() -> Self {
            Self {
                seen: Vec::new(),
                tags_taken: 0,
                short_ms: None,
                cycle_ms: None,
                world_ms: None,
                forced_done: false,
                forced_long_done: false,
                phase: RescuePhase::Idle,
            }
        }

        pub fn switched(&mut self, on: bool, now: impl FnOnce() -> u64) {
            self.seen.clear();
            self.short_ms = None;
            if on && let RescuePhase::Back { attempt } = self.phase {
                self.phase = RescuePhase::Watch {
                    attempt,
                    on_ms: now(),
                };
            }
        }

        fn begin(&mut self, now_ms: u64, attempt: u8, why: RescueWhy) -> RescueStep {
            let off_ms = if attempt == 1 {
                RESCUE_OFF_FIRST_MS
            } else {
                RESCUE_OFF_SECOND_MS
            };
            if attempt == 1 || matches!(why, RescueWhy::Forced { .. }) {
                self.cycle_ms = Some(now_ms);
            }
            self.seen.clear();
            self.short_ms = None;
            self.phase = RescuePhase::Off {
                attempt,
                began_ms: now_ms,
                until_ms: now_ms + off_ms,
            };
            RescueStep::Began {
                attempt,
                off_ms,
                why,
            }
        }

        pub fn hold(&mut self, now_ms: u64) -> (bool, Option<RescueStep>) {
            let RescuePhase::Off {
                attempt,
                began_ms,
                until_ms,
            } = self.phase
            else {
                return (false, None);
            };
            if now_ms < until_ms {
                return (true, None);
            }
            self.phase = RescuePhase::Back { attempt };
            (
                false,
                Some(RescueStep::OffOver {
                    attempt,
                    held_ms: now_ms - began_ms,
                }),
            )
        }

        pub fn note(&mut self, now_ms: u64, short: bool, tag_missed: bool) -> Option<RescueStep> {
            if !(short && tag_missed) || self.phase != RescuePhase::Idle {
                return None;
            }
            self.seen.push(now_ms);
            self.seen
                .retain(|&t| now_ms.saturating_sub(t) < RESCUE_WINDOW_MS);
            if self.seen.len() < RESCUE_COUNT
                || self
                    .cycle_ms
                    .is_some_and(|c| now_ms.saturating_sub(c) < RESCUE_EVERY_MS)
            {
                return None;
            }
            let why = RescueWhy::Kept {
                count: self.seen.len(),
                span_ms: now_ms.saturating_sub(self.seen[0]),
            };
            Some(self.begin(now_ms, 1, why))
        }

        pub fn forced(
            &mut self,
            now_ms: u64,
            at_ms: Option<u64>,
            at_long_ms: Option<u64>,
        ) -> Option<RescueStep> {
            let world = *self.world_ms.get_or_insert(now_ms);
            if matches!(self.phase, RescuePhase::Off { .. } | RescuePhase::Back { .. }) {
                return None;
            }
            let after_ms = now_ms.saturating_sub(world);
            let due = |at: Option<u64>, done: bool| !done && at.is_some_and(|at| after_ms >= at);
            if due(at_ms, self.forced_done) {
                self.forced_done = true;
                return Some(self.begin(now_ms, 1, RescueWhy::Forced { after_ms }));
            }
            if due(at_long_ms, self.forced_long_done) {
                self.forced_long_done = true;
                return Some(self.begin(now_ms, 2, RescueWhy::Forced { after_ms }));
            }
            None
        }

        pub fn watch(&mut self, now_ms: u64, missed_ms: u64) -> Vec<RescueStep> {
            let (attempt, on_ms) = match self.phase {
                RescuePhase::Watch { attempt, on_ms } => (attempt, on_ms),
                RescuePhase::Back { attempt } => {
                    self.phase = RescuePhase::Watch {
                        attempt,
                        on_ms: now_ms,
                    };
                    return Vec::new();
                }
                _ => return Vec::new(),
            };
            if missed_ms >= on_ms && missed_ms > 0 && missed_ms - on_ms <= RESCUE_WATCH_MS {
                let after_ms = missed_ms - on_ms;
                let came = RescueStep::CameBack { attempt, after_ms };
                if attempt == 1 {
                    return vec![
                        came,
                        self.begin(now_ms, 2, RescueWhy::CameBack { after_ms }),
                    ];
                }
                self.phase = RescuePhase::Idle;
                return vec![came];
            }
            if now_ms.saturating_sub(on_ms) > RESCUE_WATCH_MS {
                self.phase = RescuePhase::Idle;
                return vec![RescueStep::StayedAway { attempt }];
            }
            Vec::new()
        }

        pub fn paired(
            &mut self,
            now_ms: u64,
            short_now: bool,
            misses: u64,
            missed_ms: u64,
        ) -> (bool, bool) {
            if short_now {
                self.short_ms = Some(now_ms);
            }
            let short = self
                .short_ms
                .is_some_and(|s| now_ms.saturating_sub(s) <= RESCUE_TAG_AGE_MS);
            let tag_missed = misses != self.tags_taken
                && now_ms.saturating_sub(missed_ms) <= RESCUE_TAG_AGE_MS;
            if short && tag_missed {
                self.tags_taken = misses;
                self.short_ms = None;
            }
            (short, tag_missed)
        }

        pub fn holding(&mut self, frame: u32) -> bool {
            if !matches!(self.phase, RescuePhase::Off { .. }) {
                return false;
            }
            let (held, step) = self.hold(crate::host::now_ms());
            if let Some(step) = step {
                log_rescue_step(frame, step);
            }
            held
        }

        pub fn switched_now(&mut self, on: bool) {
            self.switched(on, crate::host::now_ms);
        }

        pub fn after_present(&mut self, frame: u32, shown: u32, asked: u32) {
            let switches = rescue_switches();
            if !switches.any() {
                return;
            }
            let now = crate::host::now_ms();
            let mut steps: Vec<RescueStep> = self
                .forced(now, switches.at_ms, switches.at_long_ms)
                .into_iter()
                .collect();
            if steps.is_empty() {
                steps = self.watch(now, TAG_MISSED_MS.load(Relaxed));
            }
            if steps.is_empty() && switches.on && self.phase == RescuePhase::Idle {
                let (short, tag_missed) = self.paired(
                    now,
                    shown < asked,
                    TAG_MISSES.load(Relaxed),
                    TAG_MISSED_MS.load(Relaxed),
                );
                steps.extend(self.note(now, short, tag_missed));
            }
            for step in steps {
                log_rescue_step(frame, step);
            }
        }
    }

    pub fn needs_after_present(shown: u32, asked: u32) -> bool {
        let s = rescue_switches();
        if !s.any() {
            return false;
        }
        s.at_ms.is_some()
            || s.at_long_ms.is_some()
            || shown < asked
            || TAG_MISSES.load(Relaxed) != 0
    }

    fn log_rescue_step(frame: u32, step: RescueStep) {
        let s = |ms: u64| ms as f64 / 1000.0;
        match step {
            RescueStep::Began {
                attempt,
                off_ms,
                why,
            } => {
                let (why, count, seconds) = match why {
                    RescueWhy::Kept { count, span_ms } => (
                        "presents kept showing one frame with a missing tag",
                        count,
                        s(span_ms),
                    ),
                    RescueWhy::CameBack { after_ms } => {
                        ("the mode came back after attempt 1", 0, s(after_ms))
                    }
                    RescueWhy::Forced { after_ms } => (
                        "forced after the world (VICTORY_FG_RESCUE_AT / _AT_LONG)",
                        0,
                        s(after_ms),
                    ),
                };
                tracing::info!(
                    frame,
                    attempt,
                    off_s = s(off_ms),
                    why,
                    one_frame_presents = count,
                    seconds,
                    "frame generation rescue: attempt {attempt} of 2: frame generation off for {} s, then on again",
                    s(off_ms)
                );
            }
            RescueStep::OffOver { attempt, held_ms } => tracing::info!(
                frame,
                attempt,
                held_s = s(held_ms),
                "frame generation rescue: attempt {attempt}'s off is over; on again at the next present with an upscaling"
            ),
            RescueStep::CameBack { attempt, after_ms } => tracing::info!(
                frame,
                attempt,
                seconds = s(after_ms),
                "frame generation rescue: the mode came back after attempt {attempt}'s switch-on; {}",
                if attempt == 1 {
                    "attempt 2 follows"
                } else {
                    "no more attempts in this cycle (the next no sooner than 30 s after its start)"
                }
            ),
            RescueStep::StayedAway { attempt } => tracing::info!(
                frame,
                attempt,
                "frame generation rescue: the mode did not come back within 10 s of attempt {attempt}'s switch-on; the cycle is over"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_deadline_after_long_fg_frames_at_30_fps() {
        let cap = Duration::from_nanos(33_333_333);
        let mut previous = Instant::now();
        for work_ms in [40, 40, 12, 34, 40] {
            let work = Duration::from_millis(work_ms);
            let arrival = previous + work;
            let deadline = cap_deadline(Some(previous), arrival, cap, true);
            assert_eq!(deadline - previous, work.max(cap));
            previous = deadline;
        }
    }

    #[test]
    fn cap_deadline_after_oversleep() {
        let target = Instant::now();
        let interval = Duration::from_millis(16);
        let wake = target + Duration::from_millis(3);
        let mut next = Some(target);
        record_cap_wake(&mut next, target, wake);
        assert_eq!(cap_deadline(next, wake, interval, true), wake + interval);
        let late = wake + interval * 3;
        assert_eq!(cap_deadline(next, late, interval, true), late);

        let mut reserved = Some(target + interval);
        record_cap_wake(&mut reserved, target, wake);
        assert_eq!(reserved, Some(target + interval));
    }

    #[test]
    fn cap_deadline_after_miss() {
        let start = Instant::now();
        let interval = Duration::from_millis(25);
        let due = start + interval;
        assert_eq!(cap_deadline(None, start, interval, true), start);
        assert_eq!(cap_deadline(Some(start), start, interval, true), due);
        for arrival in [due, due + Duration::from_micros(1), due + interval * 8] {
            let deadline = cap_deadline(Some(start), arrival, interval, true);
            assert_eq!(deadline, arrival);
            assert_eq!(cap_deadline(Some(deadline), arrival, interval, true), arrival + interval);
            assert_eq!(cap_deadline(Some(start), arrival, interval, false), arrival + interval);
        }
    }

    #[test]
    fn frames_just_short_of_the_cap_keep_their_own_pace_by_default() {
        if ["XIAOHU_SKIP_MISSED_CAP_WAIT", "VICTORY_SKIP_MISSED_CAP_WAIT"].iter().any(|k| std::env::var_os(k).is_some()) {
            return;
        }
        let cap = Duration::from_nanos(16_666_667);
        let work = Duration::from_millis(18);
        let mut released = Instant::now();
        for _ in 0..5 {
            let next = cap_deadline(Some(released), released + work, cap, skip_missed_cap_wait());
            assert_eq!(next - released, work, "not {:?}", work + cap);
            released = next;
        }
    }

    #[test]
    fn an_uncapped_choice_says_when_it_takes_the_asked_cap() {
        const ASKED: u64 = 22_222_222;
        assert!(takes_asked_cap(u64::MAX, ASKED), "at the start: not read yet");
        assert!(takes_asked_cap(ASKED, ASKED));
        assert!(!takes_asked_cap(0, ASKED), "gone already: said once");
        assert!(!takes_asked_cap(16_666_667, ASKED), "another cap, set live");
        assert!(!takes_asked_cap(u64::MAX, 0), "none was asked for");
    }

    /// What the title makes of a frame-rate setting on its 60 Hz television
    /// (`+0x247ab10`): `clamp(60 / fps, 1, 4)`, 1 above 60, into its table.
    fn by_the_titles_table(fps: u32) -> Duration {
        let part = if fps <= 60 { (60 / fps).clamp(1, 4) } else { 1 };
        Duration::from_micros([16_667, 33_333, 50_000, 66_667][part as usize - 1])
    }

    #[test]
    fn a_chosen_frame_rate_is_the_one_kept() {
        // (Every place on the menu's bar and every number a file may hold: 47 and 97 as well as 60.)
        for fps in 10..=999 {
            let title = by_the_titles_table(fps);
            let limit = limit_interval(f64::from(fps));
            // Older launchers set an interval of 0 beside a rate above 60: the rate counts.
            let kept = interval_of(MENU_FOLLOW_TITLE, limit, || Some(Duration::ZERO), title);
            let asked = Duration::from_secs_f64(1.0 / f64::from(fps));
            assert!(kept.abs_diff(asked) < Duration::from_nanos(2), "{fps}: {kept:?}");
            // With the switch off: what the title makes of it, as before.
            assert_eq!(interval_of(MENU_FOLLOW_TITLE, None, || None, title), title);
        }
        assert_eq!(by_the_titles_table(40), SIXTIETH, "why 40 ran at 60");
        assert_eq!(by_the_titles_table(25), Duration::from_micros(33_333), "why 25 ran at 30");
        assert_eq!(by_the_titles_table(120), SIXTIETH, "why 120 ran at 60");
        for none in [0.0, 9.0, 1000.0, f64::NAN] {
            assert_eq!(limit_interval(none), None, "{none}");
        }
    }

    /// "Default (Title)" picked in the menu of a game started with a cap, or
    /// uncapped (which sets an interval of 0), is the title's own rate.
    #[test]
    fn a_choice_while_playing_takes_the_place_of_the_switches() {
        for fps in [None, Some(30.0), Some(90.0)] {
            assert!(takes_over(fps, true, true), "{fps:?}");
            assert!(!takes_over(fps, false, true), "{fps:?}: at the start");
            assert!(!takes_over(fps, true, false), "{fps:?}: as before");
        }
        assert!(!takes_over(Some(1000.0), true, true), "uncapped takes the cap away itself");

        let title = Duration::from_micros(33_333);
        assert_eq!(interval_of(MENU_DEFAULT, None, || None, title), title);
    }

    #[test]
    fn uncapped_and_default_go_as_before() {
        let cap = Duration::from_millis(25);
        assert_eq!(interval_of(MENU_UNCAPPED, None, || None, SIXTIETH), Duration::ZERO);
        assert_eq!(interval_of(MENU_DEFAULT, None, || None, SIXTIETH), SIXTIETH);
        assert_eq!(interval_of(MENU_DEFAULT, Some(cap), || None, SIXTIETH), cap);
        assert_eq!(interval_of(MENU_DEFAULT, Some(cap), || Some(Duration::ZERO), SIXTIETH), Duration::ZERO);
    }

    #[test]
    fn a_frame_the_clock_held_does_not_wait_again_at_the_present() {
        let cap = Duration::from_nanos(16_666_667);
        for clock in [cap, SIXTIETH, Duration::from_millis(25), Duration::from_nanos(16_666_000)] {
            assert!(paced_already(8, 7, Some(clock), cap), "{clock:?}");
            assert!(!paced_already(7, 7, Some(clock), cap), "no wait for a flip since the last present");
        }
        // The clock does not run, stands at no wait, or is faster than the cap.
        for clock in [None, Some(Duration::ZERO), Some(Duration::from_micros(8_333))] {
            assert!(!paced_already(8, 7, clock, cap), "{clock:?}");
        }
    }

    /// Two clocks of one rate, one behind the other: after one late frame the
    /// second holds every later frame, for good. That is the wait left out.
    #[test]
    fn a_second_clock_would_hold_every_frame_after_a_late_one() {
        let cap = Duration::from_millis(25);
        let start = Instant::now();
        let mut next = None;
        let mut held = Vec::new();
        for frame in 0..6u32 {
            let late = if frame == 1 { Duration::from_millis(10) } else { Duration::ZERO };
            let arrival = start + cap * frame + late;
            let due = cap_deadline(next, arrival, cap, true);
            next = Some(due);
            held.push(due - arrival);
        }
        assert_eq!(held[..2], [Duration::ZERO; 2]);
        assert_eq!(held[2..], [Duration::from_millis(10); 4]);
    }

    #[test]
    fn parse_ms_and_fps_cap_validate_bounds() {
        assert_eq!(parse_ms("16.667"), Some(Duration::from_micros(16_667)));
        assert_eq!(parse_ms("0"), Some(Duration::ZERO));
        assert_eq!(parse_ms("-1"), None);
        assert_eq!(parse_ms("1001"), None);
        assert_eq!(parse_ms("NaN"), None);

        assert_eq!(parse_fps_cap("60"), Some(Duration::from_nanos(16_666_667)));
        assert_eq!(parse_fps_cap("120"), Some(Duration::from_nanos(8_333_333)));
        assert_eq!(parse_fps_cap("10"), Some(Duration::from_nanos(100_000_000)));
        assert_eq!(parse_fps_cap("9.9"), None);
        assert_eq!(parse_fps_cap("3"), None);
        assert_eq!(parse_fps_cap("0"), None);
        assert_eq!(parse_fps_cap("-60"), None);
        assert_eq!(parse_fps_cap("2000"), None);
    }

    #[test]
    fn an_interval_asked_for_is_new_only_when_something_of_it_changed() {
        let first = Asked { interval: SIXTIETH, period: 2, flags: 0 };
        let mut last = None;
        assert!(asked_anew(&mut last, first));
        assert!(!asked_anew(&mut last, first));
        for changed in [
            Asked { interval: 2 * SIXTIETH, ..first },
            Asked { period: 3, ..first },
            Asked { flags: 1, ..first },
        ] {
            assert!(asked_anew(&mut last, changed), "{changed:?}");
            assert!(!asked_anew(&mut last, changed), "{changed:?}");
            assert!(asked_anew(&mut last, first), "back from {changed:?}");
        }
    }

    #[test]
    fn the_same_limit_again_leaves_the_clock_as_it_is_with_the_limit_at_the_tick() {
        let limit = Duration::from_millis(25);
        let clock = Clock::new(Instant::now(), Pacing { interval: limit, margin: Duration::ZERO }, 7);
        assert!(goes_on(&clock, limit, true));
        assert!(!goes_on(&clock, limit, false), "without the switch as before");
        assert!(!goes_on(&clock, 2 * limit, true) && !goes_on(&clock, Duration::ZERO, true));
    }

    #[test]
    fn port2512_even_waiters_reserve_unique_ticks_and_timeouts_leave_no_gap() {
        let last = AtomicU64::new(0);
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8).map(|_| scope.spawn(|| reserve_even(&last, 1, 10, 100).unwrap())).collect();
            let mut ticks: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
            ticks.sort_unstable();
            assert_eq!(ticks, [1, 11, 21, 31, 41, 51, 61, 71]);
        });
        assert_eq!(reserve_even(&last, 1, 10, 10), None);
        assert_eq!(reserve_even(&last, 72, 10, 10), Some(81));
        assert_eq!(reserve_even(&last, 150, 10, 10), Some(150));
    }

    #[test]
    fn pacing_swap_buffers_and_meter_worker() {
        assert_eq!(pacing::parse_swap_buffers(""), None);
        assert_eq!(pacing::parse_swap_buffers("three"), None);
        assert_eq!(pacing::parse_swap_buffers("1"), Some(2));
        assert_eq!(pacing::parse_swap_buffers(" 3 "), Some(3));
        assert_eq!(pacing::parse_swap_buffers("8"), Some(4));
        pacing::test_worker_fifo_and_overflow();
    }

    #[test]
    fn fg_loss_classifier_and_rescue_state_machine() {
        use fg_telemetry::*;

        assert_eq!(expected_shown(4, 3), 4);
        assert_eq!(expected_shown(4, 1), 2);
        assert_eq!(classify_fg_loss(0, 2, 2), (false, 0));
        assert_eq!(classify_fg_loss(0, 1, 2), (true, 1));
        assert_eq!(classify_fg_loss(39, 0, 4), (true, 3));
        assert_eq!(classify_fg_loss(0, 2, 4), (false, 2));
        assert_eq!(classify_fg_loss(3, 2, 4), (true, 3));

        let mut r = Rescue::new();
        for t in [0, 1_000, 2_000] {
            assert_eq!(r.note(t, true, true), None);
        }
        assert!(matches!(
            r.note(3_000, true, true),
            Some(RescueStep::Began { attempt: 1, off_ms: RESCUE_OFF_FIRST_MS, .. })
        ));
        assert_eq!(r.hold(3_400), (true, None));
        assert!(matches!(
            r.hold(3_500),
            (false, Some(RescueStep::OffOver { attempt: 1, .. }))
        ));
        r.switched(true, || 3_500);
        assert_eq!(
            r.watch(13_501, 0),
            vec![RescueStep::StayedAway { attempt: 1 }]
        );
        assert_eq!(r.phase, RescuePhase::Idle);
    }

    #[test]
    fn dropped_gen_label_names_active_generator() {
        use crate::dlssfg::Generator;
        assert_eq!(
            fg_telemetry::dropped_gen_label(Some(Generator::Dlss)),
            "DLSS Frame Generation"
        );
        assert_eq!(
            fg_telemetry::dropped_gen_label(Some(Generator::Fsr)),
            "FSR Frame Generation"
        );
        assert_eq!(
            fg_telemetry::dropped_gen_label(Some(Generator::Mvfg)),
            "MVFG Frame Generation"
        );
        assert_eq!(fg_telemetry::dropped_gen_label(None), "Frame Generation");
    }

    #[test]
    fn uncapped_and_default_waits_keep_plain_sleep() {
        let wait = Duration::from_millis(2);
        let limit = Duration::from_millis(20);
        let uncapped = Pacing::for_interval(Duration::ZERO, || panic!("uncapped waits must ignore the switch"));
        let default_capped = Pacing::for_interval(SIXTIETH, || parse_spin_margin(None).0);
        let disabled = Pacing::for_interval(SIXTIETH, || parse_spin_margin(Some("0")).0);
        for pacing in [uncapped, default_capped, disabled] {
            let plan = pacing.split_wait(wait, limit);
            assert_eq!(plan, Wait::Sleep(wait));
            assert_eq!(plan.slept_us(), 2_000);
            assert_eq!(pacing.split_wait(wait, Duration::ZERO), Wait::Sleep(Duration::ZERO));
            assert_eq!(pacing.split_wait(Duration::ZERO, limit), Wait::Sleep(Duration::ZERO));
        }
    }

    #[test]
    fn capped_spin_only_targets_blocking_waits_that_reach_the_tick() {
        let pacing = Pacing::for_interval(Duration::from_millis(25), || parse_spin_margin(Some("1500")).0);
        let limit = Duration::from_millis(25);
        for (total_us, coarse_us) in [(500, 0), (1_500, 0), (1_501, 1), (2_000, 500), (25_000, 23_500)] {
            let total = Duration::from_micros(total_us);
            let coarse = Duration::from_micros(coarse_us);
            let plan = pacing.split_wait(total, limit);
            assert_eq!(plan, Wait::Spin { coarse, total });
            assert_eq!(plan.slept_us(), coarse_us);
        }

        // A poll can reach the tick or time out before it. Neither spins.
        let poll = Duration::from_millis(2);
        let short = Duration::from_millis(1);
        assert_eq!(pacing.split_wait(short, poll), Wait::Sleep(short));
        assert_eq!(pacing.split_wait(limit, poll), Wait::Sleep(poll));
        assert_eq!(pacing.split_wait(limit + short, limit), Wait::Sleep(limit));
        assert_eq!(pacing.split_wait(Duration::ZERO, limit), Wait::Sleep(Duration::ZERO));
        assert_eq!(pacing.split_wait(short, Duration::ZERO), Wait::Sleep(Duration::ZERO));
    }

    #[test]
    fn frame_spin_us_parses_default_zero_clamped_and_invalid() {
        let default = Duration::ZERO;
        assert_eq!(parse_spin_margin(None), (default, false));
        assert_eq!(parse_spin_margin(Some("")), (default, false));
        assert_eq!(parse_spin_margin(Some("  ")), (default, false));
        assert_eq!(parse_spin_margin(Some("0")), (Duration::ZERO, false));
        assert_eq!(parse_spin_margin(Some("\"0\"")), (Duration::ZERO, false));
        assert_eq!(parse_spin_margin(Some("750")), (Duration::from_micros(750), false));
        assert_eq!(parse_spin_margin(Some("25000")), (Duration::from_micros(10_000), false));
        assert_eq!(parse_spin_margin(Some("bad")), (default, true));
    }

    #[test]
    fn adaptive_floor_uses_effective_cap_or_title_sixtieth_floor() {
        assert_eq!(adaptive_floor_interval(Duration::from_millis(25)), Duration::from_millis(25));
        assert_eq!(adaptive_floor_interval(Duration::from_micros(33_333)), Duration::from_micros(33_333));
        assert!(adaptive_floor_interval(Duration::ZERO) >= SIXTIETH);
    }

    #[test]
    fn adaptive_pacer_and_waitable_timer_switches_default_off() {
        assert!(!pacer::enabled());
        assert!(!timer::enabled());
    }

    #[test]
    fn vblank_hold_shortens_only_flip_and_preserves_anchor_on_release() {
        let start = Instant::now();
        let cap = Duration::from_micros(33_333);
        let held = Duration::from_micros(33_300);
        let mut c = Clock::new(start, Pacing { interval: cap, margin: Duration::ZERO }, 0);
        hold_to_vblanks(Some(held));
        let ns = VBLANK_HOLD_NS.load(Ordering::Relaxed);
        hold_to_vblanks(None);
        assert_eq!(VBLANK_HOLD_NS.load(Ordering::Relaxed), 0);
        assert_eq!(c.flip_schedule(0, ns).2, held);
        let (rebased_start, rebased_first, released_period) = c.flip_schedule(90_000, 0);
        assert_eq!(released_period, cap);
        assert_eq!(rebased_first, 90_000);
        assert_eq!(rebased_start, start + held * 90_000);
        assert_eq!(c.flip_schedule(90_000, u64::MAX).2, cap);
        assert_eq!(c.pacing.interval, cap);
        assert_eq!(c.start, start);
    }
}
