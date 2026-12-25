//! Opt-in native VSync exact refresh-divisor hold (`XIAOHU_VSYNC_DIVISOR_HOLD`).
//!
//! When VSync is active without tearing, frame generation, Frame Warp,
//! adaptive flip pacing, or the driver's own limiter, checks whether the active frame-cap interval is within
//! `0.5%` of an integer divisor `k` (`2..=4`) of the display's exact rational
//! refresh rate. When matched, presents with `sync_interval = k`, shortens the
//! flip-event wait by `0.1%` so CPU timing leads the vblank boundary, and drains
//! queued flips to at most one ahead.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use crate::outputrate::RefreshRate;

const NS_PER_SEC: u128 = 1_000_000_000;
const MAX_DIVISOR: u128 = 4;
/// Maximum allowed relative mismatch (`1 / 200` = `0.5%`) between the cap
/// interval and `k` exact display refresh periods.
const TOLERANCE_DENOM: u128 = 200;
/// Lead the exact `k`-vblank period by `0.1%` (`1 / 1000`) on the CPU flip wait.
const LEAD_PER_MILLE: u128 = 1;
const MAX_QUEUED_AHEAD: u32 = 1;
const MAX_SANE_QUEUED: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DivisorContext {
    pub vsync: bool,
    pub tearing: bool,
    pub generating: bool,
    pub warping: bool,
    pub adaptive_idle: bool,
    /// The driver's limiter keeps the rate (`XIAOHU_ANTILAG2_LIMIT=1`).
    pub driver_limits: bool,
}

impl DivisorContext {
    fn eligible(self) -> bool {
        self.vsync
            && !self.tearing
            && !self.generating
            && !self.warping
            && self.adaptive_idle
            && !self.driver_limits
    }
}

/// Returns the exact integer refresh divisor `k` in `2..=4` when `interval`
/// matches `k` display refresh periods within `0.5%`, or `1` otherwise.
pub(super) fn divisor_for_interval(rate: RefreshRate, interval: Duration) -> u32 {
    if rate.den == 0 || rate.num <= rate.den || interval.is_zero() {
        return 1;
    }
    let frame_scaled = u128::from(rate.num) * interval.as_nanos();
    let vblank_scaled = u128::from(rate.den) * NS_PER_SEC;
    let k = (frame_scaled + vblank_scaled / 2) / vblank_scaled;
    if !(2..=MAX_DIVISOR).contains(&k) {
        return 1;
    }
    let target = k * vblank_scaled;
    if frame_scaled.abs_diff(target) * TOLERANCE_DENOM > target {
        return 1;
    }
    k as u32
}

/// CPU flip-event period that leads `vblanks` monitor refreshes by `0.1%` so
/// the title submits just ahead of DXGI's `Present(vblanks, 0)` latch.
pub(super) fn lead_hold_period(rate: RefreshRate, vblanks: u32) -> Duration {
    let ns = u128::from(vblanks)
        * u128::from(rate.den)
        * NS_PER_SEC
        * (1000 - LEAD_PER_MILLE)
        / (u128::from(rate.num.max(1)) * 1000);
    Duration::from_nanos(u64::try_from(ns).unwrap_or(u64::MAX))
}

/// Selects `(divisor, refresh_rate)` if native VSync divisor holding applies.
/// Short-circuits before querying display or frame clock when ineligible.
pub(super) fn choose_divisor(
    ctx: DivisorContext,
    query_rate: impl FnOnce() -> Option<RefreshRate>,
    query_interval: impl FnOnce() -> Option<Duration>,
) -> Option<(u32, RefreshRate)> {
    if !ctx.eligible() {
        return None;
    }
    let interval = query_interval()?;
    let rate = query_rate()?;
    let k = divisor_for_interval(rate, interval);
    (k > 1).then_some((k, rate))
}

/// Resolves the `SyncInterval` passed to `IDXGISwapChain::Present`.
/// Leaves `base_sync` unchanged whenever no divisor hold (`k > 1`) is active.
pub(super) fn effective_sync_interval(base_sync: u32, held_vblanks: u32) -> u32 {
    if held_vblanks > 1 {
        held_vblanks.min(MAX_DIVISOR as u32)
    } else {
        base_sync
    }
}

/// Drains queued DXGI flips down to at most one ahead, bounded by `vblanks`
/// vblank waits so a stalled or unsupported statistics query never hangs.
pub(super) fn drain_queued_flips(
    vblanks: u32,
    mut queued: impl FnMut() -> Option<u32>,
    mut wait_vblank: impl FnMut() -> bool,
) -> u32 {
    let mut waited = 0u32;
    while vblanks > 1
        && waited < vblanks
        && queued().is_some_and(|flips| (MAX_QUEUED_AHEAD + 1..=MAX_SANE_QUEUED).contains(&flips))
        && wait_vblank()
    {
        waited += 1;
    }
    waited
}

/// Whether the present thread should run the full CPU `pace_fps_cap()` right
/// before `Present`: skip when a VSync divisor hold (`held_vblanks > 1`) is
/// active so CPU cap sleeps do not beat against DXGI's `Present(k, 0)` vblank
/// latch and drop refresh intervals.
#[inline]
pub(super) const fn should_pace_fps_cap(
    passed_gate: bool,
    antilag2_paces: bool,
    held_vblanks: Option<u32>,
) -> bool {
    !passed_gate && !antilag2_paces && !matches!(held_vblanks, Some(k) if k > 1)
}

static LAST_LOGGED_DIVISOR: AtomicU32 = AtomicU32::new(1);
static HELD_PRESENTS: AtomicU64 = AtomicU64::new(0);
static PLAIN_PRESENTS: AtomicU64 = AtomicU64::new(0);
static DRAIN_WAITS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_DIVISOR: AtomicU32 = AtomicU32::new(1);
static LAST_RATE_NUM: AtomicU32 = AtomicU32::new(0);
static LAST_RATE_DEN: AtomicU32 = AtomicU32::new(0);

/// Logs one `INFO` line whenever the active VSync divisor changes.
pub(super) fn note_divisor_state(vblanks: u32, rate: Option<RefreshRate>, interval: Option<Duration>) {
    ACTIVE_DIVISOR.store(vblanks, Relaxed);
    if let Some(r) = rate {
        LAST_RATE_NUM.store(r.num, Relaxed);
        LAST_RATE_DEN.store(r.den, Relaxed);
    }
    if LAST_LOGGED_DIVISOR.swap(vblanks, Relaxed) != vblanks {
        tracing::info!(
            sync_interval = vblanks,
            refresh_num = rate.map_or(0, |r| r.num),
            refresh_den = rate.map_or(0, |r| r.den),
            frame_interval_us = interval.map_or(0, |d| d.as_micros() as u64),
            "presents: vsync divisor hold state changed (XIAOHU_VSYNC_DIVISOR_HOLD)"
        );
    }
}

pub(super) fn note_present(vblanks: u32, drained: u32) {
    if vblanks > 1 {
        HELD_PRESENTS.fetch_add(1, Relaxed);
    } else {
        PLAIN_PRESENTS.fetch_add(1, Relaxed);
    }
    if drained > 0 {
        DRAIN_WAITS.fetch_add(u64::from(drained), Relaxed);
    }
}

/// Emits one periodic `INFO` summary line when `XIAOHU_VSYNC_DIVISOR_HOLD` is
/// active. Silent when the switch is off.
pub(super) fn status_line() {
    if !crate::perf_flags::vsync_divisor_hold() {
        return;
    }
    let held = HELD_PRESENTS.load(Relaxed);
    let plain = PLAIN_PRESENTS.load(Relaxed);
    let drained = DRAIN_WAITS.load(Relaxed);
    let divisor = ACTIVE_DIVISOR.load(Relaxed);
    let num = LAST_RATE_NUM.load(Relaxed);
    let den = LAST_RATE_DEN.load(Relaxed);
    tracing::info!(
        held_presents = held,
        plain_presents = plain,
        drain_waits = drained,
        active_divisor = divisor,
        refresh_num = num,
        refresh_den = den,
        "presents: vsync divisor hold summary (XIAOHU_VSYNC_DIVISOR_HOLD)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const NTSC_60: RefreshRate = RefreshRate { num: 60_000, den: 1001 };
    const NTSC_120: RefreshRate = RefreshRate { num: 120_000, den: 1001 };

    fn cap_fps(fps: u64) -> Duration {
        Duration::from_micros((1_000_000 + fps / 2) / fps)
    }

    fn eligible_ctx() -> DivisorContext {
        DivisorContext {
            vsync: true,
            tearing: false,
            generating: false,
            warping: false,
            adaptive_idle: true,
            driver_limits: false,
        }
    }

    #[test]
    fn exact_refresh_divisors_match_within_tolerance() {
        assert_eq!(divisor_for_interval(RefreshRate::hz(60), cap_fps(30)), 2);
        assert_eq!(divisor_for_interval(NTSC_60, cap_fps(30)), 2);
        assert_eq!(divisor_for_interval(RefreshRate::hz(120), cap_fps(60)), 2);
        assert_eq!(divisor_for_interval(RefreshRate::hz(120), cap_fps(40)), 3);
        assert_eq!(divisor_for_interval(RefreshRate::hz(120), cap_fps(30)), 4);
        assert_eq!(divisor_for_interval(NTSC_120, cap_fps(40)), 3);
    }

    #[test]
    fn non_divisors_and_invalid_rates_stay_at_one() {
        assert_eq!(divisor_for_interval(RefreshRate::hz(144), cap_fps(30)), 1);
        assert_eq!(divisor_for_interval(RefreshRate::hz(60), cap_fps(45)), 1);
        assert_eq!(divisor_for_interval(RefreshRate::hz(60), cap_fps(60)), 1);
        assert_eq!(divisor_for_interval(RefreshRate::hz(240), cap_fps(30)), 1);
        assert_eq!(divisor_for_interval(RefreshRate::hz(165), cap_fps(40)), 1);
        assert_eq!(divisor_for_interval(RefreshRate::hz(60), Duration::from_micros(34_000)), 1);
        assert_eq!(divisor_for_interval(RefreshRate::hz(60), Duration::ZERO), 1);
        assert_eq!(divisor_for_interval(RefreshRate { num: 60, den: 0 }, cap_fps(30)), 1);
    }

    #[test]
    fn ineligible_states_short_circuit_before_queries() {
        let cases = [
            DivisorContext { vsync: false, ..eligible_ctx() },
            DivisorContext { tearing: true, ..eligible_ctx() },
            DivisorContext { generating: true, ..eligible_ctx() },
            DivisorContext { warping: true, ..eligible_ctx() },
            DivisorContext { adaptive_idle: false, ..eligible_ctx() },
            DivisorContext { driver_limits: true, ..eligible_ctx() },
        ];
        for ctx in cases {
            let res = choose_divisor(
                ctx,
                || panic!("rate queried while {ctx:?}"),
                || panic!("interval queried while {ctx:?}"),
            );
            assert_eq!(res, None, "{ctx:?}");
        }
    }

    #[test]
    fn lead_hold_period_leads_exact_vblanks_by_one_per_mille() {
        assert_eq!(lead_hold_period(RefreshRate::hz(60), 2), Duration::from_nanos(33_300_000));
        assert_eq!(lead_hold_period(RefreshRate::hz(120), 3), Duration::from_nanos(24_975_000));
        let ntsc = lead_hold_period(NTSC_60, 2).as_nanos();
        assert!(ntsc < 33_366_667 && ntsc > 33_300_000, "{ntsc}");
    }

    #[test]
    fn effective_sync_preserves_base_when_not_holding_and_clamps_to_four() {
        assert_eq!(effective_sync_interval(0, 1), 0);
        assert_eq!(effective_sync_interval(1, 1), 1);
        assert_eq!(effective_sync_interval(0, 2), 2);
        assert_eq!(effective_sync_interval(0, 4), 4);
        assert_eq!(effective_sync_interval(0, 8), 4);
    }

    #[test]
    fn drain_queued_flips_waits_until_one_ahead_and_is_bounded() {
        let depth = std::cell::Cell::new(4u32);
        let waited = drain_queued_flips(
            3,
            || Some(depth.get()),
            || {
                depth.set(depth.get() - 1);
                true
            },
        );
        assert_eq!(waited, 3);
        assert_eq!(depth.get(), 1);

        // Bounded at `vblanks` even if queue stays deep.
        let bounded = drain_queued_flips(2, || Some(6), || true);
        assert_eq!(bounded, 2);

        // Ignores implausible wraparound counts (> 16) and missing statistics.
        assert_eq!(drain_queued_flips(2, || Some(u32::MAX), || panic!("must not wait")), 0);
        assert_eq!(drain_queued_flips(2, || None, || panic!("must not wait")), 0);
    }

    #[test]
    fn pace_fps_cap_is_skipped_while_vsync_divisor_hold_is_active() {
        assert!(should_pace_fps_cap(false, false, None));
        assert!(should_pace_fps_cap(false, false, Some(1)));
        assert!(!should_pace_fps_cap(false, false, Some(2)));
        assert!(!should_pace_fps_cap(false, false, Some(3)));
        assert!(!should_pace_fps_cap(false, false, Some(4)));
        assert!(!should_pace_fps_cap(true, false, None));
        assert!(!should_pace_fps_cap(false, true, Some(1)));
    }
}
