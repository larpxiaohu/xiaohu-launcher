//! Last-resort far draw-distance step-down (`100% -> 85%`) while the card stays short of memory.
//!
//! Cold unshown textures (`render::files`) and far texture distance bands (`render::pressure`) give way first without softening near textures
//! or simplifying near trees. Only when the card remains short after those have given way does this module step `object_detail_distance`
//! (`+0x524`, `When::Now`) from its baseline (e.g. `1.0`) down to `0.85` live without a frame reset or shader compile, and restores it once
//! clear headroom returns.
//!
//! Opt-in behind `XIAOHU_NATIVE_VRAM_DRAW_STEP=1` (off by default). Explicit player choices (`draw_distance`, `object_detail_distance`, `= own`,
//! or `XIAOHU_NATIVE_FARTHER=1`) are never overridden, and baselines already `<= 0.85` (e.g. optimised `75%` or `55%`) are untouched.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::Opt;
use super::world_at_speed::OBJECT_DETAIL;

const SWITCH: &str = "XIAOHU_NATIVE_VRAM_DRAW_STEP";
const MIB: u64 = 1 << 20;

/// Last-resort `object_detail_distance` ceiling while the card stays short (`85%`).
pub(super) const STEP_TO: f64 = 0.85;
/// Continuous time the card must stay short (after cold cache gives way) before stepping down.
const ENGAGE_FOR: Duration = Duration::from_secs(5);
/// Initial continuous headroom duration before stepping back up (`20 -> 40 -> 80 -> 160` s on bounce).
const RECOVER_FOR: Duration = Duration::from_secs(20);
const RECOVER_MAX: Duration = Duration::from_secs(160);
/// Calm period after recovery before the bounce backoff resets to [`RECOVER_FOR`].
const CALM_RESET: Duration = Duration::from_secs(120);
/// Active-memory margin below budget at which active VRAM is considered tight (matches `pressure::near`).
const ACTIVE_MARGIN_MIN: u64 = 512 * MIB;
/// Critical raw free VRAM floor below which the card is treated as short even while cold heaps are still compacting.
const CRITICAL_FREE: u64 = 256 * MIB;
/// Extra active-memory hysteresis pad required below the engage line before restoring `100%` (prevents 8 GB oscillation).
const RECOVER_PAD: u64 = 256 * MIB;
/// Minimum raw free VRAM required before restoring `100%`.
const RECOVER_FREE_MIN: u64 = 768 * MIB;

#[derive(Clone, Copy, Debug)]
struct Seen {
    used: u64,
    room: u64,
    gives_way: u64,
    short: bool,
}

impl Seen {
    fn free(self) -> u64 {
        self.room.saturating_sub(self.used)
    }

    fn active(self) -> u64 {
        self.used.saturating_sub(self.gives_way)
    }

    fn active_margin(self) -> u64 {
        (self.room / 16).max(ACTIVE_MARGIN_MIN)
    }

    /// Whether the card is still short after cold textures have given way (or raw free VRAM is critically low).
    fn still_short(self) -> bool {
        if self.room == 0 || !self.short {
            return false;
        }
        self.active().saturating_add(self.active_margin()) >= self.room || self.free() < CRITICAL_FREE
    }

    /// Whether the card has clear, sustained headroom to step back up without bouncing on 8 GB cards.
    fn roomy(self) -> bool {
        if self.room == 0 || self.short {
            return false;
        }
        let free_need = (self.room / 8).max(RECOVER_FREE_MIN);
        let active_need = self.active_margin().saturating_add(RECOVER_PAD);
        self.free() >= free_need && self.active().saturating_add(active_need) <= self.room
    }
}

#[derive(Clone, Copy, Debug)]
struct Tracker {
    active: bool,
    short_since: Option<Instant>,
    roomy_since: Option<Instant>,
    recovered_at: Option<Instant>,
    recover_wait: Duration,
}

impl Tracker {
    const fn new() -> Tracker {
        Tracker {
            active: false,
            short_since: None,
            roomy_since: None,
            recovered_at: None,
            recover_wait: RECOVER_FOR,
        }
    }

    /// Returns `Some(true)` on `100% -> 85%`, `Some(false)` on `85% -> 100%`, `None` when unchanged.
    fn step(&mut self, seen: Seen, now: Instant) -> Option<bool> {
        if !self.active {
            if let Some(at) = self.recovered_at
                && now.saturating_duration_since(at) >= CALM_RESET
            {
                self.recovered_at = None;
                self.recover_wait = RECOVER_FOR;
            }
            self.roomy_since = None;
            if seen.still_short() {
                let since = *self.short_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= ENGAGE_FOR {
                    self.active = true;
                    self.short_since = None;
                    if self.recovered_at.take().is_some() {
                        self.recover_wait = self.recover_wait.saturating_mul(2).min(RECOVER_MAX);
                    }
                    return Some(true);
                }
            } else {
                self.short_since = None;
            }
            return None;
        }
        self.short_since = None;
        if seen.roomy() {
            let since = *self.roomy_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= self.recover_wait {
                self.active = false;
                self.roomy_since = None;
                self.recovered_at = Some(now);
                return Some(false);
            }
        } else {
            self.roomy_since = None;
        }
        None
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static TRACKER: Mutex<Tracker> = Mutex::new(Tracker::new());

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on(SWITCH);
        if on {
            tracing::info!("settings: automatic VRAM far draw-distance step-down active ({SWITCH}=1)");
        }
        on
    })
}

pub(super) fn is_active() -> bool {
    ACTIVE.load(Relaxed)
}

/// Polls card memory once a frame on the settings thread (`asked`). Returns `true` when `object_detail_distance` should be re-committed.
/// `eligible`: whether `object_detail_distance` is not player-chosen and its baseline is above `85%`.
pub(super) fn due(eligible: bool) -> bool {
    if !enabled() || !crate::render::frames::world_drawn() || crate::panels::menu_open() {
        return false;
    }
    if !eligible {
        if ACTIVE.swap(false, Relaxed) {
            *TRACKER.lock().unwrap_or_else(PoisonError::into_inner) = Tracker::new();
        }
        return false;
    }
    let Some([used, room]) = crate::render::card_memory_used() else { return false };
    let seen = Seen {
        used,
        room,
        gives_way: crate::render::card_memory_gives_way(),
        short: crate::render::card_memory_short(),
    };
    let changed = TRACKER.lock().unwrap_or_else(PoisonError::into_inner).step(seen, Instant::now());
    let Some(now_active) = changed else { return false };
    ACTIVE.store(now_active, Relaxed);
    if now_active {
        tracing::info!(
            "settings: card still short ({} of {} MiB free, {} MiB active): far draw distance 100% -> 85% while short ({SWITCH}=0: off)",
            seen.free() >> 20,
            seen.room >> 20,
            seen.active() >> 20
        );
    } else {
        tracing::info!(
            "settings: card has room again ({} of {} MiB free, {} MiB active): far draw distance 85% -> 100%",
            seen.free() >> 20,
            seen.room >> 20,
            seen.active() >> 20
        );
    }
    true
}

/// Applies the last-resort `85%` ceiling to `object_detail_distance` while active, never overriding explicit player choices or lower baselines.
pub(super) fn adjust(o: &Opt, own: f64, base: Option<f64>, blocked: bool) -> Option<f64> {
    adjust_with(o, own, base, blocked, is_active())
}

fn adjust_with(o: &Opt, own: f64, base: Option<f64>, blocked: bool, active: bool) -> Option<f64> {
    if !active || o.def.key != OBJECT_DETAIL || o.value().is_some() || o.alone || blocked {
        return base;
    }
    let b = base.unwrap_or(own);
    if b > STEP_TO + 1e-6 { Some(STEP_TO) } else { base }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xiaohu_native_game::settings::SETTINGS;

    fn opt(key: &str) -> Opt {
        let def = SETTINGS.iter().find(|s| s.key == key).expect("setting");
        Opt { def, pick: None, env: None, classic: None, by_mode: false, alone: false, own: Some(1.0), begun: None }
    }

    #[test]
    fn off_by_default_and_steps_down_only_after_cold_cache_gives_way() {
        if std::env::var_os(SWITCH).is_none() {
            assert!(!enabled());
        }
        let mut t = Tracker::new();
        let t0 = Instant::now();
        // 12 GB card momentarily short while cold cache still holds 1,500 MiB: cold textures give way first, distance stays 100%.
        let cold_left = Seen { used: 9_600 * MIB, room: 10_255 * MIB, gives_way: 1_500 * MIB, short: true };
        assert!(!cold_left.still_short());
        assert_eq!(t.step(cold_left, t0), None);
        assert_eq!(t.step(cold_left, t0 + Duration::from_secs(30)), None);

        // 8 GB card (7,200 MiB budget): active stays at 6,850 MiB (< 512 MiB active margin) -> steps 100% -> 85% after 5 s.
        let tight_8g = Seen { used: 7_000 * MIB, room: 7_200 * MIB, gives_way: 150 * MIB, short: true };
        assert!(tight_8g.still_short());
        assert_eq!(t.step(tight_8g, t0), None);
        assert_eq!(t.step(tight_8g, t0 + Duration::from_secs(4)), None);
        assert_eq!(t.step(tight_8g, t0 + ENGAGE_FOR), Some(true));

        // 8 GB card sitting at the edge after shedding 200 MiB (6,650 MiB active, 400 MiB free): stays at 85%, never oscillates.
        let edge_8g = Seen { used: 6_800 * MIB, room: 7_200 * MIB, gives_way: 150 * MIB, short: false };
        assert!(!edge_8g.roomy());
        assert_eq!(t.step(edge_8g, t0 + Duration::from_secs(60)), None);

        // Clear sustained headroom (6,100 MiB active, 1,000 MiB free >= 900 MiB): restores 85% -> 100% after 20 s.
        let roomy_8g = Seen { used: 6_200 * MIB, room: 7_200 * MIB, gives_way: 100 * MIB, short: false };
        assert!(roomy_8g.roomy());
        let r0 = t0 + Duration::from_secs(70);
        assert_eq!(t.step(roomy_8g, r0), None);
        assert_eq!(t.step(roomy_8g, r0 + Duration::from_secs(19)), None);
        assert_eq!(t.step(roomy_8g, r0 + RECOVER_FOR), Some(false));

        // Re-engaging within 120 s doubles recovery debounce to 40 s to stop repeated swings.
        let b0 = r0 + Duration::from_secs(30);
        assert_eq!(t.step(tight_8g, b0), None);
        assert_eq!(t.step(tight_8g, b0 + ENGAGE_FOR), Some(true));
        let r1 = b0 + Duration::from_secs(10);
        assert_eq!(t.step(roomy_8g, r1), None);
        assert_eq!(t.step(roomy_8g, r1 + RECOVER_FOR), None);
        assert_eq!(t.step(roomy_8g, r1 + RECOVER_FOR * 2), Some(false));
    }

    #[test]
    fn adjust_respects_player_choices_and_lower_baselines() {
        let mut detail = opt(OBJECT_DETAIL);
        assert_eq!(adjust_with(&detail, 1.0, None, false, false), None);
        assert_eq!(adjust_with(&detail, 1.0, None, false, true), Some(STEP_TO));
        assert_eq!(adjust_with(&detail, 1.0, Some(1.0), false, true), Some(STEP_TO));
        assert_eq!(adjust_with(&detail, 1.0, Some(0.75), false, true), Some(0.75));
        assert_eq!(adjust_with(&detail, 1.0, Some(1.0), true, true), Some(1.0));
        detail.alone = true;
        assert_eq!(adjust_with(&detail, 1.0, None, false, true), None);
        detail.alone = false;
        detail.env = Some(1.0);
        assert_eq!(adjust_with(&detail, 1.0, Some(1.0), false, true), Some(1.0));
        let tree = opt("tree_quality");
        assert_eq!(adjust_with(&tree, 2.0, Some(2.0), false, true), Some(2.0));
    }
}
