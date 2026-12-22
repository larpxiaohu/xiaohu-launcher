//! Adaptive blocking-flip frame pacer for non-FG play
//! (`XIAOHU_FRAME_PACER` / `VICTORY_FRAME_PACER`, default OFF).
//!
//! Smooths CPU-bound frame-time sawtooth (e.g. alternating 18 ms / 34 ms
//! presents) on blocking flip waits when frame generation is not active:
//! - Learns release cadence and engages only once sustained median release gaps
//!   outgrow the active frame-interval floor by > 6%.
//! - Adapts its target interval upward on sustained late arrivals or slow
//!   producer runs, and decays gently back toward the floor when spare capacity
//!   returns.
//! - Suspends and resets automatically whenever frame generation (DLSS, FSR,
//!   MVFG, or Streamline) is live.
//! - Resets cleanly after loading/stall gaps > 250 ms and on transitions into
//!   much faster scenes (menus).
//! - Protects 0.01% lows on heavy low-FPS scenes with two explicit caps:
//!   `MAX_TARGET_US = 36_000` (36 ms, ~27.8 FPS ceiling so sub-28 FPS scenes
//!   never get stretched toward 50 ms) and `MAX_WAIT_US = 16_000` (16 ms hard
//!   cap on any single frame's added wait).

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Upper ceiling for the adaptive target interval (36 ms, ~27.8 FPS).
///
/// A 50 ms ceiling can stack artificial holds onto heavy ~23 FPS (~43.5 ms)
/// scenes and worsen 0.01% worst-frame tails. Keeping the ceiling at 36 ms
/// covers CPU-bound 30-55 FPS sawtooths (e.g. 18/34 ms -> 26 ms) while leaving
/// heavy < 28 FPS frames completely unheld (`hold == 0`).
pub(super) const MAX_TARGET_US: u32 = 36_000;

/// Hard upper cap on added pacer wait for any single frame (16 ms).
///
/// Smoothing even severe CPU-bound sawtooths (e.g. 12/40 ms -> 26 ms) needs at
/// most ~14 ms of hold on the short frame. Bounding single-frame wait to 16 ms
/// prevents abrupt scene/menu transitions or rebound frames from ever eating a
/// 30-48 ms artificial stall before the menu detector disengages.
pub(super) const MAX_WAIT_US: u32 = 16_000;

/// Loading or hitch gap threshold that forces a full controller reset (250 ms).
pub(super) const GAP_RESET_US: u64 = 250_000;

/// Minimum lateness counted as a missed deadline (1 ms).
const LATE_TOLERANCE_US: u64 = 1_000;

/// Initial slack on engagement (+3%) and rise step (+2%).
const ENGAGE_SLACK_MILLI: u32 = 30;
const RISE_STEP_MILLI: u32 = 20;
const STARVED_SLACK_MILLI: u32 = 10;

/// Engagement requires median gap > floor * 1.06; holding disengages once
/// target falls to <= floor * 1.02.
const ENGAGE_RATIO_MILLI: u32 = 1_060;
const HOLD_RATIO_MILLI: u32 = 1_020;

/// Window sizes.
const RELEASE_WINDOW: usize = 30;
const ARRIVAL_HISTORY: usize = 90;
const ENGAGE_CHECK_STRIDE: u32 = 15;
const LATE_WINDOW: usize = 20;
const LATES_TO_RISE: usize = 3;
const LATES_TO_BLOCK_DECAY: usize = 2;
const LATES_STARVED: usize = 10;
const STARVED_RELEASE_WINDOW: usize = 10;

/// Isolated spikes (>50% late, >45 frames apart) do not push the target up.
const SPIKE_FRAC_MILLI: u32 = 500;
const SPIKE_SEPARATION: u32 = 45;

/// Baseline submit-work estimation over the last 24 arrivals (6th shortest).
const BASELINE_WINDOW: usize = 24;
const BASELINE_RANK: usize = 5;
const SPARE_FAR_MAX: usize = 2;
const SPARE_NEAR_MAX: usize = 5;

/// Consecutive slow arrivals that reveal producer cadence.
const SLOW_RUN_LEN: u32 = 6;
const CHAIN_BEHIND_CLEAN_MILLI: u32 = 150;
const CHAIN_BEHIND_LATE_MILLI: u32 = 100;
const CHAIN_RISE_CAP_MILLI: u32 = 30;

/// Decay rates in parts per million per frame.
const DECAY_FAST_PPM: u32 = 10_000;
const DECAY_MED_PPM: u32 = 4_000;
const DECAY_NEAR_PPM: u32 = 1_200;
const DECAY_SLOW_PPM: u32 = 500;
const DECAY_ACCEL_QUIET: u32 = 15;

/// Hysteresis against oscillating around a recurring floor.
const RISE_BURST_FRAMES: u32 = 45;
const COOLDOWN_BASE: u32 = 45;
const COOLDOWN_MAX: u32 = 90;
const BASELINE_DROP_MILLI: u32 = 250;

/// Menu transition detector: 12 consecutive frames < 50% of prior 10th pct.
const MENU_QUICK_FRAMES: usize = 12;
const MENU_PRIOR_DECILE: usize = 10;

/// Phase anchor tolerance window around scheduled release.
const PHASE_EARLY_US: u64 = 1_000;
const PHASE_LATE_US: u64 = 4_000;

/// Periodic INFO summary interval.
const LOG_EVERY: Duration = Duration::from_secs(5);

/// Whether the adaptive blocking-flip pacer is enabled
/// (`XIAOHU_FRAME_PACER` / `VICTORY_FRAME_PACER`, default OFF).
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::perf_flags::opt_in_with_alias(
            "XIAOHU_FRAME_PACER",
            "VICTORY_FRAME_PACER",
        );
        tracing::info!(
            on,
            max_target_ms = MAX_TARGET_US / 1_000,
            max_wait_ms = MAX_WAIT_US / 1_000,
            gap_reset_ms = GAP_RESET_US / 1_000,
            "frame pacer: adaptive blocking-flip pacer (XIAOHU_FRAME_PACER / VICTORY_FRAME_PACER; default off)"
        );
        on
    })
}

/// Selects the `rank`-th smallest value from `samples` (max `ARRIVAL_HISTORY`)
/// without disturbing the caller's chronological order.
fn nth_smallest(samples: &[u32], rank: usize) -> u32 {
    debug_assert!(!samples.is_empty() && samples.len() <= ARRIVAL_HISTORY);
    let mut buf = [0u32; ARRIVAL_HISTORY];
    let slice = &mut buf[..samples.len()];
    slice.copy_from_slice(samples);
    let idx = rank.min(slice.len() - 1);
    *slice.select_nth_unstable(idx).1
}

fn should_hold(target_us: u32, floor_us: u32) -> bool {
    target_us <= MAX_TARGET_US
        && u64::from(target_us) * 1_000 > u64::from(floor_us) * u64::from(HOLD_RATIO_MILLI)
}

fn compute_initial_target(gaps: &[u32], floor_us: u32) -> Option<u32> {
    if gaps.len() < RELEASE_WINDOW || floor_us >= MAX_TARGET_US {
        return None;
    }
    let median = f64::from(nth_smallest(gaps, gaps.len() / 2));
    if median <= f64::from(floor_us) * (f64::from(ENGAGE_RATIO_MILLI) / 1_000.0) {
        return None;
    }
    let mean = gaps.iter().map(|&g| f64::from(g)).sum::<f64>() / gaps.len() as f64;
    let base = mean.min(median * 1.20);
    let seeded = (base * (1.0 + f64::from(ENGAGE_SLACK_MILLI) / 1_000.0)) as u32;
    let clamped = seeded.min(MAX_TARGET_US);
    should_hold(clamped, floor_us).then_some(clamped)
}

fn compute_rise(current_us: u32, starved_ref_us: Option<u32>) -> u32 {
    let stepped = f64::from(current_us) * (1.0 + f64::from(RISE_STEP_MILLI) / 1_000.0);
    let starved = starved_ref_us.map_or(0.0, |us| {
        f64::from(us) * (1.0 + f64::from(STARVED_SLACK_MILLI) / 1_000.0)
    });
    (stepped.max(starved) as u32).clamp(current_us, MAX_TARGET_US)
}

fn apply_decay(current_us: u32, ppm: u32) -> u32 {
    (f64::from(current_us) * (1.0 - f64::from(ppm) / 1_000_000.0)) as u32
}

fn accelerated_decay(base_ppm: u32, quiet_frames: u32) -> u32 {
    base_ppm
        .saturating_mul(1 + quiet_frames / DECAY_ACCEL_QUIET)
        .min(DECAY_MED_PPM)
}

fn update_baseline(prev: u32, measured: u32) -> u32 {
    if prev == 0 {
        measured
    } else {
        // Track speedups immediately; limit upward drift to +0.3%/frame.
        measured.min(prev.saturating_add((prev * 3 / 1_000).max(1)))
    }
}

fn count_slow_arrivals(arrivals: &[u32], baseline_us: u32) -> (usize, bool) {
    let thresh = baseline_us.saturating_add((baseline_us / 4).max(3_000));
    let tail = &arrivals[arrivals.len().saturating_sub(BASELINE_WINDOW)..];
    let slow_count = tail.iter().filter(|&&us| us > thresh).count();
    let latest_slow = tail.last().is_some_and(|&us| us > thresh);
    (slow_count, latest_slow)
}

fn menu_speedup_detected(arrivals: &[u32]) -> bool {
    if arrivals.len() < MENU_QUICK_FRAMES * 3 {
        return false;
    }
    let (prior, recent) = arrivals.split_at(arrivals.len() - MENU_QUICK_FRAMES);
    let recent_slowest = recent.iter().copied().max().unwrap_or(0);
    let prior_decile = nth_smallest(prior, prior.len() / MENU_PRIOR_DECILE);
    u64::from(recent_slowest) * 2 < u64::from(prior_decile)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PacerStats {
    pub(super) frames_seen: u64,
    pub(super) frames_paced: u64,
    pub(super) wait_us: u64,
    pub(super) late_frames: u64,
    pub(super) resets_gap: u64,
    pub(super) resets_menu: u64,
    pub(super) resets_fg: u64,
    pub(super) capped_waits: u64,
}

impl PacerStats {
    pub(super) fn total_resets(&self) -> u64 {
        self.resets_gap + self.resets_menu + self.resets_fg
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HoldDecision {
    /// Additional wait requested by the pacer from arrival (already bounded by
    /// `MAX_WAIT_US`). `Duration::ZERO` means the controller is active but this
    /// frame arrived on/after target.
    pub(super) hold: Duration,
    /// True if `MAX_WAIT_US` clipped a larger requested hold.
    pub(super) clipped_by_cap: bool,
}

pub(super) struct AdaptivePacer {
    /// Active target interval in microseconds (`0` while learning/idle).
    target_us: u32,
    /// Reference anchor for the current frame's target deadline.
    anchor: Option<Instant>,
    /// Scheduled target instant for phase preservation across small overshoots.
    scheduled_target: Option<Instant>,
    /// Previous actual release timestamp and rolling release-to-release gaps.
    last_release: Option<Instant>,
    release_gaps: VecDeque<u32>,
    /// Arrival times relative to `anchor`, in microseconds.
    arrivals: VecDeque<u32>,
    /// Previous arrival timestamp and recent arrival-to-arrival gaps.
    last_arrival: Option<Instant>,
    arrival_gaps: VecDeque<u32>,
    /// Recent late/on-time flags for rise/decay gating.
    late_window: VecDeque<bool>,
    /// Frames since last engagement check.
    engage_tick: u32,
    /// Consecutive slow arrivals.
    slow_run: u32,
    /// Late count since last rise.
    lates_since_rise: u32,
    /// Frames elapsed since last rise.
    since_rise: u32,
    /// Consecutive on-time frames.
    quiet_frames: u32,
    /// Frames elapsed since last large spike.
    since_spike: u32,
    /// Estimated lower-bound floor at last rise and repeat-visit cooldown.
    floor_ref_us: u32,
    baseline_us: u32,
    rise_baseline_us: u32,
    cooldown_frames: u32,
    /// True while suspended because frame generation is live.
    fg_suspended: bool,
    /// Periodic INFO logging state.
    last_log: Option<Instant>,
    window: PacerStats,
    totals: PacerStats,
}

impl Default for AdaptivePacer {
    fn default() -> Self {
        Self::new()
    }
}

impl AdaptivePacer {
    pub(super) fn new() -> Self {
        Self {
            target_us: 0,
            anchor: None,
            scheduled_target: None,
            last_release: None,
            release_gaps: VecDeque::with_capacity(RELEASE_WINDOW),
            arrivals: VecDeque::with_capacity(ARRIVAL_HISTORY),
            last_arrival: None,
            arrival_gaps: VecDeque::with_capacity(SLOW_RUN_LEN as usize),
            late_window: VecDeque::with_capacity(LATE_WINDOW),
            engage_tick: 0,
            slow_run: 0,
            lates_since_rise: 0,
            since_rise: u32::MAX,
            quiet_frames: 0,
            since_spike: u32::MAX,
            floor_ref_us: 0,
            baseline_us: 0,
            rise_baseline_us: 0,
            cooldown_frames: COOLDOWN_BASE,
            fg_suspended: false,
            last_log: None,
            window: PacerStats::default(),
            totals: PacerStats::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn target_us(&self) -> u32 {
        self.target_us
    }

    #[cfg(test)]
    pub(super) fn totals(&self) -> PacerStats {
        self.totals
    }

    fn has_state(&self) -> bool {
        self.target_us != 0
            || self.anchor.is_some()
            || !self.release_gaps.is_empty()
            || !self.arrivals.is_empty()
    }

    fn reset_adaptation(&mut self) {
        self.lates_since_rise = 0;
        self.quiet_frames = 0;
        self.since_rise = u32::MAX;
        self.floor_ref_us = 0;
        self.baseline_us = 0;
        self.rise_baseline_us = 0;
        self.cooldown_frames = COOLDOWN_BASE;
    }

    fn stop_holding(&mut self) {
        self.target_us = 0;
        self.scheduled_target = None;
        self.release_gaps.clear();
        self.late_window.clear();
        self.slow_run = 0;
        self.engage_tick = 0;
    }

    fn clear_all(&mut self) {
        self.stop_holding();
        self.anchor = None;
        self.last_release = None;
        self.last_arrival = None;
        self.arrivals.clear();
        self.arrival_gaps.clear();
        self.since_spike = u32::MAX;
        self.reset_adaptation();
    }

    /// Suspends adaptive pacing while frame generation is live, clearing any
    /// learned or active state so post-FG play starts clean.
    pub(super) fn suspend_for_fg(&mut self, now: Instant) {
        self.window.frames_seen += 1;
        self.totals.frames_seen += 1;
        let had_state = self.has_state();
        if had_state {
            self.clear_all();
            self.window.resets_fg += 1;
            self.totals.resets_fg += 1;
        }
        self.fg_suspended = true;
        self.maybe_log(now);
    }

    /// Evaluates one blocking flip arrival at `now` against `floor_us`.
    /// Returns `Some(HoldDecision)` when the pacer is actively holding, or
    /// `None` while learning, after a reset, or when idle.
    pub(super) fn on_arrival(&mut self, now: Instant, floor_us: u32) -> Option<HoldDecision> {
        self.fg_suspended = false;
        self.window.frames_seen += 1;
        self.totals.frames_seen += 1;
        self.scheduled_target = None;
        self.maybe_log(now);

        let anchor = self.anchor?;
        let since_us = now.saturating_duration_since(anchor).as_micros() as u64;
        if since_us > GAP_RESET_US {
            // Loading screen or long stall: drop all history so the next scene
            // starts learning from fresh frames.
            if self.has_state() {
                self.window.resets_gap += 1;
                self.totals.resets_gap += 1;
            }
            self.clear_all();
            return None;
        }

        let arrival_gap_us = self
            .last_arrival
            .replace(now)
            .map(|prev| now.saturating_duration_since(prev).as_micros() as u64);

        if self.arrivals.len() == ARRIVAL_HISTORY {
            self.arrivals.pop_front();
        }
        self.arrivals.push_back(since_us as u32);

        if self.arrival_gaps.len() == SLOW_RUN_LEN as usize {
            self.arrival_gaps.pop_front();
        }
        self.arrival_gaps
            .push_back(arrival_gap_us.unwrap_or(since_us).min(GAP_RESET_US) as u32);

        if !should_hold(self.target_us, floor_us) {
            self.step_learning(floor_us);
            // Newly engaged target takes effect starting on the next frame.
            return None;
        }

        let late_us = since_us.saturating_sub(u64::from(self.target_us));
        if !self.step_holding(late_us, floor_us) {
            return None;
        }

        let target = self.target_us;
        if !should_hold(target, floor_us) {
            return None;
        }

        let raw_hold_us = u64::from(target).saturating_sub(since_us);
        if raw_hold_us > 0 {
            let clipped = raw_hold_us > u64::from(MAX_WAIT_US);
            let hold_us = raw_hold_us.min(u64::from(MAX_WAIT_US));
            if clipped {
                self.window.capped_waits += 1;
                self.totals.capped_waits += 1;
                // Do not keep a phase anchor past a clipped wait; re-anchor on release.
                self.scheduled_target = None;
            } else {
                self.scheduled_target = anchor.checked_add(Duration::from_micros(u64::from(target)));
            }
            Some(HoldDecision {
                hold: Duration::from_micros(hold_us),
                clipped_by_cap: clipped,
            })
        } else {
            if since_us.saturating_sub(u64::from(target)) > LATE_TOLERANCE_US {
                self.window.late_frames += 1;
                self.totals.late_frames += 1;
            }
            Some(HoldDecision {
                hold: Duration::ZERO,
                clipped_by_cap: false,
            })
        }
    }

    /// Records completion of the flip wait at `now` along with measured added
    /// wait in microseconds (zero if the pacer did not hold this frame).
    pub(super) fn on_release(&mut self, now: Instant, added_wait_us: u64, paced: bool) {
        if let Some(prev) = self.last_release.replace(now) {
            let gap_us = now.saturating_duration_since(prev).as_micros() as u64;
            if gap_us <= GAP_RESET_US {
                if self.release_gaps.len() == RELEASE_WINDOW {
                    self.release_gaps.pop_front();
                }
                self.release_gaps.push_back(gap_us as u32);
            } else {
                self.release_gaps.clear();
            }
        }

        // Preserve phase across small sleep jitter; re-anchor on truncation,
        // cap clipping, or long OS preemption so catch-up credit never builds.
        let preserved = self.scheduled_target.take().filter(|&sched| {
            let early = sched.saturating_duration_since(now).as_micros() as u64;
            let late = now.saturating_duration_since(sched).as_micros() as u64;
            early <= PHASE_EARLY_US && late <= PHASE_LATE_US
        });
        self.anchor = Some(preserved.unwrap_or(now));

        if paced {
            self.window.frames_paced += 1;
            self.totals.frames_paced += 1;
            self.window.wait_us = self.window.wait_us.saturating_add(added_wait_us);
            self.totals.wait_us = self.totals.wait_us.saturating_add(added_wait_us);
        }
    }

    fn step_learning(&mut self, floor_us: u32) {
        self.engage_tick = self.engage_tick.saturating_add(1);
        if self.engage_tick < ENGAGE_CHECK_STRIDE || self.release_gaps.len() < RELEASE_WINDOW {
            return;
        }
        self.engage_tick = 0;
        let gaps = self.release_gaps.make_contiguous();
        if let Some(initial) = compute_initial_target(gaps, floor_us) {
            self.target_us = initial;
            self.arrivals.clear();
            self.late_window.clear();
            self.reset_adaptation();
            tracing::debug!(
                target_us = initial,
                floor_us,
                "frame pacer: engaged adaptive blocking-flip hold"
            );
        }
    }

    fn step_holding(&mut self, late_us: u64, floor_us: u32) -> bool {
        if menu_speedup_detected(self.arrivals.make_contiguous()) {
            let drop_prefix = self.arrivals.len() - MENU_QUICK_FRAMES;
            self.arrivals.drain(..drop_prefix);
            let prev = self.target_us;
            self.stop_holding();
            self.reset_adaptation();
            self.window.resets_menu += 1;
            self.totals.resets_menu += 1;
            tracing::debug!(
                prev_target_us = prev,
                "frame pacer: fast menu frames detected; reset"
            );
            return false;
        }

        self.since_spike = self.since_spike.saturating_add(1);
        let is_spike =
            late_us * 1_000 > u64::from(self.target_us) * u64::from(SPIKE_FRAC_MILLI);
        let isolated_spike = is_spike && self.since_spike > SPIKE_SEPARATION;
        if is_spike {
            self.since_spike = 0;
        }

        let late = late_us > LATE_TOLERANCE_US && !isolated_spike;
        self.quiet_frames = if late {
            0
        } else {
            self.quiet_frames.saturating_add(1)
        };

        if self.late_window.len() == LATE_WINDOW {
            self.late_window.pop_front();
        }
        self.late_window.push_back(late);
        self.since_rise = self.since_rise.saturating_add(1);

        let recent_lates = self.late_window.iter().filter(|&&l| l).count();
        let arrivals = self.arrivals.make_contiguous();
        let baseline = if arrivals.len() >= BASELINE_WINDOW {
            let raw = nth_smallest(&arrivals[arrivals.len() - BASELINE_WINDOW..], BASELINE_RANK);
            Some(update_baseline(self.baseline_us, raw))
        } else {
            None
        };
        self.baseline_us = baseline.unwrap_or(0);

        let (slow_count, latest_slow) = baseline
            .map_or((0, false), |b| count_slow_arrivals(arrivals, b));
        self.slow_run = if latest_slow {
            self.slow_run.saturating_add(1)
        } else {
            0
        };

        // Sustained chain of slow arrivals exposes the producer's real pace.
        if self.slow_run >= SLOW_RUN_LEN && self.arrival_gaps.len() == SLOW_RUN_LEN as usize {
            let slice = &self.arrival_gaps.make_contiguous()[1..];
            let chain_us = nth_smallest(slice, (slice.len() - 1) / 2);
            let behind_milli = if recent_lates > 0 {
                CHAIN_BEHIND_LATE_MILLI
            } else {
                CHAIN_BEHIND_CLEAN_MILLI
            };
            if f64::from(chain_us)
                > f64::from(self.target_us) * (1.0 + f64::from(behind_milli) / 1_000.0)
            {
                let max_step = (f64::from(self.target_us)
                    * (1.0 + f64::from(CHAIN_RISE_CAP_MILLI) / 1_000.0))
                    as u32;
                let next = compute_rise(chain_us, None).min(max_step);
                self.record_rise(next);
                return true;
            }
        }

        if late {
            self.lates_since_rise = self.lates_since_rise.saturating_add(1);
            if recent_lates >= LATES_TO_RISE && self.lates_since_rise >= LATES_TO_RISE as u32 {
                let starved_ref = (recent_lates >= LATES_STARVED
                    && self.release_gaps.len() >= STARVED_RELEASE_WINDOW)
                    .then(|| {
                        let gaps = self.release_gaps.make_contiguous();
                        let tail = &gaps[gaps.len() - STARVED_RELEASE_WINDOW..];
                        // 4th shortest of last 10 release gaps estimates sustainable cadence.
                        nth_smallest(tail, 3)
                    });
                let next = compute_rise(self.target_us, starved_ref);
                self.record_rise(next);
            }
            return true;
        }

        if recent_lates >= LATES_TO_BLOCK_DECAY {
            return true;
        }

        // A 25% drop in baseline submit work clears repeat-visit cooldown.
        if self.rise_baseline_us != 0
            && self.baseline_us != 0
            && u64::from(self.baseline_us) * 1_000
                < u64::from(self.rise_baseline_us) * u64::from(1_000 - BASELINE_DROP_MILLI)
        {
            self.floor_ref_us = 0;
            self.rise_baseline_us = 0;
            self.cooldown_frames = COOLDOWN_BASE;
            self.since_rise = u32::MAX;
        }

        let decay_ppm = if slow_count <= SPARE_FAR_MAX && self.since_rise >= self.cooldown_frames {
            DECAY_FAST_PPM
        } else if slow_count <= SPARE_FAR_MAX {
            DECAY_MED_PPM
        } else if slow_count <= SPARE_NEAR_MAX {
            accelerated_decay(DECAY_NEAR_PPM, self.quiet_frames)
        } else {
            accelerated_decay(DECAY_SLOW_PPM, self.quiet_frames)
        };

        self.target_us = apply_decay(self.target_us, decay_ppm);
        if !should_hold(self.target_us, floor_us) {
            self.stop_holding();
            self.reset_adaptation();
            return false;
        }
        true
    }

    fn record_rise(&mut self, next_us: u32) {
        let clamped = next_us.clamp(self.target_us, MAX_TARGET_US);
        let implied_floor =
            (f64::from(clamped) / (1.0 + f64::from(RISE_STEP_MILLI) / 1_000.0)) as u32;
        if self.since_rise > RISE_BURST_FRAMES {
            let repeat_visit = self.floor_ref_us != 0
                && (0.80..1.05).contains(&(f64::from(implied_floor) / f64::from(self.floor_ref_us)));
            self.cooldown_frames = if repeat_visit {
                self.cooldown_frames.saturating_mul(2).min(COOLDOWN_MAX)
            } else {
                COOLDOWN_BASE
            };
        }
        self.target_us = clamped;
        self.rise_baseline_us = self.baseline_us;
        self.floor_ref_us = implied_floor;
        self.lates_since_rise = 0;
        self.slow_run = 0;
        self.since_rise = 0;
    }

    fn maybe_log(&mut self, now: Instant) {
        let last = self.last_log.get_or_insert(now);
        if now.saturating_duration_since(*last) < LOG_EVERY {
            return;
        }
        *last = now;
        let w = std::mem::take(&mut self.window);
        tracing::info!(
            frames_paced = w.frames_paced,
            frames_seen = w.frames_seen,
            wait_ms = format_args!("{:.2}", w.wait_us as f64 / 1_000.0),
            resets = w.total_resets(),
            resets_gap = w.resets_gap,
            resets_menu = w.resets_menu,
            resets_fg = w.resets_fg,
            capped_waits = w.capped_waits,
            target_ms = format_args!("{:.2}", f64::from(self.target_us) / 1_000.0),
            late = w.late_frames,
            fg_suspended = self.fg_suspended,
            "frame pacer (XIAOHU_FRAME_PACER): blocking flips"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive_frame(
        pacer: &mut AdaptivePacer,
        now: &mut Instant,
        work_us: u64,
        floor_us: u32,
    ) -> (Option<HoldDecision>, u64) {
        *now += Duration::from_micros(work_us);
        let decision = pacer.on_arrival(*now, floor_us);
        let added_us = decision.map_or(0, |d| d.hold.as_micros() as u64);
        if added_us > 0 {
            *now += Duration::from_micros(added_us);
        }
        pacer.on_release(*now, added_us, added_us > 0);
        (decision, work_us + added_us)
    }

    #[test]
    fn smooths_cpu_bound_sawtooth_and_eliminates_10ms_jumps() {
        let mut pacer = AdaptivePacer::new();
        let mut now = Instant::now();
        let floor_us = 16_667;
        pacer.on_release(now, 0, false);

        // Feed alternating 18 ms / 34 ms CPU-bound sawtooth (16 ms consecutive jumps).
        let mut release_times = Vec::new();
        for i in 0..120 {
            let work = if i % 2 == 0 { 18_000 } else { 34_000 };
            let (_, frame_us) = drive_frame(&mut pacer, &mut now, work, floor_us);
            release_times.push(frame_us);
        }
        assert!(pacer.target_us() > floor_us && pacer.target_us() <= MAX_TARGET_US);
        assert!(pacer.totals().frames_paced > 20);
        assert!(pacer.totals().wait_us > 0);

        // Tail frames should have dramatically smaller consecutive jumps than 16 ms.
        let tail = &release_times[80..];
        let jumps_over_10ms = tail
            .windows(2)
            .filter(|w| w[0].abs_diff(w[1]) > 10_000)
            .count();
        assert_eq!(jumps_over_10ms, 0, "expected 0 jumps > 10 ms in tail: {tail:?}");
    }

    #[test]
    fn heavy_low_fps_scene_never_exceeds_36ms_target_or_adds_wait() {
        let mut pacer = AdaptivePacer::new();
        let mut now = Instant::now();
        let floor_us = 16_667;
        pacer.on_release(now, 0, false);

        // Heavy ~23 FPS (~43.5 ms) indoor scene where a 50 ms cap previously hurt 0.01% lows.
        for _ in 0..90 {
            let (decision, _) = drive_frame(&mut pacer, &mut now, 43_500, floor_us);
            if let Some(d) = decision {
                assert_eq!(d.hold, Duration::ZERO, "43.5 ms scene must get zero added wait");
            }
        }
        assert!(pacer.target_us() <= MAX_TARGET_US);
        assert_eq!(pacer.totals().frames_paced, 0);
        assert_eq!(pacer.totals().wait_us, 0);
    }

    #[test]
    fn single_frame_added_wait_is_hard_capped_at_16ms() {
        let mut pacer = AdaptivePacer::new();
        let mut now = Instant::now();
        let floor_us = 16_667;
        pacer.on_release(now, 0, false);

        // Establish a high target (~35-36 ms).
        for _ in 0..50 {
            drive_frame(&mut pacer, &mut now, 35_000, floor_us);
        }
        assert!(pacer.target_us() >= 34_000 && pacer.target_us() <= MAX_TARGET_US);

        // Sudden 2 ms rebound/transition frame: raw hold would be ~33 ms, must cap at 16 ms.
        now += Duration::from_micros(2_000);
        let decision = pacer.on_arrival(now, floor_us).expect("holding");
        assert!(decision.clipped_by_cap);
        assert_eq!(decision.hold, Duration::from_micros(u64::from(MAX_WAIT_US)));
        assert_eq!(pacer.totals().capped_waits, 1);
    }

    #[test]
    fn resets_on_loading_gap_over_250ms_and_relearns() {
        let mut pacer = AdaptivePacer::new();
        let mut now = Instant::now();
        let floor_us = 16_667;
        pacer.on_release(now, 0, false);

        for _ in 0..45 {
            drive_frame(&mut pacer, &mut now, 28_000, floor_us);
        }
        assert!(pacer.target_us() > floor_us);

        // Gap > 250 ms must reset immediately and count as a gap reset.
        now += Duration::from_micros(GAP_RESET_US + 1_000);
        assert_eq!(pacer.on_arrival(now, floor_us), None);
        assert_eq!(pacer.target_us(), 0);
        assert_eq!(pacer.totals().resets_gap, 1);
        pacer.on_release(now, 0, false);

        // Fast 16 ms frames after loading must not re-engage from stale history.
        for _ in 0..35 {
            let (d, _) = drive_frame(&mut pacer, &mut now, 16_000, floor_us);
            assert_eq!(d, None);
        }
        assert_eq!(pacer.target_us(), 0);
    }

    #[test]
    fn resets_promptly_on_transition_to_fast_menu_frames() {
        let mut pacer = AdaptivePacer::new();
        let mut now = Instant::now();
        let floor_us = 16_667;
        pacer.on_release(now, 0, false);

        // Play in world at ~26 ms long enough to populate prior arrival history.
        for _ in 0..80 {
            drive_frame(&mut pacer, &mut now, 26_000, floor_us);
        }
        assert!(pacer.target_us() > 24_000);

        // Switch into menu (~2 ms frames): 12 quick frames must disengage and count menu reset.
        for _ in 0..MENU_QUICK_FRAMES {
            drive_frame(&mut pacer, &mut now, 2_000, floor_us);
        }
        assert_eq!(pacer.target_us(), 0);
        assert_eq!(pacer.totals().resets_menu, 1);
    }

    #[test]
    fn suspends_and_resets_when_frame_generation_is_live() {
        let mut pacer = AdaptivePacer::new();
        let mut now = Instant::now();
        let floor_us = 16_667;
        pacer.on_release(now, 0, false);

        for _ in 0..45 {
            drive_frame(&mut pacer, &mut now, 26_000, floor_us);
        }
        assert!(pacer.target_us() > floor_us);

        // FG becomes live: must suspend, reset state, and increment FG reset counter once.
        now += Duration::from_millis(20);
        pacer.suspend_for_fg(now);
        assert_eq!(pacer.target_us(), 0);
        assert_eq!(pacer.totals().resets_fg, 1);
        // Repeated FG frames stay suspended with zero pacing and no extra resets.
        for _ in 0..20 {
            now += Duration::from_millis(20);
            pacer.suspend_for_fg(now);
        }
        assert_eq!(pacer.totals().resets_fg, 1);
        assert_eq!(pacer.target_us(), 0);
    }

    #[test]
    fn stays_idle_when_holding_target_frame_rate() {
        let mut pacer = AdaptivePacer::new();
        let mut now = Instant::now();
        let floor_us = 16_667;
        pacer.on_release(now, 0, false);

        for _ in 0..100 {
            let (d, _) = drive_frame(&mut pacer, &mut now, 16_667, floor_us);
            assert_eq!(d, None);
        }
        assert_eq!(pacer.target_us(), 0);
        assert_eq!(pacer.totals().frames_paced, 0);
        assert_eq!(pacer.totals().wait_us, 0);
    }

    #[test]
    fn isolated_spike_does_not_raise_target_and_spare_capacity_decays_to_floor() {
        let mut pacer = AdaptivePacer::new();
        let mut now = Instant::now();
        let floor_us = 16_667;
        pacer.on_release(now, 0, false);

        // Engage at ~25 ms.
        for _ in 0..50 {
            drive_frame(&mut pacer, &mut now, 25_000, floor_us);
        }
        let before_spike = pacer.target_us();
        assert!(before_spike > 24_000 && before_spike <= MAX_TARGET_US);

        // Inject a single isolated >50% late spike (~45 ms): must not raise target.
        drive_frame(&mut pacer, &mut now, 45_000, floor_us);
        assert!(pacer.target_us() <= before_spike);

        // When work drops back to 14 ms (spare capacity), target must decay and disengage.
        for _ in 0..160 {
            drive_frame(&mut pacer, &mut now, 14_000, floor_us);
        }
        assert_eq!(pacer.target_us(), 0, "pacer must disengage when spare capacity returns");
    }

    #[test]
    fn small_overshoot_preserves_phase_anchor_without_drift() {
        let mut pacer = AdaptivePacer::new();
        let mut now = Instant::now();
        let floor_us = 16_667;
        pacer.on_release(now, 0, false);

        for _ in 0..45 {
            drive_frame(&mut pacer, &mut now, 24_000, floor_us);
        }
        let target_us = pacer.target_us();
        assert!(target_us > 23_000);

        let anchor_before = pacer.anchor.expect("anchor set");
        // Frame arrives early (18 ms) -> scheduled_target = anchor_before + target_us.
        let arrive = anchor_before + Duration::from_micros(18_000);
        let decision = pacer.on_arrival(arrive, floor_us).expect("holding");
        assert!(!decision.hold.is_zero());
        // Actual release overshoots scheduled target by 700 us (within 4 ms tolerance).
        let scheduled = anchor_before + Duration::from_micros(u64::from(pacer.target_us()));
        let actual_release = scheduled + Duration::from_micros(700);
        pacer.on_release(actual_release, decision.hold.as_micros() as u64 + 700, true);
        assert_eq!(pacer.anchor, Some(scheduled));

        // Large 10 ms preemption overshoot re-anchors to actual release (no catch-up burst).
        let arrive2 = scheduled + Duration::from_micros(18_000);
        let decision2 = pacer.on_arrival(arrive2, floor_us).expect("holding");
        let scheduled2 = scheduled + Duration::from_micros(u64::from(pacer.target_us()));
        let preempted = scheduled2 + Duration::from_millis(10);
        pacer.on_release(preempted, decision2.hold.as_micros() as u64 + 10_000, true);
        assert_eq!(pacer.anchor, Some(preempted));
    }
}
