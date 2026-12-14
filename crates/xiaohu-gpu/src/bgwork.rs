//! Opt-in D3D12 background-processing commit scheduler (`XIAOHU_BG_COMMIT` /
//! `VICTORY_BG_COMMIT`, default off).
//!
//! Calls `ID3D12Device6::SetBackgroundProcessingMode` periodically from the
//! once-a-second path of `Meter::frame_at` (no dedicated thread, non-blocking
//! with `hEventToSignalUponCompletion = None`, never more than one device call
//! per 10 s) so the D3D12 runtime and driver can commit background shader
//! recompilation results to disk instead of discarding or repeating work across
//! fresh runs.
//!
//! Modes:
//! - `0` / `off` (default): exact old behaviour; zero D3D12 calls.
//! - `1` / `commit`: from the first presented frame on, at most once every 10 s
//!   calls `SetBackgroundProcessingMode(ALLOWED, COMMIT_RESULTS, None, &further)`.
//! - `2` / `intrusive`: calls
//!   `SetBackgroundProcessingMode(ALLOW_INTRUSIVE_MEASUREMENTS, COMMIT_RESULTS_HIGH_PRIORITY, None, &further)`
//!   every 10 s until `further` has been `false` three calls in a row or 5 minutes
//!   have elapsed, then switches to `ALLOWED` + `COMMIT_RESULTS` every 60 s.
//!
//! - `3` / `watch`: changes nothing; every 10 s asks
//!   `SetBackgroundProcessingMode(ALLOWED, KEEP_ALL, None, &further)` (the default
//!   mode and "no change" action) only to log whether the driver still has
//!   background shader work pending (`further`). Use it to tell a run on a fresh
//!   per-exe driver cache from a settled one.
//!
//! `COMMIT_RESULTS_HIGH_PRIORITY` (mode `2`) is honoured by Direct3D only with
//! Windows developer mode on; without it the call fails and is logged once.
//!
//! Suppressed whenever `XIAOHU_INTEL_NO_BACKGROUND_WORK` is active so Intel's
//! `DISABLE_BACKGROUND_WORK` guard is never overridden.

use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BACKGROUND_PROCESSING_MODE,
    D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED,
    D3D12_BACKGROUND_PROCESSING_MODE_ALLOW_INTRUSIVE_MEASUREMENTS,
    D3D12_MEASUREMENTS_ACTION,
    D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS,
    D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS_HIGH_PRIORITY,
    D3D12_MEASUREMENTS_ACTION_KEEP_ALL,
    ID3D12Device,
    ID3D12Device6,
};
use windows::core::{BOOL, Interface};

/// Primary environment switch name.
const VAR_PRIMARY: &str = "XIAOHU_BG_COMMIT";
/// Legacy alias environment switch name.
const VAR_ALIAS: &str = "VICTORY_BG_COMMIT";

/// Minimum spacing between calls in `commit` mode and the initial `intrusive` phase.
pub(crate) const COMMIT_INTERVAL: Duration = Duration::from_secs(10);
/// Spacing between calls after `intrusive` mode transitions to steady-state commits.
pub(crate) const STEADY_INTERVAL: Duration = Duration::from_secs(60);
/// Maximum duration of the `intrusive` phase before dropping back to steady commits.
pub(crate) const INTRUSIVE_MAX_DURATION: Duration = Duration::from_secs(5 * 60);
/// Consecutive `further == false` responses required to leave the `intrusive` phase early.
pub(crate) const INTRUSIVE_DONE_STREAK: u32 = 3;
/// Interval between periodic INFO summary lines during the initial window.
pub(crate) const SUMMARY_INTERVAL: Duration = Duration::from_secs(30);
/// Total duration over which 30 s INFO summary lines are emitted.
pub(crate) const SUMMARY_WINDOW: Duration = Duration::from_secs(5 * 60);

/// Configured `XIAOHU_BG_COMMIT` mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Disabled (default): no `SetBackgroundProcessingMode` calls at all.
    Off,
    /// Value `1` (`commit`): `ALLOWED` + `COMMIT_RESULTS` every 10 s.
    Commit,
    /// Value `2` (`intrusive`): `ALLOW_INTRUSIVE_MEASUREMENTS` +
    /// `COMMIT_RESULTS_HIGH_PRIORITY` every 10 s until 3 consecutive `false`
    /// responses or 5 minutes, then `ALLOWED` + `COMMIT_RESULTS` every 60 s.
    Intrusive,
    /// Value `3` (`watch`): `ALLOWED` + `KEEP_ALL` every 10 s; changes nothing,
    /// only reads and logs `pbFurtherMeasurementsDesired`.
    Watch,
}

impl Mode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Commit => "commit",
            Self::Intrusive => "intrusive",
            Self::Watch => "watch",
        }
    }
}

/// Active phase of [`Scheduler`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Off,
    Commit,
    Intrusive,
    /// Intrusive phase just ended (3x `false` or 5 minutes); the next 10 s slot
    /// issues one `ALLOWED` + `COMMIT_RESULTS` call to leave intrusive mode and
    /// then switches to the 60 s steady cadence.
    LeavingIntrusive,
    SteadyCommit,
    /// `watch` mode: query-only calls for the whole run.
    Watch,
}

impl Phase {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Commit => "commit",
            Self::Intrusive => "intrusive",
            Self::LeavingIntrusive => "leaving-intrusive",
            Self::SteadyCommit => "steady-commit",
            Self::Watch => "watch",
        }
    }
}

/// Parameters for one `ID3D12Device6::SetBackgroundProcessingMode` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CallSpec {
    pub mode: D3D12_BACKGROUND_PROCESSING_MODE,
    pub action: D3D12_MEASUREMENTS_ACTION,
}

impl CallSpec {
    const COMMIT: Self = Self {
        mode: D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED,
        action: D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS,
    };

    const INTRUSIVE: Self = Self {
        mode: D3D12_BACKGROUND_PROCESSING_MODE_ALLOW_INTRUSIVE_MEASUREMENTS,
        action: D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS_HIGH_PRIORITY,
    };

    /// The default mode with the "no change" action: a query of `further` only.
    const WATCH: Self = Self {
        mode: D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED,
        action: D3D12_MEASUREMENTS_ACTION_KEEP_ALL,
    };
}

/// Transition of `pbFurtherMeasurementsDesired` observed from a successful call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FurtherChange {
    pub previous: Option<bool>,
    pub current: bool,
    pub since_device_s: f64,
}

/// Periodic 30 s summary emitted for the first 5 minutes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Summary {
    pub mode: Mode,
    pub phase: Phase,
    pub calls: u64,
    pub last_result: Option<Result<(), i32>>,
    pub further: Option<bool>,
    pub since_device_s: f64,
}

/// Events produced by one scheduler tick, logged outside any lock.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct StepEvents {
    /// First observed failure `(hresult, since_device_s)` (emitted at most once).
    pub first_failure: Option<(i32, f64)>,
    /// Change of `pbFurtherMeasurementsDesired` (including first observed value).
    pub further_changed: Option<FurtherChange>,
    /// Periodic 30 s summary during the first 5 minutes.
    pub summary: Option<Summary>,
}

fn unquote_trimmed(value: &str) -> &str {
    let trimmed = value.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map_or(trimmed, str::trim)
}

/// Pure OS-string parser for `XIAOHU_BG_COMMIT` (alias `VICTORY_BG_COMMIT`).
///
/// A non-empty primary value always takes precedence over the legacy alias.
/// Returns `(parsed_mode, unrecognized_var_name)`.
pub(crate) fn parse_mode_os(
    primary: Option<&OsStr>,
    alias: Option<&OsStr>,
) -> (Mode, Option<&'static str>) {
    let non_empty = |v: &&OsStr| v.to_str().is_none_or(|s| !s.trim().is_empty());
    let (var, raw) = if let Some(v) = primary.filter(non_empty) {
        (VAR_PRIMARY, v)
    } else if let Some(v) = alias.filter(non_empty) {
        (VAR_ALIAS, v)
    } else {
        return (Mode::Off, None);
    };
    let Some(text) = raw.to_str() else {
        return (Mode::Off, Some(var));
    };
    let word = unquote_trimmed(text);
    if word.is_empty()
        || word == "0"
        || word.eq_ignore_ascii_case("off")
        || word.eq_ignore_ascii_case("false")
        || word.eq_ignore_ascii_case("no")
    {
        (Mode::Off, None)
    } else if word == "1"
        || word.eq_ignore_ascii_case("commit")
        || word.eq_ignore_ascii_case("on")
        || word.eq_ignore_ascii_case("true")
        || word.eq_ignore_ascii_case("yes")
    {
        (Mode::Commit, None)
    } else if word == "2" || word.eq_ignore_ascii_case("intrusive") {
        (Mode::Intrusive, None)
    } else if word == "3" || word.eq_ignore_ascii_case("watch") {
        (Mode::Watch, None)
    } else {
        (Mode::Off, Some(var))
    }
}

/// Result of [`Scheduler::prepare_call`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Prepare {
    /// No device call is due on this tick.
    Idle,
    /// Another device call is already in flight.
    InFlight,
    /// A device call is due now with these parameters.
    Call(CallSpec),
}

/// Pure string parser for `XIAOHU_BG_COMMIT` (alias `VICTORY_BG_COMMIT`).
#[cfg(test)]
pub(crate) fn parse_mode(primary: Option<&str>, alias: Option<&str>) -> Mode {
    parse_mode_os(primary.map(OsStr::new), alias.map(OsStr::new)).0
}

/// Pure time-injected scheduler for periodic `SetBackgroundProcessingMode` calls
/// and INFO telemetry events.
#[derive(Debug)]
pub(crate) struct Scheduler {
    mode: Mode,
    phase: Phase,
    device_created: Instant,
    first_tick: Option<Instant>,
    last_call: Option<Instant>,
    next_summary: Option<Instant>,
    calls: u64,
    last_result: Option<Result<(), i32>>,
    last_further: Option<bool>,
    false_streak: u32,
    failure_logged: bool,
    in_flight: bool,
}

impl Scheduler {
    pub(crate) fn new(mode: Mode, device_created: Instant) -> Self {
        let phase = match mode {
            Mode::Off => Phase::Off,
            Mode::Commit => Phase::Commit,
            Mode::Intrusive => Phase::Intrusive,
            Mode::Watch => Phase::Watch,
        };
        Self {
            mode,
            phase,
            device_created,
            first_tick: None,
            last_call: None,
            next_summary: None,
            calls: 0,
            last_result: None,
            last_further: None,
            false_streak: 0,
            failure_logged: false,
            in_flight: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn phase(&self) -> Phase {
        self.phase
    }

    #[cfg(test)]
    pub(crate) fn calls(&self) -> u64 {
        self.calls
    }

    /// Determines whether a device call is due at `now`.
    pub(crate) fn prepare_call(&mut self, now: Instant) -> Prepare {
        if self.mode == Mode::Off {
            return Prepare::Idle;
        }
        if self.in_flight {
            return Prepare::InFlight;
        }
        let first_tick = *self.first_tick.get_or_insert_with(|| {
            self.next_summary = Some(now + SUMMARY_INTERVAL);
            now
        });
        if self.phase == Phase::Intrusive
            && now.saturating_duration_since(first_tick) >= INTRUSIVE_MAX_DURATION
        {
            self.phase = Phase::LeavingIntrusive;
        }
        let interval = match self.phase {
            Phase::Off => return Prepare::Idle,
            Phase::Commit | Phase::Intrusive | Phase::LeavingIntrusive | Phase::Watch => COMMIT_INTERVAL,
            Phase::SteadyCommit => STEADY_INTERVAL,
        };
        let due = self
            .last_call
            .is_none_or(|last| now.saturating_duration_since(last) >= interval);
        if !due {
            return Prepare::Idle;
        }
        let spec = match self.phase {
            Phase::Intrusive => CallSpec::INTRUSIVE,
            Phase::Commit | Phase::LeavingIntrusive | Phase::SteadyCommit => CallSpec::COMMIT,
            Phase::Watch => CallSpec::WATCH,
            Phase::Off => return Prepare::Idle,
        };
        self.in_flight = true;
        Prepare::Call(spec)
    }

    /// Records the result of the call returned by [`Self::prepare_call`] (or
    /// `None` if no call was due) and computes any INFO log events due at `now`.
    pub(crate) fn finish_step(
        &mut self,
        now: Instant,
        outcome: Option<Result<bool, i32>>,
    ) -> StepEvents {
        if self.mode == Mode::Off {
            return StepEvents::default();
        }
        let first_tick = *self.first_tick.get_or_insert_with(|| {
            self.next_summary = Some(now + SUMMARY_INTERVAL);
            now
        });
        let since_device_s = now.saturating_duration_since(self.device_created).as_secs_f64();
        let mut events = StepEvents::default();

        if let Some(result) = outcome {
            self.in_flight = false;
            self.last_call = Some(now);
            self.calls += 1;

            if self.phase == Phase::LeavingIntrusive {
                self.phase = Phase::SteadyCommit;
            }

            match result {
                Ok(further) => {
                    self.last_result = Some(Ok(()));
                    if self.last_further != Some(further) {
                        let previous = self.last_further;
                        self.last_further = Some(further);
                        events.further_changed = Some(FurtherChange {
                            previous,
                            current: further,
                            since_device_s,
                        });
                    }
                    if self.phase == Phase::Intrusive {
                        if !further {
                            self.false_streak += 1;
                            if self.false_streak >= INTRUSIVE_DONE_STREAK {
                                self.phase = Phase::LeavingIntrusive;
                            }
                        } else {
                            self.false_streak = 0;
                        }
                    }
                }
                Err(hr) => {
                    self.last_result = Some(Err(hr));
                    self.false_streak = 0;
                    if !self.failure_logged {
                        self.failure_logged = true;
                        events.first_failure = Some((hr, since_device_s));
                    }
                }
            }
        }

        let summary_end = first_tick + SUMMARY_WINDOW;
        if let Some(next) = self.next_summary
            && now >= next
            && next <= summary_end
        {
            events.summary = Some(Summary {
                mode: self.mode,
                phase: self.phase,
                calls: self.calls,
                last_result: self.last_result,
                further: self.last_further,
                since_device_s,
            });
            let mut advanced = next + SUMMARY_INTERVAL;
            while advanced <= now && advanced <= summary_end {
                advanced += SUMMARY_INTERVAL;
            }
            self.next_summary = (advanced <= summary_end).then_some(advanced);
        }

        events
    }

    /// Convenience wrapper running one complete tick with an injected device call.
    #[cfg(test)]
    pub(crate) fn step<F>(&mut self, now: Instant, invoke: F) -> StepEvents
    where
        F: FnOnce(CallSpec) -> Result<bool, i32>,
    {
        let outcome = match self.prepare_call(now) {
            Prepare::InFlight => return StepEvents::default(),
            Prepare::Idle => None,
            Prepare::Call(spec) => Some(invoke(spec)),
        };
        self.finish_step(now, outcome)
    }
}

static REQUESTED_MODE: OnceLock<Mode> = OnceLock::new();
static RUNTIME: OnceLock<Option<Mutex<Scheduler>>> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Reads and latches `XIAOHU_BG_COMMIT` (alias `VICTORY_BG_COMMIT`) once on the
/// startup thread so worker or present threads never read the environment.
pub fn init_bg_commit() {
    let _ = requested_mode();
}

fn requested_mode() -> Mode {
    *REQUESTED_MODE.get_or_init(|| {
        let primary = std::env::var_os(VAR_PRIMARY);
        let alias = std::env::var_os(VAR_ALIAS);
        let (mode, bad) = parse_mode_os(primary.as_deref(), alias.as_deref());
        if let Some(var) = bad {
            tracing::warn!(
                var,
                "unrecognized background-commit mode; expected 0/off, 1/commit, 2/intrusive, or 3/watch; leaving off"
            );
        }
        mode
    })
}

/// Latches the effective mode once at host device creation and logs it at INFO.
///
/// Always stays off when `intel_no_bg_work` (`XIAOHU_INTEL_NO_BACKGROUND_WORK`)
/// is active so Intel's `DISABLE_BACKGROUND_WORK` setting is never disturbed.
pub(crate) fn on_device_created(device_created: Instant, intel_no_bg_work: bool) {
    let _ = RUNTIME.get_or_init(|| {
        let requested = requested_mode();
        let effective = if intel_no_bg_work { Mode::Off } else { requested };
        if intel_no_bg_work && requested != Mode::Off {
            tracing::info!(
                mode = effective.as_str(),
                requested = requested.as_str(),
                suppressed_by = "XIAOHU_INTEL_NO_BACKGROUND_WORK",
                "background processing commit mode (XIAOHU_BG_COMMIT)"
            );
        } else {
            tracing::info!(
                mode = effective.as_str(),
                "background processing commit mode (XIAOHU_BG_COMMIT)"
            );
        }
        if effective == Mode::Off {
            return None;
        }
        ACTIVE.store(true, Ordering::Release);
        Some(Mutex::new(Scheduler::new(effective, device_created)))
    });
}

/// Called from the once-a-second part of `Meter::frame_at`.
///
/// Single relaxed atomic load when disabled (default off). Never creates a
/// thread and never blocks a frame.
#[inline]
pub(crate) fn tick(now: Instant) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    tick_active(now);
}

#[inline(never)]
fn tick_active(now: Instant) {
    let Some(slot) = RUNTIME.get().and_then(Option::as_ref) else {
        return;
    };
    let Some(host) = crate::host::host_if_initialized() else {
        return;
    };
    let call = {
        let Ok(mut sched) = slot.try_lock() else {
            return;
        };
        match sched.prepare_call(now) {
            Prepare::InFlight => return,
            Prepare::Idle => None,
            Prepare::Call(spec) => Some(spec),
        }
    };
    let outcome = call.map(|spec| invoke_device(&host.device, spec));
    let events = {
        let mut sched = slot.lock().unwrap_or_else(|e| e.into_inner());
        sched.finish_step(now, outcome)
    };
    log_events(&events);
}

fn invoke_device(device: &ID3D12Device, spec: CallSpec) -> Result<bool, i32> {
    let device6 = device.cast::<ID3D12Device6>().map_err(|e| e.code().0)?;
    let mut further = BOOL(0);
    // SAFETY: `device6` is a live host D3D12 device, completion event is `None`
    // (returns immediately without blocking), and `&mut further` is a valid `BOOL` out-pointer.
    unsafe {
        device6
            .SetBackgroundProcessingMode(spec.mode, spec.action, None, Some(&mut further))
            .map_err(|e| e.code().0)?;
    }
    Ok(further.as_bool())
}

fn further_label(further: Option<bool>) -> &'static str {
    match further {
        Some(true) => "true",
        Some(false) => "false",
        None => "unset",
    }
}

fn log_events(events: &StepEvents) {
    if let Some((hr, since_device_s)) = events.first_failure {
        tracing::info!(
            hresult = format_args!("{:#010x}", hr as u32),
            since_device_s = format_args!("{:.1}", since_device_s),
            "background processing: SetBackgroundProcessingMode failed (XIAOHU_BG_COMMIT)"
        );
    }
    if let Some(change) = events.further_changed {
        tracing::info!(
            previous = further_label(change.previous),
            further = change.current,
            since_device_s = format_args!("{:.1}", change.since_device_s),
            "background processing: further_measurements_desired changed (XIAOHU_BG_COMMIT)"
        );
    }
    if let Some(summary) = events.summary {
        match summary.last_result {
            Some(Ok(())) => tracing::info!(
                mode = summary.mode.as_str(),
                phase = summary.phase.as_str(),
                calls = summary.calls,
                last_result = "ok",
                further = further_label(summary.further),
                since_device_s = format_args!("{:.1}", summary.since_device_s),
                "background processing: summary (XIAOHU_BG_COMMIT)"
            ),
            Some(Err(hr)) => tracing::info!(
                mode = summary.mode.as_str(),
                phase = summary.phase.as_str(),
                calls = summary.calls,
                last_result = format_args!("{:#010x}", hr as u32),
                further = further_label(summary.further),
                since_device_s = format_args!("{:.1}", summary.since_device_s),
                "background processing: summary (XIAOHU_BG_COMMIT)"
            ),
            None => tracing::info!(
                mode = summary.mode.as_str(),
                phase = summary.phase.as_str(),
                calls = summary.calls,
                last_result = "none",
                further = further_label(summary.further),
                since_device_s = format_args!("{:.1}", summary.since_device_s),
                "background processing: summary (XIAOHU_BG_COMMIT)"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn parser_accepts_documented_values_and_aliases() {
        let parse = |p: Option<&str>, a: Option<&str>| {
            parse_mode_os(p.map(OsStr::new), a.map(OsStr::new))
        };

        assert_eq!(parse(None, None), (Mode::Off, None));
        assert_eq!(parse(Some(""), Some("")), (Mode::Off, None));
        assert_eq!(parse(Some("   "), None), (Mode::Off, None));

        for off in ["0", "off", "OFF", "false", "no", " 0 ", "\"0\"", "\"off\""] {
            assert_eq!(parse(Some(off), None), (Mode::Off, None), "primary {off:?}");
            assert_eq!(parse(None, Some(off)), (Mode::Off, None), "alias {off:?}");
        }
        for commit in ["1", "commit", "COMMIT", "on", "true", "yes", " 1 ", "\"commit\""] {
            assert_eq!(parse(Some(commit), None), (Mode::Commit, None), "primary {commit:?}");
            assert_eq!(parse(None, Some(commit)), (Mode::Commit, None), "alias {commit:?}");
        }
        for intrusive in ["2", "intrusive", "INTRUSIVE", " 2 ", "\"2\"", "\"intrusive\""] {
            assert_eq!(parse(Some(intrusive), None), (Mode::Intrusive, None), "primary {intrusive:?}");
            assert_eq!(parse(None, Some(intrusive)), (Mode::Intrusive, None), "alias {intrusive:?}");
        }

        // Unrecognized words leave the switch off and flag the offending variable.
        for watch in ["3", "watch", "WATCH", " 3 ", "\"watch\""] {
            assert_eq!(parse(Some(watch), None), (Mode::Watch, None), "primary {watch:?}");
            assert_eq!(parse(None, Some(watch)), (Mode::Watch, None), "alias {watch:?}");
        }

        for bad in ["4", "-1", "auto", "fast", "\"\"1\"\""] {
            assert_eq!(parse(Some(bad), None), (Mode::Off, Some(VAR_PRIMARY)), "primary {bad:?}");
            assert_eq!(parse(None, Some(bad)), (Mode::Off, Some(VAR_ALIAS)), "alias {bad:?}");
        }

        // Primary non-empty value wins over legacy alias (including explicit off or bad value).
        assert_eq!(parse(Some("0"), Some("2")), (Mode::Off, None));
        assert_eq!(parse(Some("1"), Some("2")), (Mode::Commit, None));
        assert_eq!(parse(Some("2"), Some("0")), (Mode::Intrusive, None));
        assert_eq!(parse(Some("invalid"), Some("2")), (Mode::Off, Some(VAR_PRIMARY)));
        // Blank primary falls through to legacy alias.
        assert_eq!(parse(Some("   "), Some("1")), (Mode::Commit, None));
        assert_eq!(parse(Some(""), Some("2")), (Mode::Intrusive, None));
        assert_eq!(parse_mode(None, Some("intrusive")), Mode::Intrusive);
    }

    #[cfg(windows)]
    #[test]
    fn parser_handles_non_utf16_as_off_with_warning() {
        use std::os::windows::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_wide(&[0x31, 0xD800]);
        assert_eq!(parse_mode_os(Some(&bad), None), (Mode::Off, Some(VAR_PRIMARY)));
        assert_eq!(
            parse_mode_os(Some(&bad), Some(OsStr::new("2"))),
            (Mode::Off, Some(VAR_PRIMARY))
        );
        assert_eq!(parse_mode_os(None, Some(&bad)), (Mode::Off, Some(VAR_ALIAS)));
    }

    #[test]
    fn scheduler_off_never_calls_or_emits_events() {
        let t0 = Instant::now();
        let mut sched = Scheduler::new(Mode::Off, t0);
        let mut invoked = 0u32;
        for s in (0..=600).step_by(5) {
            let ev = sched.step(t0 + secs(s), |_| {
                invoked += 1;
                Ok(true)
            });
            assert_eq!(ev, StepEvents::default(), "unexpected event at t={s}s");
        }
        assert_eq!(invoked, 0);
        assert_eq!(sched.calls(), 0);
    }

    #[test]
    fn scheduler_watch_only_queries_every_10s_and_reports_changes() {
        let t0 = Instant::now();
        let mut sched = Scheduler::new(Mode::Watch, t0);
        assert_eq!(sched.phase(), Phase::Watch);
        let mut seen: Vec<(u64, CallSpec)> = Vec::new();
        let mut changes: Vec<(u64, Option<bool>, bool)> = Vec::new();
        for s in 0..=65 {
            // The driver wants more frames for the first 40 s, then is done.
            let ev = sched.step(t0 + secs(s), |spec| {
                seen.push((s, spec));
                Ok(s < 40)
            });
            if let Some(change) = ev.further_changed {
                changes.push((s, change.previous, change.current));
            }
        }
        assert_eq!(seen.iter().map(|(s, _)| *s).collect::<Vec<_>>(), vec![0, 10, 20, 30, 40, 50, 60]);
        assert!(seen.iter().all(|(_, spec)| *spec == CallSpec::WATCH));
        assert_eq!(CallSpec::WATCH.mode, D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED);
        assert_eq!(CallSpec::WATCH.action, D3D12_MEASUREMENTS_ACTION_KEEP_ALL);
        assert_eq!(changes, vec![(0, None, true), (40, Some(true), false)]);
        assert_eq!(sched.phase(), Phase::Watch);
    }

    #[test]
    fn scheduler_commit_calls_at_most_once_per_10s() {
        let t0 = Instant::now();
        let mut sched = Scheduler::new(Mode::Commit, t0);
        let mut seen: Vec<(u64, CallSpec)> = Vec::new();

        for s in 0..=35 {
            let _ = sched.step(t0 + secs(s), |spec| {
                seen.push((s, spec));
                Ok(true)
            });
        }
        assert_eq!(
            seen,
            vec![
                (0, CallSpec::COMMIT),
                (10, CallSpec::COMMIT),
                (20, CallSpec::COMMIT),
                (30, CallSpec::COMMIT),
            ]
        );
        assert_eq!(sched.calls(), 4);
    }

    #[test]
    fn scheduler_intrusive_switches_to_steady_60s_after_three_consecutive_false() {
        let t0 = Instant::now();
        let mut sched = Scheduler::new(Mode::Intrusive, t0);
        // Scripted `further` replies per call:
        // #1(0s): true, #2(10s): false (streak 1), #3(20s): false (streak 2),
        // #4(30s): true (resets streak!), #5(40s): false (1), #6(50s): false (2),
        // #7(60s): false (3 -> LeavingIntrusive), #8(70s): ALLOWED/COMMIT -> SteadyCommit,
        // #9(130s): ALLOWED/COMMIT (60 s later), #10(190s): ALLOWED/COMMIT.
        let replies = [true, false, false, true, false, false, false, false, false, false];
        let mut reply_idx = 0usize;
        let mut log: Vec<(u64, CallSpec)> = Vec::new();

        for s in 0..=200 {
            let _ = sched.step(t0 + secs(s), |spec| {
                log.push((s, spec));
                let r = replies[reply_idx];
                reply_idx += 1;
                Ok(r)
            });
        }

        assert_eq!(
            log,
            vec![
                (0, CallSpec::INTRUSIVE),
                (10, CallSpec::INTRUSIVE),
                (20, CallSpec::INTRUSIVE),
                (30, CallSpec::INTRUSIVE),
                (40, CallSpec::INTRUSIVE),
                (50, CallSpec::INTRUSIVE),
                (60, CallSpec::INTRUSIVE),
                (70, CallSpec::COMMIT),
                (130, CallSpec::COMMIT),
                (190, CallSpec::COMMIT),
            ]
        );
        assert_eq!(sched.phase(), Phase::SteadyCommit);
    }

    #[test]
    fn scheduler_intrusive_switches_to_steady_60s_after_five_minutes() {
        let t0 = Instant::now();
        let mut sched = Scheduler::new(Mode::Intrusive, t0);
        let mut log: Vec<(u64, CallSpec)> = Vec::new();

        for s in 0..=425 {
            let _ = sched.step(t0 + secs(s), |spec| {
                log.push((s, spec));
                Ok(true)
            });
        }

        // Calls at 0, 10, ..., 290 (30 calls) are intrusive.
        assert_eq!(log.len(), 33);
        for (i, &(s, spec)) in log[..30].iter().enumerate() {
            assert_eq!(s, (i as u64) * 10);
            assert_eq!(spec, CallSpec::INTRUSIVE, "call #{i} at {s}s");
        }
        // At 300s (5 min), exits intrusive with COMMIT, then every 60 s (360s, 420s).
        assert_eq!(
            &log[30..],
            &[
                (300, CallSpec::COMMIT),
                (360, CallSpec::COMMIT),
                (420, CallSpec::COMMIT),
            ]
        );
        assert_eq!(sched.phase(), Phase::SteadyCommit);
    }

    #[test]
    fn scheduler_reports_every_further_change_with_device_age() {
        let device_created = Instant::now();
        let first_frame = device_created + secs(12);
        let mut sched = Scheduler::new(Mode::Commit, device_created);

        let replies = [true, true, false, false, true];
        let mut changes = Vec::new();
        for (idx, &reply) in replies.iter().enumerate() {
            let now = first_frame + secs((idx as u64) * 10);
            let ev = sched.step(now, |_| Ok(reply));
            if let Some(ch) = ev.further_changed {
                changes.push(ch);
            }
        }

        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0].previous, None);
        assert!(changes[0].current);
        assert!((changes[0].since_device_s - 12.0).abs() < 1e-6);

        assert_eq!(changes[1].previous, Some(true));
        assert!(!changes[1].current);
        assert!((changes[1].since_device_s - 32.0).abs() < 1e-6);

        assert_eq!(changes[2].previous, Some(false));
        assert!(changes[2].current);
        assert!((changes[2].since_device_s - 52.0).abs() < 1e-6);
    }

    #[test]
    fn scheduler_logs_failure_only_once_and_resets_false_streak() {
        let t0 = Instant::now();
        let mut sched = Scheduler::new(Mode::Intrusive, t0);
        const HR_UNSUPPORTED: i32 = 0x887A_0004_u32 as i32;
        const HR_FAIL: i32 = 0x8000_4005_u32 as i32;

        // Two false responses (streak = 2).
        assert!(sched.step(t0, |_| Ok(false)).first_failure.is_none());
        assert!(sched.step(t0 + secs(10), |_| Ok(false)).first_failure.is_none());

        // Failure resets streak and logs HRESULT once.
        let ev20 = sched.step(t0 + secs(20), |_| Err(HR_UNSUPPORTED));
        assert_eq!(ev20.first_failure, Some((HR_UNSUPPORTED, 20.0)));
        assert_eq!(sched.phase(), Phase::Intrusive);

        // Second failure does not log again, and summary reflects latest error HRESULT.
        let ev30 = sched.step(t0 + secs(30), |_| Err(HR_FAIL));
        assert!(ev30.first_failure.is_none());
        let summary = ev30.summary.expect("30 s summary");
        assert_eq!(summary.calls, 4);
        assert_eq!(summary.last_result, Some(Err(HR_FAIL)));
        assert_eq!(summary.further, Some(false));

        // One more `false` must not exit intrusive because the failure broke the streak.
        let _ = sched.step(t0 + secs(40), |_| Ok(false));
        assert_eq!(sched.phase(), Phase::Intrusive);
    }

    #[test]
    fn scheduler_emits_summary_every_30s_for_first_5_minutes_only() {
        let t0 = Instant::now();
        let mut sched = Scheduler::new(Mode::Commit, t0);
        let mut summary_times = Vec::new();
        let mut last_summary = None;

        for s in 0..=420 {
            let ev = sched.step(t0 + secs(s), |_| Ok(true));
            if let Some(sum) = ev.summary {
                summary_times.push(s);
                last_summary = Some(sum);
            }
        }

        assert_eq!(summary_times, vec![30, 60, 90, 120, 150, 180, 210, 240, 270, 300]);
        let final_sum = last_summary.unwrap();
        assert_eq!(final_sum.mode, Mode::Commit);
        assert_eq!(final_sum.phase, Phase::Commit);
        assert_eq!(final_sum.calls, 31); // calls at 0, 10, ..., 300
        assert_eq!(final_sum.last_result, Some(Ok(())));
        assert_eq!(final_sum.further, Some(true));
    }

    #[test]
    fn scheduler_handles_long_gap_without_burst_summaries() {
        let t0 = Instant::now();
        let mut sched = Scheduler::new(Mode::Commit, t0);
        assert!(sched.step(t0, |_| Ok(true)).summary.is_none());
        // Jump straight to 75 s (past both 30 s and 60 s boundaries): emit once, next at 90 s.
        let ev75 = sched.step(t0 + secs(75), |_| Ok(true));
        assert!(ev75.summary.is_some());
        assert!(sched.step(t0 + secs(89), |_| Ok(true)).summary.is_none());
        assert!(sched.step(t0 + secs(90), |_| Ok(true)).summary.is_some());
    }

    #[test]
    fn startup_init_logs_once_and_respects_intel_suppression() {
        use std::process::Command;
        use std::sync::{Arc, Mutex as StdMutex};

        const CHILD: &str = "XIAOHU_TEST_BG_COMMIT_CHILD";
        const INTEL: &str = "XIAOHU_TEST_BG_COMMIT_INTEL";
        const EXPECT_ACTIVE: &str = "XIAOHU_TEST_BG_COMMIT_EXPECT_ACTIVE";
        const EXPECT_MODE: &str = "XIAOHU_TEST_BG_COMMIT_EXPECT_MODE";

        if std::env::var(CHILD).as_deref() != Ok("1") {
            let test = std::thread::current().name().unwrap().to_owned();
            let cases: &[(Option<&str>, Option<&str>, bool, bool, &str)] = &[
                (None, None, false, false, "off"),
                (Some("0"), None, false, false, "off"),
                (Some("1"), None, false, true, "commit"),
                (None, Some("2"), false, true, "intrusive"),
                (Some("2"), None, true, false, "off"),
                (Some("0"), Some("2"), false, false, "off"),
            ];
            for &(primary, alias, intel, expect_active, expect_mode) in cases {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", &test])
                    .env(CHILD, "1")
                    .env(INTEL, if intel { "1" } else { "0" })
                    .env(EXPECT_ACTIVE, if expect_active { "1" } else { "0" })
                    .env(EXPECT_MODE, expect_mode)
                    .env_remove(VAR_PRIMARY)
                    .env_remove(VAR_ALIAS);
                if let Some(v) = primary {
                    child.env(VAR_PRIMARY, v);
                }
                if let Some(v) = alias {
                    child.env(VAR_ALIAS, v);
                }
                assert!(
                    child.status().unwrap().success(),
                    "child failed for primary={primary:?} alias={alias:?} intel={intel}"
                );
            }
            return;
        }

        let intel = std::env::var(INTEL).as_deref() == Ok("1");
        let expect_active = std::env::var(EXPECT_ACTIVE).as_deref() == Ok("1");
        let expect_mode = std::env::var(EXPECT_MODE).unwrap();

        #[derive(Clone)]
        struct Capture(Arc<StdMutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let bytes = Arc::new(StdMutex::new(Vec::<u8>::new()));
        let lines = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cap_bytes = bytes.clone();
        let cap_lines = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || {
                cap_lines.fetch_add(1, Ordering::Relaxed);
                Capture(cap_bytes.clone())
            })
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();

        init_bg_commit();
        let now = Instant::now();
        on_device_created(now, intel);
        // Second call must be a no-op and must not log again.
        on_device_created(now + secs(5), !intel);

        assert_eq!(ACTIVE.load(Ordering::Relaxed), expect_active);
        assert_eq!(lines.load(Ordering::Relaxed), 1);
        let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(logged.contains(VAR_PRIMARY), "missing switch name in log: {logged}");
        assert!(
            logged.contains(&format!("mode=\"{expect_mode}\"")),
            "expected mode=\"{expect_mode}\" in log: {logged}"
        );
        if intel {
            assert!(
                logged.contains("XIAOHU_INTEL_NO_BACKGROUND_WORK"),
                "expected Intel suppression note in log: {logged}"
            );
        }
    }
}
