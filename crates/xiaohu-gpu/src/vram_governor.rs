//! Reactive video memory governor (`XIAOHU_VRAM_GOVERNOR` / `VICTORY_VRAM_GOVERNOR`,
//! default OFF).
//!
//! Monitors live DXGI local budget/usage and shared (`NON_LOCAL`) usage at ~1 Hz
//! using the figures already sampled by [`crate::cardmem`] (respecting
//! `--card-budget` and `XIAOHU_SIMULATE_VRAM_MB`), driving a hysteresis state
//! machine (`Normal -> Tight -> Over -> Recover -> Normal`):
//!
//! - **`Normal`** (comfortably under budget): zero intervention; identical
//!   picture and behaviour to having the switch off.
//! - **`Tight`** (approaching local budget or shared GPU spill while local usage
//!   is elevated, still under budget): sheds only lossless/unused memory — empty
//!   placed-buffer spare heaps, spare on-card scratch chunks, cold already-streamed-out
//!   kept-mip cache entries, and demotes streamed-texture D3D12MA heaps that hold
//!   nothing but kept textures no handle shows to WDDM `Priority::Low` (a heap with
//!   one texture the title shows is left alone, and raised again within a second of
//!   showing one). Never lowers the title's stream budget while
//!   usage is under budget, and never touches render targets, depth-stencil
//!   surfaces, the alias pool, frame-generation surfaces, or ray-tracing
//!   structures.
//! - **`Over`** (DXGI local usage exceeds local budget): performs all `Tight`
//!   reclamation aggressively, reactively lowers the pager's stream admission
//!   budget (safely floored and yielded during `STREAMING_PAUSE` so loading
//!   screens never deadlock), enables lock-free fast-path pager refusals to cut
//!   pager-lock contention, and latches `saw_over_budget`.
//! - **`Recover`** (usage back below budget): smoothly restores the stream
//!   admission budget back to normal, re-promotes all live `Kind::Card` buffer
//!   heaps back to WDDM `Priority::Critical` once `>= 128 MiB` below budget so
//!   WDDM VidMm pulls spilled heaps back into local VRAM, and restores demoted
//!   cold streamed-texture heaps back to WDDM `Priority::Normal` once calm holds.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

/// Governor pressure states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum PressureState {
    /// Comfortably under budget: no intervention.
    Normal = 0,
    /// Approaching local budget (still `<= budget`): reclaim unused spares,
    /// cold kept-mip cache, and demote cold streamed-texture heaps only.
    Tight = 1,
    /// Over local DXGI budget (`used > budget`): also lower stream admission
    /// budget reactively and latch post-spike card-heap repromotion.
    Over = 2,
    /// Back under budget: smoothly restore stream budget, repromote card heaps
    /// once `>= 128 MiB` below budget, and restore texture heaps once calm.
    Recover = 3,
}

impl PressureState {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Tight => "tight",
            Self::Over => "over",
            Self::Recover => "recover",
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Tight,
            2 => Self::Over,
            3 => Self::Recover,
            _ => Self::Normal,
        }
    }
}

/// One DXGI memory snapshot fed into [`GovernorMachine::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sample {
    /// Effective local DXGI budget in bytes (capped by `--card-budget` and
    /// `XIAOHU_SIMULATE_VRAM_MB`).
    pub(crate) budget: u64,
    /// Current local DXGI usage in bytes.
    pub(crate) used: u64,
    /// DXGI `NON_LOCAL` (shared system) budget in bytes.
    pub(crate) shared_budget: u64,
    /// DXGI `NON_LOCAL` (shared system) usage in bytes.
    pub(crate) shared_used: u64,
}

/// Concrete actions produced by one [`GovernorMachine::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Action {
    pub(crate) previous_state: PressureState,
    pub(crate) state: PressureState,
    /// Reactive stream admission excess in bytes (`0` when under budget / recovered).
    pub(crate) stream_excess: u64,
    /// Optional ceiling for `mips::Store::kept_bytes` (`None` in `Normal`).
    pub(crate) kept_limit_override: Option<u64>,
    /// Drop empty placed-buffer spare heaps.
    pub(crate) release_empty_spares: bool,
    /// Drop card-resident spare scratch chunks.
    pub(crate) trim_spare_scratch: bool,
    /// Early eviction of cold kept-mip cache entries: `(target_kept_bytes, max_count)`.
    pub(crate) evict_cold_kept: Option<(u64, usize)>,
    /// Demote streamed-texture D3D12MA heaps that hold kept (unshown) textures
    /// only and took none for at least `ms`.
    pub(crate) demote_cold_texture_heaps_ms: Option<u64>,
    /// Restore previously demoted streamed-texture D3D12MA heaps to `Normal`.
    pub(crate) restore_texture_heaps: bool,
    /// Re-promote live `Kind::Card` heaps to `Critical` after an over-budget spike.
    pub(crate) repromote_card_heaps: bool,
}

impl Action {
    const fn idle(previous_state: PressureState, state: PressureState) -> Self {
        Self {
            previous_state,
            state,
            stream_excess: 0,
            kept_limit_override: None,
            release_empty_spares: false,
            trim_spare_scratch: false,
            evict_cold_kept: None,
            demote_cold_texture_heaps_ms: None,
            restore_texture_heaps: false,
            repromote_card_heaps: false,
        }
    }
}

const MIB: u64 = 1 << 20;

/// Sampling cadence in microseconds (1 Hz).
const SAMPLE_INTERVAL_US: u64 = 1_000_000;

/// Bounds on the `Tight` headroom margin (`budget / 16` clamped to `[192, 384] MiB`).
const TIGHT_MARGIN_MIN: u64 = 192 * MIB;
const TIGHT_MARGIN_MAX: u64 = 384 * MIB;
/// Extra headroom above `tight_margin` required before returning to `Normal`.
const NORMAL_HYSTERESIS: u64 = 128 * MIB;
/// Headroom below local budget required to trigger post-spike `Critical` card-heap
/// repromotion so WDDM VidMm promotes spilled heaps back into local VRAM.
const REPROMOTE_HEADROOM: u64 = 128 * MIB;
/// Minimum ticks between consecutive post-spike repromotions.
const REPROMOTE_COOLDOWN_TICKS: u32 = 5;

/// Hysteresis tick counts (1 tick = ~1 second).
const TIGHT_ENTER_TICKS: u32 = 2;
const OVER_TO_RECOVER_TICKS: u32 = 2;
const RECOVER_TO_NORMAL_TICKS: u32 = 3;

/// Reactive stream-budget excess stepping bounds.
const STREAM_EXCESS_MIN_STEP: u64 = 64 * MIB;
const STREAM_EXCESS_DECAY_FAST: u64 = 128 * MIB;
const STREAM_EXCESS_DECAY_SLOW: u64 = 64 * MIB;
const FAST_DECAY_HEADROOM: u64 = 64 * MIB;

/// Early cold kept-mip cache ceilings and bounded eviction batch sizes.
const TIGHT_KEPT_CAP: u64 = 64 * MIB;
const TIGHT_EVICT_MAX: usize = 32;
const OVER_EVICT_MAX: usize = 64;

/// How long (ms) no texture may have been placed in a heap of kept textures
/// only before it is eligible for `Priority::Low` demotion.
const TIGHT_COLD_HEAP_MS: u64 = 10_000;
const OVER_COLD_HEAP_MS: u64 = 5_000;
/// Maximum cold streamed-texture heaps demoted per 1 Hz tick.
const DEMOTE_HEAPS_MAX: usize = 8;

/// Shared GPU memory spill thresholds: `>= 75%` of shared budget while local
/// usage is also `>= 85%` of local budget (avoids false positives on large cards
/// when unrelated desktop apps use shared memory).
const SHARED_SPILL_PCT: u64 = 75;
const SHARED_SPILL_LOCAL_MIN_PCT: u64 = 85;

/// Pure hysteresis state machine for the reactive VRAM governor.
#[derive(Clone, Debug)]
pub(crate) struct GovernorMachine {
    state: PressureState,
    tight_ticks: u32,
    under_ticks: u32,
    calm_ticks: u32,
    stream_excess: u64,
    saw_over_budget: bool,
    repromote_cooldown: u32,
    demoted_any: bool,
}

impl GovernorMachine {
    pub(crate) const fn new() -> Self {
        Self {
            state: PressureState::Normal,
            tight_ticks: 0,
            under_ticks: 0,
            calm_ticks: 0,
            stream_excess: 0,
            saw_over_budget: false,
            repromote_cooldown: 0,
            demoted_any: false,
        }
    }

    /// Advances the governor by one 1 Hz sample and returns the actions to run.
    pub(crate) fn step(&mut self, s: Sample) -> Action {
        let prev = self.state;
        if s.budget == 0 {
            return Action::idle(prev, self.state);
        }

        let is_over = s.used > s.budget;
        let over_bytes = s.used.saturating_sub(s.budget);
        let headroom = s.budget.saturating_sub(s.used);
        let tight_margin = (s.budget / 16).clamp(TIGHT_MARGIN_MIN, TIGHT_MARGIN_MAX);
        let normal_margin = tight_margin.saturating_add(NORMAL_HYSTERESIS);
        let shared_spill = s.shared_budget > 0
            && u128::from(s.shared_used) * 100 >= u128::from(s.shared_budget) * u128::from(SHARED_SPILL_PCT)
            && u128::from(s.used) * 100 >= u128::from(s.budget) * u128::from(SHARED_SPILL_LOCAL_MIN_PCT);
        let is_tight = !is_over && (headroom <= tight_margin || shared_spill);
        let is_calm = !is_over && !shared_spill && headroom >= normal_margin;

        self.repromote_cooldown = self.repromote_cooldown.saturating_sub(1);
        let mut restore_texture_heaps = false;

        if is_over {
            self.state = PressureState::Over;
            self.saw_over_budget = true;
            self.tight_ticks = 0;
            self.under_ticks = 0;
            self.calm_ticks = 0;
            let target_excess = over_bytes.max(STREAM_EXCESS_MIN_STEP);
            if target_excess >= self.stream_excess {
                self.stream_excess = target_excess;
            } else {
                self.stream_excess = self.stream_excess.saturating_sub(STREAM_EXCESS_DECAY_SLOW).max(target_excess);
            }
        } else {
            let decay = if headroom >= FAST_DECAY_HEADROOM {
                STREAM_EXCESS_DECAY_FAST
            } else {
                STREAM_EXCESS_DECAY_SLOW
            };
            match self.state {
                PressureState::Over => {
                    self.under_ticks = self.under_ticks.saturating_add(1);
                    if headroom >= REPROMOTE_HEADROOM || self.under_ticks >= OVER_TO_RECOVER_TICKS {
                        self.state = PressureState::Recover;
                        self.under_ticks = 0;
                        self.calm_ticks = 0;
                        self.tight_ticks = 0;
                        self.stream_excess = self.stream_excess.saturating_sub(decay);
                    }
                }
                PressureState::Recover => {
                    self.stream_excess = self.stream_excess.saturating_sub(decay);
                    if is_tight {
                        self.calm_ticks = 0;
                        self.tight_ticks = self.tight_ticks.saturating_add(1);
                        if self.tight_ticks >= TIGHT_ENTER_TICKS && self.stream_excess == 0 {
                            self.state = PressureState::Tight;
                            self.tight_ticks = 0;
                        }
                    } else {
                        self.tight_ticks = 0;
                        if is_calm && self.stream_excess == 0 {
                            self.calm_ticks = self.calm_ticks.saturating_add(1);
                            if self.calm_ticks >= RECOVER_TO_NORMAL_TICKS {
                                self.state = PressureState::Normal;
                                self.calm_ticks = 0;
                                if self.demoted_any {
                                    restore_texture_heaps = true;
                                    self.demoted_any = false;
                                }
                            }
                        } else {
                            self.calm_ticks = 0;
                        }
                    }
                }
                PressureState::Tight => {
                    self.stream_excess = 0;
                    if is_calm {
                        self.calm_ticks = self.calm_ticks.saturating_add(1);
                        if self.calm_ticks >= RECOVER_TO_NORMAL_TICKS {
                            self.state = PressureState::Normal;
                            self.calm_ticks = 0;
                            if self.demoted_any {
                                restore_texture_heaps = true;
                                self.demoted_any = false;
                            }
                        }
                    } else {
                        self.calm_ticks = 0;
                    }
                }
                PressureState::Normal => {
                    self.stream_excess = 0;
                    if is_tight {
                        self.tight_ticks = self.tight_ticks.saturating_add(1);
                        if self.tight_ticks >= TIGHT_ENTER_TICKS {
                            self.state = PressureState::Tight;
                            self.tight_ticks = 0;
                        }
                    } else {
                        self.tight_ticks = 0;
                    }
                }
            }
        }

        let repromote_card_heaps = !is_over
            && self.saw_over_budget
            && headroom >= REPROMOTE_HEADROOM
            && self.repromote_cooldown == 0;
        if repromote_card_heaps {
            self.saw_over_budget = false;
            self.repromote_cooldown = REPROMOTE_COOLDOWN_TICKS;
        }

        match self.state {
            PressureState::Normal => Action {
                previous_state: prev,
                state: PressureState::Normal,
                stream_excess: 0,
                kept_limit_override: None,
                release_empty_spares: false,
                trim_spare_scratch: false,
                evict_cold_kept: None,
                demote_cold_texture_heaps_ms: None,
                restore_texture_heaps,
                repromote_card_heaps,
            },
            PressureState::Tight => {
                self.demoted_any = true;
                Action {
                    previous_state: prev,
                    state: PressureState::Tight,
                    stream_excess: 0,
                    kept_limit_override: Some(TIGHT_KEPT_CAP),
                    release_empty_spares: true,
                    trim_spare_scratch: true,
                    evict_cold_kept: Some((TIGHT_KEPT_CAP, TIGHT_EVICT_MAX)),
                    demote_cold_texture_heaps_ms: Some(TIGHT_COLD_HEAP_MS),
                    restore_texture_heaps: false,
                    repromote_card_heaps,
                }
            }
            PressureState::Over => {
                self.demoted_any = true;
                Action {
                    previous_state: prev,
                    state: PressureState::Over,
                    stream_excess: self.stream_excess,
                    kept_limit_override: Some(0),
                    release_empty_spares: true,
                    trim_spare_scratch: true,
                    evict_cold_kept: Some((0, OVER_EVICT_MAX)),
                    demote_cold_texture_heaps_ms: Some(OVER_COLD_HEAP_MS),
                    restore_texture_heaps: false,
                    repromote_card_heaps: false,
                }
            }
            PressureState::Recover => Action {
                previous_state: prev,
                state: PressureState::Recover,
                stream_excess: self.stream_excess,
                kept_limit_override: (self.stream_excess > 0).then_some(TIGHT_KEPT_CAP),
                release_empty_spares: false,
                trim_spare_scratch: false,
                evict_cold_kept: None,
                demote_cold_texture_heaps_ms: None,
                restore_texture_heaps: false,
                repromote_card_heaps,
            },
        }
    }
}

static ENABLED: OnceLock<bool> = OnceLock::new();

/// Resolves `XIAOHU_VRAM_GOVERNOR` (alias `VICTORY_VRAM_GOVERNOR`) once on the
/// startup thread and logs its state once (default OFF).
pub fn init_vram_governor() {
    crate::perf_flags::env_bool_default_off_with_alias(
        &ENABLED,
        "XIAOHU_VRAM_GOVERNOR",
        "VICTORY_VRAM_GOVERNOR",
        "reactive video memory governor",
    );
}

/// Whether the reactive video memory governor is enabled (`XIAOHU_VRAM_GOVERNOR`).
#[inline]
pub fn vram_governor_enabled() -> bool {
    ENABLED.get().copied().unwrap_or(false)
}

#[inline]
pub(crate) fn enabled() -> bool {
    vram_governor_enabled()
}

/// Published lock-free outputs read on hot paths (`pager`, `mips`).
static STREAM_EXCESS: AtomicU64 = AtomicU64::new(0);
static KEPT_LIMIT_OVERRIDE: AtomicU64 = AtomicU64::new(u64::MAX);
static STATE: AtomicU8 = AtomicU8::new(PressureState::Normal as u8);
static LAST_TICK_US: AtomicU64 = AtomicU64::new(0);

static MACHINE: Mutex<GovernorMachine> = Mutex::new(GovernorMachine::new());

/// Telemetry counters (only incremented when enabled).
static STAT_TRANSITIONS: AtomicU64 = AtomicU64::new(0);
static STAT_KEPT_EVICTED: AtomicU64 = AtomicU64::new(0);
static STAT_SPARES_RELEASED: AtomicU64 = AtomicU64::new(0);
static STAT_SCRATCH_TRIMMED: AtomicU64 = AtomicU64::new(0);
static STAT_HEAPS_DEMOTED: AtomicU64 = AtomicU64::new(0);
static STAT_HEAPS_RESTORED: AtomicU64 = AtomicU64::new(0);
static STAT_CARD_REPROMOTED: AtomicU64 = AtomicU64::new(0);

/// Reactive stream-admission budget reduction in bytes (`0` when governor is
/// off or usage is under budget / recovered).
#[inline]
pub(crate) fn stream_excess() -> u64 {
    if !enabled() {
        return 0;
    }
    STREAM_EXCESS.load(Ordering::Relaxed)
}

/// Optional tighter ceiling on `mips::Store::kept_bytes` while VRAM is tight
/// or over budget (`None` when off or in `Normal`).
#[inline]
pub(crate) fn kept_limit_override() -> Option<u64> {
    if !enabled() {
        return None;
    }
    let v = KEPT_LIMIT_OVERRIDE.load(Ordering::Relaxed);
    (v != u64::MAX).then_some(v)
}

/// Current governor pressure state (`Normal` when off).
#[inline]
pub(crate) fn state() -> PressureState {
    if !enabled() {
        return PressureState::Normal;
    }
    PressureState::from_u8(STATE.load(Ordering::Relaxed))
}

/// Steps the reactive VRAM governor at ~1 Hz.
///
/// Must be called with NO GPU mutexes held (called from `cardmem`'s async
/// budget worker or `cardmem::pressure_tick` after releasing its lock).
/// Returns immediately in one relaxed load when `XIAOHU_VRAM_GOVERNOR` is off
/// or when less than 1 second has elapsed since the previous tick.
pub(crate) fn tick() {
    if !enabled() {
        return;
    }
    let now_us = crate::host::now_us();
    let prev = LAST_TICK_US.load(Ordering::Relaxed);
    if prev != 0 && now_us.saturating_sub(prev) < SAMPLE_INTERVAL_US {
        return;
    }
    if LAST_TICK_US
        .compare_exchange(prev, now_us.max(1), Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let Some(sample) = crate::cardmem::governor_snapshot() else {
        return;
    };
    let Ok(mut guard) = MACHINE.try_lock() else {
        return;
    };
    let action = guard.step(sample);
    drop(guard);

    STREAM_EXCESS.store(action.stream_excess, Ordering::Relaxed);
    KEPT_LIMIT_OVERRIDE.store(
        action.kept_limit_override.unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    STATE.store(action.state as u8, Ordering::Relaxed);

    if action.state != action.previous_state {
        STAT_TRANSITIONS.fetch_add(1, Ordering::Relaxed);
        tracing::info!(
            from = action.previous_state.label(),
            to = action.state.label(),
            used_mb = sample.used >> 20,
            budget_mb = sample.budget >> 20,
            shared_used_mb = sample.shared_used >> 20,
            shared_budget_mb = sample.shared_budget >> 20,
            stream_excess_mb = action.stream_excess >> 20,
            "vram governor: pressure state changed"
        );
    }

    if action.release_empty_spares {
        let (released, bytes) = crate::heaps::release_empty_spares();
        if released > 0 {
            STAT_SPARES_RELEASED.fetch_add(released as u64, Ordering::Relaxed);
            tracing::debug!(
                released,
                mb = bytes >> 20,
                state = action.state.label(),
                "vram governor: released empty placed-buffer spare heaps"
            );
        }
    }

    if action.trim_spare_scratch {
        let (trimmed, bytes) = crate::host::trim_spare_scratch();
        if trimmed > 0 {
            STAT_SCRATCH_TRIMMED.fetch_add(trimmed as u64, Ordering::Relaxed);
            tracing::debug!(
                trimmed,
                mb = bytes >> 20,
                state = action.state.label(),
                "vram governor: trimmed card-resident spare scratch chunks"
            );
        }
    }

    if let Some((target_bytes, max_count)) = action.evict_cold_kept {
        let (evicted, bytes) = crate::mips::evict_cold_kept(target_bytes, max_count);
        if evicted > 0 {
            STAT_KEPT_EVICTED.fetch_add(evicted as u64, Ordering::Relaxed);
            tracing::debug!(
                evicted,
                mb = bytes >> 20,
                target_mb = target_bytes >> 20,
                state = action.state.label(),
                "vram governor: evicted cold kept textures early"
            );
        }
    }

    if let Some(host) = crate::host::host_if_initialized() {
        // Every second out of `Normal`: a heap at low priority in which a
        // texture is shown again does not wait for the pressure to end.
        if action.state != PressureState::Normal {
            let cold_ms = action.demote_cold_texture_heaps_ms;
            let (demoted, raised) = crate::texheap::review_cold_heaps(cold_ms, DEMOTE_HEAPS_MAX);
            if demoted > 0 || raised > 0 {
                STAT_HEAPS_DEMOTED.fetch_add(demoted as u64, Ordering::Relaxed);
                STAT_HEAPS_RESTORED.fetch_add(raised as u64, Ordering::Relaxed);
                tracing::debug!(
                    demoted,
                    raised,
                    cold_ms = ?cold_ms,
                    state = action.state.label(),
                    "vram governor: heaps of kept textures only put at Priority::Low, heaps with a texture shown again raised"
                );
            }
        }

        if action.restore_texture_heaps {
            let restored = crate::texheap::restore_demoted_heaps(&host.device);
            if restored > 0 {
                STAT_HEAPS_RESTORED.fetch_add(restored as u64, Ordering::Relaxed);
                tracing::info!(
                    restored,
                    "vram governor: restored demoted streamed-texture heaps to Priority::Normal"
                );
            }
        }

        if action.repromote_card_heaps {
            let promoted = crate::heaps::repromote_card_heaps(&host.device);
            if promoted > 0 {
                STAT_CARD_REPROMOTED.fetch_add(promoted as u64, Ordering::Relaxed);
                tracing::info!(
                    promoted,
                    used_mb = sample.used >> 20,
                    budget_mb = sample.budget >> 20,
                    "vram governor: re-promoted live card heaps to Priority::Critical after over-budget spike"
                );
            }
        }
    }
}

/// Optional status suffix for `cardmem::line` when the governor is enabled.
pub(crate) fn status_line() -> String {
    if !enabled() {
        return String::new();
    }
    format!(
        "; vram governor: state {}, excess {} MB, transitions {}, kept_evicted {}, spares {}, scratch {}, \
         tex_demoted {}, tex_restored {}, card_repromoted {}",
        state().label(),
        stream_excess() >> 20,
        STAT_TRANSITIONS.load(Ordering::Relaxed),
        STAT_KEPT_EVICTED.load(Ordering::Relaxed),
        STAT_SPARES_RELEASED.load(Ordering::Relaxed),
        STAT_SCRATCH_TRIMMED.load(Ordering::Relaxed),
        STAT_HEAPS_DEMOTED.load(Ordering::Relaxed),
        STAT_HEAPS_RESTORED.load(Ordering::Relaxed),
        STAT_CARD_REPROMOTED.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn sample(budget_mb: u64, used_mb: u64, shared_budget_mb: u64, shared_used_mb: u64) -> Sample {
        Sample {
            budget: budget_mb * MIB,
            used: used_mb * MIB,
            shared_budget: shared_budget_mb * MIB,
            shared_used: shared_used_mb * MIB,
        }
    }

    #[test]
    fn vram_governor_switch_startup_thread_and_alias() {
        use std::process::Command;
        use std::sync::{Arc, Mutex};

        const CHILD: &str = "XIAOHU_TEST_VRAM_GOV_CHILD";
        const EXPECT: &str = "XIAOHU_TEST_VRAM_GOV_EXPECT";

        if std::env::var(CHILD).as_deref() != Ok("1") {
            let current = std::thread::current();
            let test = current.name().unwrap();
            let cases: &[(Option<&str>, Option<&str>, bool)] = &[
                (None, None, false),
                (Some("0"), None, false),
                (Some("1"), None, true),
                (None, Some("1"), true),
                (Some("0"), Some("1"), false),
                (Some("1"), Some("0"), true),
            ];
            for &(primary, alias, expect) in cases {
                let mut child = Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", test])
                    .env(CHILD, "1")
                    .env(EXPECT, if expect { "1" } else { "0" })
                    .env_remove("XIAOHU_VRAM_GOVERNOR")
                    .env_remove("VICTORY_VRAM_GOVERNOR");
                if let Some(v) = primary {
                    child.env("XIAOHU_VRAM_GOVERNOR", v);
                }
                if let Some(v) = alias {
                    child.env("VICTORY_VRAM_GOVERNOR", v);
                }
                assert!(
                    child.status().unwrap().success(),
                    "child failed for primary={primary:?} alias={alias:?} expect={expect}"
                );
            }
            return;
        }

        let expect = std::env::var(EXPECT).as_deref() == Ok("1");

        #[derive(Clone)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
        let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cap_bytes = bytes.clone();
        let cap_writes = writes.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || {
                cap_writes.fetch_add(1, Ordering::Relaxed);
                Capture(cap_bytes.clone())
            })
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();

        // Worker thread before init sees false and logs nothing.
        assert!(!std::thread::spawn(vram_governor_enabled).join().unwrap());
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        assert_eq!(stream_excess(), 0);
        assert_eq!(kept_limit_override(), None);

        init_vram_governor();
        assert_eq!(std::thread::spawn(vram_governor_enabled).join().unwrap(), expect);
        // Second init is a no-op and does not log again.
        init_vram_governor();
        assert_eq!(writes.load(Ordering::Relaxed), 1);

        let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("XIAOHU_VRAM_GOVERNOR"), "missing switch name in log: {logged}");
        assert!(logged.contains(&format!("on={expect}")), "missing state in log: {logged}");
    }

    #[test]
    fn under_budget_stays_normal_with_zero_intervention() {
        let mut m = GovernorMachine::new();
        // 6 GB card (5160 MiB DXGI budget), usage 4200 MiB (960 MiB headroom).
        for _ in 0..10 {
            let a = m.step(sample(5160, 4200, 8192, 512));
            assert_eq!(a.state, PressureState::Normal);
            assert_eq!(a.stream_excess, 0);
            assert_eq!(a.kept_limit_override, None);
            assert!(!a.release_empty_spares);
            assert!(!a.trim_spare_scratch);
            assert_eq!(a.evict_cold_kept, None);
            assert_eq!(a.demote_cold_texture_heaps_ms, None);
            assert!(!a.restore_texture_heaps);
            assert!(!a.repromote_card_heaps);
        }
    }

    #[test]
    fn zero_budget_sample_does_nothing() {
        let mut m = GovernorMachine::new();
        let a = m.step(sample(0, 4096, 0, 0));
        assert_eq!(a.state, PressureState::Normal);
        assert_eq!(a.stream_excess, 0);
        assert!(!a.repromote_card_heaps);
    }

    #[test]
    fn tight_requires_two_ticks_and_never_lowers_stream_budget() {
        let mut m = GovernorMachine::new();
        // 6 GB budget = 5160 MiB -> tight_margin = 5160 / 16 = 322 MiB.
        // Usage 4900 MiB -> headroom 260 MiB <= 322 MiB (tight, still under budget).
        let a1 = m.step(sample(5160, 4900, 8192, 1024));
        assert_eq!(a1.state, PressureState::Normal, "single tight tick must be ignored");
        assert_eq!(a1.stream_excess, 0);

        // Second consecutive tight tick enters Tight.
        let a2 = m.step(sample(5160, 4900, 8192, 1024));
        assert_eq!(a2.state, PressureState::Tight);
        assert_eq!(a2.stream_excess, 0, "under-budget Tight must not lower stream budget");
        assert_eq!(a2.kept_limit_override, Some(TIGHT_KEPT_CAP));
        assert!(a2.release_empty_spares);
        assert!(a2.trim_spare_scratch);
        assert_eq!(a2.evict_cold_kept, Some((TIGHT_KEPT_CAP, TIGHT_EVICT_MAX)));
        assert_eq!(a2.demote_cold_texture_heaps_ms, Some(TIGHT_COLD_HEAP_MS));
        assert!(!a2.repromote_card_heaps, "never went over budget");

        // Return to calm (headroom >= 322 + 128 = 450 MiB -> used <= 4700 MiB) for 3 ticks.
        let c1 = m.step(sample(5160, 4600, 8192, 512));
        let c2 = m.step(sample(5160, 4600, 8192, 512));
        assert_eq!(c1.state, PressureState::Tight);
        assert_eq!(c2.state, PressureState::Tight);
        let c3 = m.step(sample(5160, 4600, 8192, 512));
        assert_eq!(c3.state, PressureState::Normal);
        assert!(c3.restore_texture_heaps, "demoted cold heaps restored on Normal");
        assert!(!c3.repromote_card_heaps, "never went over budget");
    }

    #[test]
    fn over_budget_lowers_stream_budget_and_repromotes_card_heaps_after_recovery() {
        let mut m = GovernorMachine::new();
        // 6 GB budget = 5160 MiB, usage spikes to 5460 MiB (+300 MiB over budget).
        let over = m.step(sample(5160, 5460, 8192, 2048));
        assert_eq!(over.state, PressureState::Over);
        assert_eq!(over.stream_excess, 300 * MIB);
        assert_eq!(over.kept_limit_override, Some(0));
        assert!(over.release_empty_spares);
        assert!(over.trim_spare_scratch);
        assert_eq!(over.evict_cold_kept, Some((0, OVER_EVICT_MAX)));
        assert_eq!(over.demote_cold_texture_heaps_ms, Some(OVER_COLD_HEAP_MS));
        assert!(!over.repromote_card_heaps);

        // Usage drops just below budget (headroom = 60 MiB < 128 MiB): stays Over 1 tick for hysteresis.
        let u1 = m.step(sample(5160, 5100, 8192, 1024));
        assert_eq!(u1.state, PressureState::Over);
        assert!(!u1.repromote_card_heaps, "headroom 60 MiB < 128 MiB repromote threshold");

        // Second tick under budget (headroom = 60 MiB): transitions Over -> Recover, decays excess by 64 MiB.
        let r1 = m.step(sample(5160, 5100, 8192, 1024));
        assert_eq!(r1.state, PressureState::Recover);
        assert_eq!(r1.stream_excess, (300 - 64) * MIB);
        assert!(!r1.repromote_card_heaps, "still < 128 MiB below budget");

        // Usage drops to 4960 MiB (headroom = 200 MiB >= 128 MiB): fires #4684 Critical card-heap repromotion ONCE!
        let r2 = m.step(sample(5160, 4960, 8192, 512));
        assert_eq!(r2.state, PressureState::Recover);
        assert!(r2.repromote_card_heaps, "must repromote card heaps once >= 128 MiB below budget");
        assert_eq!(r2.stream_excess, (236 - 128) * MIB);

        // Next tick with plenty of headroom (4500 MiB -> 660 MiB headroom): does NOT spam repromote.
        let r3 = m.step(sample(5160, 4500, 8192, 512));
        assert_eq!(r3.state, PressureState::Recover);
        assert!(!r3.repromote_card_heaps, "repromotion must fire once per over-budget episode");
        assert_eq!(r3.stream_excess, 0);
        assert_eq!(r3.kept_limit_override, None);

        // Two more calm ticks (r3 counted as calm #1 since stream_excess reached 0) -> Normal + restore texture heaps.
        let r4 = m.step(sample(5160, 4500, 8192, 512));
        assert_eq!(r4.state, PressureState::Recover);
        let norm = m.step(sample(5160, 4500, 8192, 512));
        assert_eq!(norm.state, PressureState::Normal);
        assert_eq!(norm.stream_excess, 0);
        assert!(norm.restore_texture_heaps);
        assert!(!norm.repromote_card_heaps);
    }

    #[test]
    fn shared_spill_only_triggers_tight_when_local_usage_is_also_high() {
        let mut m = GovernorMachine::new();
        // 12 GB card with only 6 GB local used (50%), even if shared is 80%: stays Normal.
        for _ in 0..5 {
            let a = m.step(sample(11200, 6000, 8192, 7000));
            assert_eq!(a.state, PressureState::Normal);
        }
        // 8 GB card with 86% local used (6020 / 7000) and 80% shared used: enters Tight on tick 2.
        let a1 = m.step(sample(7000, 6020, 8192, 7000));
        assert_eq!(a1.state, PressureState::Normal);
        let a2 = m.step(sample(7000, 6020, 8192, 7000));
        assert_eq!(a2.state, PressureState::Tight);
        assert_eq!(a2.stream_excess, 0);
    }

    #[test]
    fn second_over_budget_spike_rearms_repromotion_after_cooldown() {
        let mut m = GovernorMachine::new();
        // First spike + immediate deep drop (>= 128 MiB headroom).
        let _ = m.step(sample(5160, 5300, 8192, 512));
        let rec = m.step(sample(5160, 4800, 8192, 512));
        assert_eq!(rec.state, PressureState::Recover);
        assert!(rec.repromote_card_heaps);

        // Immediate second spike + recovery inside cooldown does not spam yet, then fires once cooldown clears.
        let _ = m.step(sample(5160, 5300, 8192, 512));
        let mut fired_again = false;
        for _ in 0..8 {
            let a = m.step(sample(5160, 4800, 8192, 512));
            if a.repromote_card_heaps {
                fired_again = true;
                break;
            }
        }
        assert!(fired_again, "second spike must repromote once cooldown elapses");
    }
}
