//! World-space GI cache pacing (`XIAOHU_NATIVE_GI_CHECK_HZ`, `XIAOHU_NATIVE_GI_CACHE_HZ`,
//! `XIAOHU_NATIVE_GI_SURFACE_CELLS`; all off by default).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! The title keeps bounced light around the camera in two world-space caches:
//! - the ray-hit irradiance cache (`CS_IrradianceCache_Schedule`, `29cb081b31c4db70`;
//!   `CS_IrradianceCache_ShadeVerify`, `5a51983c7d66607b`),
//! - the primary-surface cache (`CS_Primary_Schedule`, `321cc098721d9ca3`;
//!   `CS_Primary_ShadeVerify`, `ba8d7e9186d13c60`).
//!
//! Both run once per rendered frame with a fixed root-constant turnover budget (`BUDGET = 256`
//! cells per work kind) and a per-frame change check across every active cell. On console at
//! 30 fps that is 30 checks and 7,680 scheduled renewals per second; at 52-60 fps on PC the
//! caches run ~1.8-2x faster than designed.
//!
//! - `XIAOHU_NATIVE_GI_CHECK_HZ=<10..120>`: runs each cache's indirect `ShadeVerify` check at
//!   most this many times per second (staggered by half a period between the two caches so both
//!   do not drop on the same frame, and held at full rate for `SETTLE` frames at startup and
//!   after loads/pauses). A skipped check writes nothing to the dirty-cell list, identical to
//!   finding zero changed cells on that frame; scheduled renewals and new cells continue normally.
//! - `XIAOHU_NATIVE_GI_CACHE_HZ=<20..120>`: scales the schedule root constant (`BUDGET = 256`)
//!   proportionally to smoothed frame duration so cells turn over at this frame rate's pace
//!   (clamped to `LEAST = 96` so cells always renew well before the engine's 255-frame age cap).
//! - `XIAOHU_NATIVE_GI_SURFACE_CELLS=<24..255>`: caps the primary-surface schedule budget
//!   directly (its active cell list is small enough that rate scaling alone rarely binds it).
//! - `XIAOHU_NATIVE_GI_CONSOLE_PACE=1`: `GI_CHECK_HZ` and `GI_CACHE_HZ` at the console's 30, wherever
//!   the variable itself is unset (one that is set wins, `0` too). `GI_SURFACE_CELLS` stays unset:
//!   24 cells are far below the console's pace.
//!
//! In a cutscene all of them stand down and the title's own pace holds: lamps are switched there with
//! the camera's cuts.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, Once, OnceLock};
use std::time::Instant;

use crate::engine::parts::{GI_CACHE_SPREAD, GI_CHECK_REST};
use super::plan::Source;

/// The title's per-frame schedule budget (cells per kind of work).
const BUDGET: u32 = 256;
/// Floor for rate-scaled budgets: with ~20,000 active hit cells, 96/frame turns over in ~208
/// frames, staying below the engine's 255-frame forced-renewal age.
const LEAST: u32 = 96;
/// Floor for `XIAOHU_NATIVE_GI_SURFACE_CELLS` (~2,100 active surface cells -> ~88 frames).
const LEAST_SURFACES: u32 = 24;
/// Frames of full `BUDGET` and full check rate at startup and after a load or long hitch.
const SETTLE: u32 = 60;
/// Frame delta above this (250 ms) is treated as a load or pause, resetting `SETTLE`.
const LONG_US: u64 = 250_000;
/// Recording threads can lag a few frames behind the newest frame index; ignore small backward
/// steps instead of resetting `SETTLE`.
const LATE_MOST: u64 = 4;
/// Grace margin (1.5 ms) so frame rates at or just above the target rate never drop checks due
/// to small timing jitter.
const EARLY_US: u64 = 1_500;
/// Sentinel rate that never reduces `BUDGET` (used when only `SURFACE_CELLS` is set).
const EVERY_FRAME: u32 = 1_000_000;
/// Default `ShadeVerify` check rate for [`GI_CHECK_REST`] (10 Hz per cache, 50 ms anti-phase stagger).
const CHECK_REST_HZ: u32 = 10;
/// Wall-clock settle window after startup or a pause/load gap for [`GI_CHECK_REST`] (2 s).
const CHECK_REST_SETTLE_US: u64 = 2_000_000;
/// Hold window after a `probe_rest` cache wake (`Step::Calm`/`Lamp`/`Held`) so recording threads for that frame run full checks.
const WAKE_HOLD_US: u64 = 67_000;
/// Default steady per-run cell budget for [`GI_CACHE_SPREAD`] (128 cells per work kind = one 256-cell renewal spread across two active runs).
const SPREAD_CELLS_DEFAULT: u32 = 128;

/// Compute program hashes (verified in `xiaohu-native-pack` and the engine's shader table).
const CHECK_HITS: u64 = 0x5a51_983c_7d66_607b; // CS_IrradianceCache_ShadeVerify
const CHECK_SURFACES: u64 = 0xba8d_7e91_86d1_3c60; // CS_Primary_ShadeVerify
const SCHED_HITS: u64 = 0x29cb_081b_31c4_db70; // CS_IrradianceCache_Schedule
const SCHED_SURFACES: u64 = 0x321c_c098_721d_9ca3; // CS_Primary_Schedule

fn parse_check_hz(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|hz| (10..=120).contains(hz))
}

fn parse_cache_hz(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|hz| (20..=120).contains(hz))
}

fn parse_surface_cells(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|cells| (LEAST_SURFACES..BUDGET).contains(cells))
}

/// Both rates at the console's frame rate, where nobody set one.
const CONSOLE_PACE: &str = "XIAOHU_NATIVE_GI_CONSOLE_PACE";
const CONSOLE_HZ: &str = "30";

fn console_pace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on(CONSOLE_PACE);
        if on {
            tracing::info!("PC renderer: the two light caches run at the console's pace, {CONSOLE_HZ} Hz, except in cutscenes ({CONSOLE_PACE}=1)");
        }
        on
    })
}

/// What a rate's variable says; the console's rate where it is unset and `console` is on.
fn rate_said(var: Option<String>, console: impl Fn() -> bool) -> Option<String> {
    var.filter(|said| !said.trim().is_empty()).or_else(|| console().then(|| CONSOLE_HZ.to_owned()))
}

/// Whether the title's own pace holds now, or that of `XIAOHU_NATIVE_PC_PROBE_REST`, which leaves whole frames out: cells taken away from the runs that are
/// left would make both slower than the console. (Asked only where a rate is set.)
fn stands_down() -> bool {
    crate::script_watch::cutscene_plays() || crate::engine::probe_rest::paces()
}

fn check_hz() -> Option<u32> {
    static HZ: OnceLock<Option<u32>> = OnceLock::new();
    *HZ.get_or_init(|| {
        let raw = rate_said(std::env::var("XIAOHU_NATIVE_GI_CHECK_HZ").ok(), console_pace)?;
        let hz = parse_check_hz(&raw);
        if let Some(hz) = hz {
            tracing::info!(hz, "PC renderer: GI cache change checks capped at {hz} Hz (XIAOHU_NATIVE_GI_CHECK_HZ)");
        } else if !raw.trim().is_empty() && !matches!(raw.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
            tracing::warn!(value = %raw, "XIAOHU_NATIVE_GI_CHECK_HZ must be 10..=120; ignored");
        }
        hz
    })
}

fn cache_hz() -> Option<u32> {
    static HZ: OnceLock<Option<u32>> = OnceLock::new();
    *HZ.get_or_init(|| {
        let raw = rate_said(std::env::var("XIAOHU_NATIVE_GI_CACHE_HZ").ok(), console_pace)?;
        let hz = parse_cache_hz(&raw);
        if let Some(hz) = hz {
            tracing::info!(hz, "PC renderer: GI cache scheduled turnover paced to {hz} Hz (XIAOHU_NATIVE_GI_CACHE_HZ)");
        } else if !raw.trim().is_empty() && !matches!(raw.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
            tracing::warn!(value = %raw, "XIAOHU_NATIVE_GI_CACHE_HZ must be 20..=120; ignored");
        }
        hz
    })
}

fn surface_cells() -> Option<u32> {
    static CELLS: OnceLock<Option<u32>> = OnceLock::new();
    *CELLS.get_or_init(|| {
        let raw = std::env::var("XIAOHU_NATIVE_GI_SURFACE_CELLS").ok()?;
        let cells = parse_surface_cells(&raw);
        if let Some(cells) = cells {
            tracing::info!(cells, "PC renderer: primary GI cache schedule capped at {cells} cells/frame (XIAOHU_NATIVE_GI_SURFACE_CELLS)");
        } else if !raw.trim().is_empty() && !matches!(raw.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
            tracing::warn!(value = %raw, "XIAOHU_NATIVE_GI_SURFACE_CELLS must be 24..=255; ignored");
        }
        cells
    })
}

fn check_cache(hash: u64) -> Option<usize> {
    match hash {
        CHECK_HITS => Some(0),
        CHECK_SURFACES => Some(1),
        _ => None,
    }
}

fn schedule_cache(hash: u64) -> Option<usize> {
    match hash {
        SCHED_HITS => Some(0),
        SCHED_SURFACES => Some(1),
        _ => None,
    }
}

#[derive(Debug)]
struct Rate {
    last_frame: Option<u64>,
    last_us: u64,
    steady: u32,
    due_us: u64,
    last_ran: bool,
}

impl Rate {
    const fn new() -> Self {
        Self { last_frame: None, last_us: 0, steady: 0, due_us: 0, last_ran: true }
    }

    /// Whether the check runs at `(frame, now_us)` for `period_us`, with an initial anti-phase
    /// offset `phase_us` (`0` for hits, `period_us / 2` for surfaces) after `SETTLE` frames.
    fn runs_now(&mut self, frame: u64, now_us: u64, period_us: u64, phase_us: u64) -> bool {
        let first_due = |now: u64| now.saturating_add(period_us.saturating_sub(phase_us));
        match self.last_frame {
            Some(last) if last == frame => return self.last_ran,
            Some(last) if frame < last && last - frame <= LATE_MOST => return self.last_ran,
            Some(last) if frame > last => {
                let took = now_us.saturating_sub(self.last_us) / (frame - last);
                self.last_frame = Some(frame);
                self.last_us = now_us;
                if took >= LONG_US {
                    self.steady = 0;
                    self.due_us = first_due(now_us);
                    self.last_ran = true;
                    return true;
                }
                self.steady = self.steady.saturating_add(1);
            }
            _ => {
                self.last_frame = Some(frame);
                self.last_us = now_us;
                self.steady = 0;
                self.due_us = first_due(now_us);
                self.last_ran = true;
                return true;
            }
        }
        if self.steady < SETTLE {
            self.due_us = first_due(now_us);
            self.last_ran = true;
            return true;
        }
        if now_us + EARLY_US < self.due_us {
            self.last_ran = false;
            return false;
        }
        // (Behind a pause, a cutscene or a long frame it goes on in its own beat: begun anew from now, the two caches would be left out in the same frames
        // from then on, and their work would come in every other frame together.)
        let over = now_us.saturating_sub(self.due_us) / period_us.max(1);
        self.due_us = self.due_us.saturating_add((over + 1).saturating_mul(period_us));
        self.last_ran = true;
        true
    }
}

#[derive(Debug)]
struct Pace {
    last: Option<(u64, u64)>,
    frame_us: u64,
    steady: u32,
}

impl Pace {
    const fn new() -> Self {
        Self { last: None, frame_us: 0, steady: 0 }
    }

    fn budget(&mut self, frame: u64, now_us: u64, hz: u32) -> u32 {
        match self.last {
            Some((last, _)) if last == frame => {}
            Some((last, _)) if frame < last && last - frame <= LATE_MOST => {}
            Some((last, at)) if frame > last => {
                let took = now_us.saturating_sub(at) / (frame - last);
                self.last = Some((frame, now_us));
                if took >= LONG_US {
                    self.frame_us = 0;
                    self.steady = 0;
                } else {
                    self.frame_us = if self.frame_us == 0 { took } else { (self.frame_us * 15 + took) / 16 };
                    self.steady = self.steady.saturating_add(1);
                }
            }
            _ => {
                self.last = Some((frame, now_us));
                self.frame_us = 0;
                self.steady = 0;
            }
        }
        if !self.settled() {
            return BUDGET;
        }
        let cells = (u64::from(BUDGET) * u64::from(hz) * self.frame_us).div_ceil(1_000_000);
        cells.clamp(u64::from(LEAST), u64::from(BUDGET)) as u32
    }

    fn settled(&self) -> bool {
        self.steady >= SETTLE
    }
}

/// Telemetry for [`GI_CHECK_REST`] since the last periodic report: `[ran_hits, skipped_hits, ran_surfaces, skipped_surfaces, guarded]`.
static CHECK_COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn check_rest_hz_from(raw: Option<&str>) -> u32 {
    raw.and_then(parse_check_hz).unwrap_or(CHECK_REST_HZ)
}

fn check_rest_hz() -> u32 {
    static HZ: OnceLock<u32> = OnceLock::new();
    *HZ.get_or_init(|| {
        let hz = check_rest_hz_from(std::env::var("XIAOHU_NATIVE_GI_CHECK_HZ").ok().as_deref());
        tracing::info!(
            hz,
            "PC renderer: GI ShadeVerify change checks paced to {hz} Hz in anti-phase (XIAOHU_NATIVE_PC_GI_CHECK_REST=1)"
        );
        hz
    })
}

fn woken_recently(now_us: u64, woke_us: u64) -> bool {
    woke_us != 0 && now_us.saturating_sub(woke_us) <= WAKE_HOLD_US
}

#[derive(Debug)]
struct RestRate {
    last_frame: Option<u64>,
    last_us: u64,
    settle_until: u64,
    due_us: u64,
    last_ran: bool,
}

impl RestRate {
    const fn new() -> Self {
        Self { last_frame: None, last_us: 0, settle_until: 0, due_us: 0, last_ran: true }
    }

    /// Whether `ShadeVerify` runs at `(frame, now_us)` on a global `period_us` grid offset by `phase_us`.
    /// Uses wall-clock settle (`CHECK_REST_SETTLE_US`) so cadence is independent of `probe_rest` frame skips,
    /// resets on startup and on any wall-clock gap `>= LONG_US` (loads/pauses/menus), and keeps the grid warm
    /// while `allow_skip` is `false` so live `XIAOHU_NATIVE_PC_PARTS` turns and wakes never break anti-phase.
    fn runs_now(&mut self, frame: u64, now_us: u64, period_us: u64, phase_us: u64, allow_skip: bool) -> bool {
        let period = period_us.max(1);
        let grid_due = |now: u64| {
            let phase = phase_us % period;
            let from = now.saturating_add(period / 2);
            phase.saturating_add(from.saturating_sub(phase).div_ceil(period).saturating_mul(period))
        };
        match self.last_frame {
            Some(last) if last == frame => return self.last_ran,
            Some(last) if frame < last && last - frame <= LATE_MOST => return self.last_ran,
            Some(last) if frame > last => {
                let gap_us = now_us.saturating_sub(self.last_us);
                self.last_frame = Some(frame);
                self.last_us = now_us;
                if gap_us >= LONG_US {
                    self.settle_until = now_us.saturating_add(CHECK_REST_SETTLE_US);
                    self.due_us = grid_due(now_us);
                    self.last_ran = true;
                    return true;
                }
            }
            _ => {
                self.last_frame = Some(frame);
                self.last_us = now_us;
                self.settle_until = now_us.saturating_add(CHECK_REST_SETTLE_US);
                self.due_us = grid_due(now_us);
                self.last_ran = true;
                return true;
            }
        }
        if now_us < self.settle_until {
            self.due_us = grid_due(now_us);
            self.last_ran = true;
            return true;
        }
        if now_us + EARLY_US < self.due_us {
            self.last_ran = !allow_skip;
            return !allow_skip;
        }
        let over = now_us.saturating_sub(self.due_us) / period;
        self.due_us = self.due_us.saturating_add((over + 1).saturating_mul(period));
        self.last_ran = true;
        true
    }
}

fn skip_check_rest(cache: usize, hash: u64, frame: u64) -> bool {
    if !super::light::rays() {
        return false;
    }
    let hz = check_rest_hz();
    let active = GI_CHECK_REST.on();
    let now_us = crate::engine::beats::now_us();
    let guarded = crate::script_watch::cutscene_plays()
        || crate::engine::is_looked_at_closely()
        || woken_recently(now_us, crate::engine::beats::caches_woke_us());
    let allow_skip = active && !guarded;
    static RATES: [Mutex<RestRate>; 2] = [const { Mutex::new(RestRate::new()) }; 2];
    let period_us = 1_000_000 / u64::from(hz);
    let phase_us = if cache == 1 { period_us / 2 } else { 0 };
    let skip = !RATES[cache]
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .runs_now(frame, now_us, period_us, phase_us, allow_skip);
    if active {
        let base = cache * 2;
        CHECK_COUNTS[base + usize::from(skip)].fetch_add(1, Relaxed);
        if guarded {
            CHECK_COUNTS[4].fetch_add(1, Relaxed);
        }
    }
    if skip {
        static SAID: [Once; 2] = [const { Once::new() }; 2];
        SAID[cache].call_once(|| {
            tracing::info!(
                program = format_args!("{hash:016x}"),
                hz,
                "PC renderer: gi_check_rest skipped GI ShadeVerify on non-due frame (first time)"
            );
        });
    }
    skip
}

fn format_line([ran_h, skip_h, ran_s, skip_s, guarded]: [u64; 5], hz: u32) -> Option<String> {
    let total_h = ran_h + skip_h;
    let total_s = ran_s + skip_s;
    if total_h == 0 && total_s == 0 {
        return None;
    }
    let pct = |skip: u64, total: u64| if total == 0 { 0 } else { (skip * 100 + total / 2) / total };
    let guard = if guarded > 0 { format!(" (guarded {guarded})") } else { String::new() };
    Some(format!(
        "PC renderer: gi_check_rest ({hz} Hz): hits skipped {skip_h}/{total_h} ({}%), surfaces skipped {skip_s}/{total_s} ({}%){guard}",
        pct(skip_h, total_h),
        pct(skip_s, total_s),
    ))
}

/// Periodic report line for [`GI_CHECK_REST`] (called from `render/hooks.rs::others_lines`).
pub(super) fn line() -> Option<String> {
    let counts = CHECK_COUNTS.each_ref().map(|n| n.swap(0, Relaxed));
    if counts[0] + counts[1] + counts[2] + counts[3] == 0 {
        return None;
    }
    format_line(counts, check_rest_hz())
}

/// Telemetry for [`GI_CACHE_SPREAD`] schedule budget spreading: `[hits_spread, hits_full, surf_spread, surf_full, guarded]`.
static SPREAD_COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn parse_spread_cells(raw: &str) -> Option<u32> {
    raw.trim().parse::<u32>().ok().filter(|cells| (LEAST..BUDGET).contains(cells))
}

fn spread_cells_from(raw: Option<&str>) -> u32 {
    raw.and_then(parse_spread_cells).unwrap_or(SPREAD_CELLS_DEFAULT)
}

fn spread_cells() -> u32 {
    static CELLS: OnceLock<u32> = OnceLock::new();
    *CELLS.get_or_init(|| {
        let cells = spread_cells_from(std::env::var("XIAOHU_NATIVE_GI_SPREAD_CELLS").ok().as_deref());
        tracing::info!(
            cells,
            "PC renderer: gi_cache_spread spreads steady GI schedule renewals to {cells} cells/run with 1-in-2 cache cap (XIAOHU_NATIVE_PC_GI_CACHE_SPREAD=1)"
        );
        cells
    })
}

/// Wall-clock settle and active-run stride tracker for [`GI_CACHE_SPREAD`], staying warm across live `XIAOHU_NATIVE_PC_PARTS` turns.
#[derive(Debug)]
struct SpreadSettle {
    last_frame: Option<u64>,
    last_us: u64,
    settle_until: u64,
    settled: bool,
    /// Smoothed engine frames per active cache run, in 1/8-frame units (`8` = every frame, `16` = 1 in 2).
    stride_x8: u32,
}

impl SpreadSettle {
    const fn new() -> Self {
        Self { last_frame: None, last_us: 0, settle_until: 0, settled: false, stride_x8: 8 }
    }

    fn ready(&mut self, frame: u64, now_us: u64) -> bool {
        match self.last_frame {
            Some(last) if last == frame => return self.settled,
            Some(last) if frame < last && last - frame <= LATE_MOST => return self.settled,
            Some(last) if frame > last => {
                let took_us = now_us.saturating_sub(self.last_us) / (frame - last);
                let step_x8 = (frame - last).min(8) as u32 * 8;
                self.last_frame = Some(frame);
                self.last_us = now_us;
                if took_us >= LONG_US {
                    self.settle_until = now_us.saturating_add(CHECK_REST_SETTLE_US);
                    self.settled = false;
                    self.stride_x8 = 8;
                    return false;
                }
                self.stride_x8 = (self.stride_x8 * 7 + step_x8) / 8;
            }
            _ => {
                self.last_frame = Some(frame);
                self.last_us = now_us;
                self.settle_until = now_us.saturating_add(CHECK_REST_SETTLE_US);
                self.settled = false;
                self.stride_x8 = 8;
                return false;
            }
        }
        self.settled = now_us >= self.settle_until;
        self.settled
    }
}

/// Keeps effective world-GI turnover at or above [`LEAST`] (96) cells per engine frame so ~20,000 active hit cells never exceed the 255-frame forced-renewal
/// age cap, and stands down altogether while `REST_SLOW_EVEN` already paces `probe_rest` below 39 fps.
fn effective_spread_cells(cells: u32, stride_x8: u32, slow_even: bool) -> Option<u32> {
    if slow_even {
        return None;
    }
    let floor = (u64::from(LEAST) * u64::from(stride_x8.max(8))).div_ceil(8) as u32;
    let eff = cells.max(floor);
    (eff < BUDGET).then_some(eff)
}

fn spread_cells_for(cache: usize, hash: u64, frame: u64) -> Option<u32> {
    if !super::light::rays() {
        return None;
    }
    let cells = spread_cells();
    let active = GI_CACHE_SPREAD.on();
    let now_us = crate::engine::beats::now_us();
    static SETTLE: Mutex<SpreadSettle> = Mutex::new(SpreadSettle::new());
    let (settled, stride_x8) = {
        let mut s = SETTLE.lock().unwrap_or_else(|e| e.into_inner());
        (s.ready(frame, now_us), s.stride_x8)
    };
    let eff_cells = effective_spread_cells(cells, stride_x8, crate::engine::beats::slow_even_active());
    let guarded = !settled
        || eff_cells.is_none()
        || crate::script_watch::cutscene_plays()
        || crate::engine::is_looked_at_closely()
        || woken_recently(now_us, crate::engine::beats::caches_woke_us());
    if !active {
        return None;
    }
    let base = cache * 2;
    if guarded {
        SPREAD_COUNTS[base + 1].fetch_add(1, Relaxed);
        SPREAD_COUNTS[4].fetch_add(1, Relaxed);
        return None;
    }
    let eff = eff_cells?;
    SPREAD_COUNTS[base].fetch_add(1, Relaxed);
    static SAID: [Once; 2] = [const { Once::new() }; 2];
    SAID[cache].call_once(|| {
        tracing::info!(
            program = format_args!("{hash:016x}"),
            cells = eff,
            "PC renderer: gi_cache_spread reduced steady GI schedule budget (first time)"
        );
    });
    Some(eff)
}

fn format_spread_line([hits_s, hits_f, surf_s, surf_f, guarded]: [u64; 5], [gap_rested, gap_due]: [u64; 2], cells: u32) -> Option<String> {
    let total_h = hits_s + hits_f;
    let total_s = surf_s + surf_f;
    if total_h + total_s + gap_rested + gap_due == 0 {
        return None;
    }
    let guard = if guarded > 0 { format!(", guarded {guarded}") } else { String::new() };
    Some(format!(
        "PC renderer: gi_cache_spread ({cells} cells/run, 1-in-2 steady): gap rested {gap_rested} ({gap_due} due), schedule spread hits {hits_s}/{total_h}, surfaces {surf_s}/{total_s}{guard} (XIAOHU_NATIVE_PC_GI_CACHE_SPREAD=0: not)"
    ))
}

/// Periodic report line for [`GI_CACHE_SPREAD`] (called from `render/hooks.rs::others_lines`).
pub(super) fn spread_line() -> Option<String> {
    let counts = SPREAD_COUNTS.each_ref().map(|n| n.swap(0, Relaxed));
    let gap = crate::engine::probe_rest::take_spread_gap();
    if counts.iter().sum::<u64>() + gap[0] + gap[1] == 0 {
        return None;
    }
    format_spread_line(counts, gap, spread_cells())
}

/// Whether an indirect compute dispatch for `hash` is a GI `ShadeVerify` check that is not due
/// yet and should be left out. Always `false` when neither [`GI_CHECK_REST`] nor
/// `XIAOHU_NATIVE_GI_CHECK_HZ` is active, or when RT is off.
pub(super) fn skip_check(hash: u64, frame: u64) -> bool {
    let Some(cache) = check_cache(hash) else { return false };
    if GI_CHECK_REST.is_asked_for() {
        return skip_check_rest(cache, hash, frame);
    }
    let Some(hz) = check_hz() else { return false };
    if !super::light::rays() || stands_down() {
        return false;
    }
    static START: OnceLock<Instant> = OnceLock::new();
    static RATES: [Mutex<Rate>; 2] = [const { Mutex::new(Rate::new()) }; 2];
    let now_us = START.get_or_init(Instant::now).elapsed().as_micros() as u64;
    let period_us = 1_000_000 / u64::from(hz);
    let phase_us = if cache == 1 { period_us / 2 } else { 0 };
    let skip = !RATES[cache]
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .runs_now(frame, now_us, period_us, phase_us);
    if skip {
        static SAID: [Once; 2] = [const { Once::new() }; 2];
        SAID[cache].call_once(|| {
            tracing::info!(program = format_args!("{hash:016x}"), hz, "PC renderer: GI ShadeVerify skipped on non-due frame (first time)");
        });
    }
    skip
}

/// Reduced schedule cell budget for `hash` at `frame`, or `None` when `hash` is not a GI schedule,
/// no pacing switch is active, RT is off, or the title's own `BUDGET` applies.
pub(super) fn cells_for(hash: u64, frame: u64) -> Option<u32> {
    let cache = schedule_cache(hash)?;
    if GI_CACHE_SPREAD.is_asked_for() {
        let spread = spread_cells_for(cache, hash, frame);
        if GI_CACHE_SPREAD.on() {
            return spread;
        }
    }
    let hz = cache_hz();
    let limit = if hash == SCHED_SURFACES { surface_cells() } else { None };
    if hz.is_none() && limit.is_none() {
        return None;
    }
    if !super::light::rays() || stands_down() {
        return None;
    }
    static START: OnceLock<Instant> = OnceLock::new();
    static PACE: Mutex<Pace> = Mutex::new(Pace::new());
    let now_us = START.get_or_init(Instant::now).elapsed().as_micros() as u64;
    let mut pace = PACE.lock().unwrap_or_else(|e| e.into_inner());
    let cells = pace.budget(frame, now_us, hz.unwrap_or(EVERY_FRAME));
    let capped = match limit.filter(|_| pace.settled()) {
        Some(limit) => cells.min(limit),
        None => cells,
    };
    drop(pace);
    (capped < BUDGET).then_some(capped)
}

/// Finds the unique destination word index in `words` (built from `from`) holding `BUDGET` (256)
/// as a `Source::Constant`, preceded immediately (`dword - 1`) in the same root constant `slot` by
/// a small list index (`< 32`). Returns `None` if absent or ambiguous.
pub(super) fn budget_word_index(from: &[(u32, Source)], words: &[u32]) -> Option<usize> {
    let mut found = None;
    for &(dest, src) in from {
        let Source::Constant { slot, dword } = src else { continue };
        if dword == 0 || words.get(dest as usize).copied() != Some(BUDGET) {
            continue;
        }
        let prev_small = from.iter().any(|&(pdest, psrc)| {
            matches!(psrc, Source::Constant { slot: s, dword: d } if s == slot && d == dword - 1)
                && words.get(pdest as usize).copied().is_some_and(|v| v < 32)
        });
        if prev_small {
            if found.is_some() {
                return None;
            }
            found = Some(dest as usize);
        }
    }
    found
}

/// Replaces the verified `BUDGET` root constant in `words` with `cells`, logging once on first
/// actual write or once if the expected constant layout was not found.
pub(super) fn apply_budget(hash: u64, cells: u32, from: &[(u32, Source)], words: &mut [u32]) {
    let Some(cache) = schedule_cache(hash) else { return };
    if let Some(dest) = budget_word_index(from, words)
        && let Some(to) = words.get_mut(dest)
    {
        *to = cells;
        static SAID: [Once; 2] = [const { Once::new() }; 2];
        SAID[cache].call_once(|| {
            tracing::info!(
                program = format_args!("{hash:016x}"),
                cells,
                dest,
                "PC renderer: GI schedule budget reduced (first time)"
            );
        });
    } else {
        static MISSED: [Once; 2] = [const { Once::new() }; 2];
        MISSED[cache].call_once(|| {
            tracing::warn!(
                program = format_args!("{hash:016x}"),
                "PC renderer: GI schedule budget constant not found in root words; left at stock 256"
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs_settled(frame_us: u64, frames: u64, hz: u64, phase_us: u64) -> Vec<bool> {
        let mut rate = Rate::new();
        let period = 1_000_000 / hz;
        let settle = u64::from(SETTLE) + 1;
        (0..settle + frames)
            .map(|i| rate.runs_now(i, i * frame_us, period, phase_us))
            .skip(settle as usize)
            .collect()
    }

    fn after(frame_us: u64, frames: u64, hz: u32) -> u32 {
        let mut pace = Pace::new();
        (0..frames).fold(BUDGET, |_, i| pace.budget(i, i * frame_us, hz))
    }

    #[test]
    fn switches_reject_invalid_and_off_values() {
        assert_eq!(parse_check_hz(" 30 "), Some(30));
        for off in ["", "0", "off", "9", "121", "-30", "30.5"] {
            assert_eq!(parse_check_hz(off), None, "{off}");
        }
        assert_eq!(parse_cache_hz(" 30 "), Some(30));
        for off in ["", "0", "off", "19", "121", "-30"] {
            assert_eq!(parse_cache_hz(off), None, "{off}");
        }
        assert_eq!(parse_surface_cells(" 24 "), Some(24));
        assert_eq!(parse_surface_cells("255"), Some(255));
        for off in ["", "0", "off", "23", "256", "-24"] {
            assert_eq!(parse_surface_cells(off), None, "{off}");
        }
    }

    #[test]
    fn the_consoles_pace_fills_in_only_what_is_unset() {
        let said = |var: Option<&str>, console| rate_said(var.map(str::to_owned), || console);
        assert_eq!(said(None, false), None);
        assert_eq!(said(None, true).as_deref().and_then(parse_check_hz), Some(30));
        assert_eq!(said(None, true).as_deref().and_then(parse_cache_hz), Some(30));
        assert_eq!(said(Some("45"), true).as_deref().and_then(parse_check_hz), Some(45));
        assert_eq!(said(Some("0"), true).as_deref().and_then(parse_check_hz), None, "switched off by hand");
        assert_eq!(said(Some(" "), true).as_deref().and_then(parse_check_hz), Some(30), "said without a word");
    }

    #[test]
    fn after_a_cutscene_the_pace_goes_on_without_a_burst() {
        // (While one plays nobody asks, so the next frame asked about is many frames later.)
        let mut rate = Rate::new();
        let settle = u64::from(SETTLE) + 10;
        for i in 0..settle {
            let _ = rate.runs_now(i, i * 16_667, 33_333, 0);
        }
        let ran = (settle + 6_000..settle + 6_600).filter(|&i| rate.runs_now(i, i * 16_667, 33_333, 0)).count();
        assert!((295..=310).contains(&ran), "{ran}");
        // The two caches still take turns behind it.
        let mut both = [Rate::new(), Rate::new()];
        for i in (0..settle).chain(settle + 6_001..settle + 6_600) {
            let [hits, surfaces] = [0, 1].map(|n| both[n].runs_now(i, i * 16_667, 33_333, 16_666 * n as u64));
            assert!(hits || surfaces, "frame {i}");
        }
        let mut pace = Pace::new();
        for i in 0..settle {
            pace.budget(i, i * 16_667, 30);
        }
        let later = settle + 6_000;
        assert!((96..=140).contains(&pace.budget(later, later * 16_667, 30)));
    }

    #[test]
    fn only_known_gi_programs_match() {
        assert_eq!(check_cache(CHECK_HITS), Some(0));
        assert_eq!(check_cache(CHECK_SURFACES), Some(1));
        assert_eq!(check_cache(SCHED_HITS), None);
        assert_eq!(schedule_cache(SCHED_HITS), Some(0));
        assert_eq!(schedule_cache(SCHED_SURFACES), Some(1));
        assert_eq!(schedule_cache(0xa53a_7977_fe76_2268), None);
    }

    #[test]
    fn check_cadence_matches_target_rate_and_staggers_caches() {
        assert!(runs_settled(33_333, 300, 30, 0).iter().all(|r| *r));
        assert!(runs_settled(40_000, 300, 30, 16_666).iter().all(|r| *r));
        let at_45 = runs_settled(22_222, 900, 30, 0);
        assert!((595..=610).contains(&at_45.iter().filter(|r| **r).count()));
        assert!(at_45.windows(2).all(|w| w[0] || w[1]));
        let hits_60 = runs_settled(16_667, 600, 30, 0);
        let surf_60 = runs_settled(16_667, 600, 30, 16_666);
        assert!((295..=310).contains(&hits_60.iter().filter(|r| **r).count()));
        assert!((295..=310).contains(&surf_60.iter().filter(|r| **r).count()));
        // Anti-phase stagger: both caches never skip on the same frame at 60 fps.
        assert!(hits_60.iter().zip(&surf_60).all(|(&a, &b)| a || b));
    }

    #[test]
    fn check_settles_at_startup_and_after_load_or_pause() {
        let mut rate = Rate::new();
        for i in 0..u64::from(SETTLE) {
            assert!(rate.runs_now(i, i * 16_667, 33_333, 0), "startup frame {i}");
        }
        let paused_frame = u64::from(SETTLE) + 10;
        for i in u64::from(SETTLE)..paused_frame {
            let _ = rate.runs_now(i, i * 16_667, 33_333, 0);
        }
        let after_load_us = 5_000_000;
        for j in 0..u64::from(SETTLE) {
            assert!(
                rate.runs_now(paused_frame + j, after_load_us + j * 16_667, 33_333, 0),
                "post-load settle frame {j}"
            );
        }
    }

    #[test]
    fn schedule_budget_scales_with_frame_time_and_respects_settle() {
        assert_eq!(after(20_000, 60, 30), BUDGET);
        assert_eq!(after(21_277, 300, 30), 164);
        assert_eq!(after(16_667, 300, 30), 129);
        assert_eq!(after(33_334, 300, 30), BUDGET);
        assert_eq!(after(5_000, 300, 30), LEAST);
        assert_eq!(after(16_667, 300, EVERY_FRAME), BUDGET);
        assert!(20_000 / LEAST < 255);
        assert!(2_112 / LEAST_SURFACES < 255);
    }

    #[test]
    fn schedule_budget_handles_loads_and_out_of_order_lists() {
        let mut pace = Pace::new();
        for i in 0..100 {
            pace.budget(i, i * 20_000, 30);
        }
        let steady = pace.budget(100, 2_000_000, 30);
        assert!(steady < BUDGET);
        assert_eq!(pace.budget(99, 2_001_000, 30), steady);
        assert_eq!(pace.budget(100, 2_015_000, 30), steady);
        assert_eq!(pace.budget(101, 2_400_000, 30), BUDGET);
    }

    #[test]
    fn budget_word_index_requires_unique_predecessor_in_same_slot() {
        let c = |slot, dword| Source::Constant { slot, dword };
        assert_eq!(budget_word_index(&[(0, c(1, 0)), (1, c(1, 1)), (2, c(1, 2))], &[12, 256, 18]), Some(1));
        assert_eq!(budget_word_index(&[(4, c(0, 3)), (3, c(0, 2))], &[0, 0, 0, 17, 256]), Some(4));
        // Wrong slot, no predecessor, large predecessor, or ambiguous pair.
        assert_eq!(budget_word_index(&[(0, c(0, 0)), (1, c(1, 1))], &[12, 256]), None);
        assert_eq!(budget_word_index(&[(0, c(1, 0))], &[256]), None);
        assert_eq!(budget_word_index(&[(0, c(1, 0)), (1, c(1, 1))], &[4096, 256]), None);
        assert_eq!(
            budget_word_index(
                &[(0, c(0, 0)), (1, c(0, 1)), (2, c(1, 0)), (3, c(1, 1))],
                &[12, 256, 17, 256],
            ),
            None,
        );
    }

    #[test]
    fn gi_check_rest_paces_at_ten_hz_in_anti_phase_across_probe_cadences() {
        let period = 1_000_000 / u64::from(CHECK_REST_HZ);
        // Both 30 Hz active-cache cadence (probe_rest ON at 60 fps) and 60 Hz (probe_rest OFF).
        for (step_frames, step_us) in [(2u64, 33_333u64), (1, 16_667), (1, 13_889)] {
            let (mut hits, mut surf) = (RestRate::new(), RestRate::new());
            let (mut ran_h, mut ran_s, mut both) = (0u64, 0u64, 0u64);
            let settle_steps = CHECK_REST_SETTLE_US / step_us + 2;
            let measure_steps = 10_000_000 / step_us;
            for i in 0..settle_steps + measure_steps {
                let frame = i * step_frames;
                let now = i * step_us;
                let h = hits.runs_now(frame, now, period, 0, true);
                let s = surf.runs_now(frame, now + 200, period, period / 2, true);
                if i >= settle_steps {
                    ran_h += u64::from(h);
                    ran_s += u64::from(s);
                    both += u64::from(h && s);
                }
            }
            // 10 s measurement window at 10 Hz -> ~100 runs each, never in the same frame.
            assert!((95..=105).contains(&ran_h), "step_us={step_us}: ran_h={ran_h}");
            assert!((95..=105).contains(&ran_s), "step_us={step_us}: ran_s={ran_s}");
            assert_eq!(both, 0, "step_us={step_us}: hits and surfaces collided {both} times");
        }
    }

    #[test]
    fn gi_check_rest_settles_after_pause_and_stays_warm_across_live_turns_and_wakes() {
        let period = 1_000_000 / u64::from(CHECK_REST_HZ);
        let mut rate = RestRate::new();
        // Warm up during OFF turn (allow_skip = false): never skips during settle or OFF turn.
        for i in 0..120u64 {
            assert!(rate.runs_now(i * 2, i * 33_333, period, 0, false), "off turn frame {i}");
        }
        // Live ON turn begins immediately after: skips non-due frames without re-settling.
        let skipped_on = (120..150u64)
            .filter(|&i| !rate.runs_now(i * 2, i * 33_333, period, 0, true))
            .count();
        assert!((18..=22).contains(&skipped_on), "skipped_on={skipped_on}");
        // Wall-clock pause/load gap (>= LONG_US) resets the 2 s settle window.
        let after_pause = 150 * 33_333 + LONG_US + 50_000;
        for j in 0..60u64 {
            assert!(
                rate.runs_now(300 + j * 2, after_pause + j * 33_333, period, 0, true),
                "post-pause settle step {j}"
            );
        }
    }

    #[test]
    fn gi_check_rest_wake_window_hz_override_and_log_line() {
        assert!(!woken_recently(1_000_000, 0));
        assert!(woken_recently(1_000_000, 1_000_000));
        assert!(woken_recently(1_067_000, 1_000_000));
        assert!(!woken_recently(1_067_001, 1_000_000));
        // Cross-thread race where wake timestamp is slightly ahead still guards safely.
        assert!(woken_recently(1_000_000, 1_000_050));
        assert_eq!(check_rest_hz_from(None), CHECK_REST_HZ);
        assert_eq!(check_rest_hz_from(Some("15")), 15);
        assert_eq!(check_rest_hz_from(Some("bad")), CHECK_REST_HZ);
        assert_eq!(format_line([0, 0, 0, 0, 0], 10), None);
        assert_eq!(
            format_line([70, 140, 70, 140, 12], 10).as_deref(),
            Some("PC renderer: gi_check_rest (10 Hz): hits skipped 140/210 (67%), surfaces skipped 140/210 (67%) (guarded 12)"),
        );
    }

    #[test]
    fn gi_cache_spread_settles_parses_bounds_and_formats_log_line() {
        assert_eq!(spread_cells_from(None), SPREAD_CELLS_DEFAULT);
        assert_eq!(spread_cells_from(Some("160")), 160);
        for bad in ["", "0", "95", "256", "abc"] {
            assert_eq!(spread_cells_from(Some(bad)), SPREAD_CELLS_DEFAULT, "{bad}");
        }
        let mut s = SpreadSettle::new();
        for i in 0..90u64 {
            assert!(!s.ready(i, i * 22_222), "startup settle frame {i}");
        }
        assert!(s.ready(95, 95 * 22_222), "settled past 2 s");
        assert!(s.ready(94, 95 * 22_222 + 500), "small out-of-order recording frame stays settled");
        // Pause/load gap resets the 2 s settle window.
        let after = 95 * 22_222 + LONG_US + 10_000;
        assert!(!s.ready(96, after));
        assert!(s.ready(200, after + CHECK_REST_SETTLE_US + 1_000));
        assert_eq!(format_spread_line([0; 5], [0; 2], 128), None);
        let text = format_spread_line([200, 20, 200, 20, 40], [55, 145], 128).unwrap();
        assert!(text.contains("128 cells/run") && text.contains("gap rested 55 (145 due)") && text.contains("hits 200/220"), "{text}");
        // Under REST_SLOW_EVEN (15-26 Hz caches) or >= 3-frame stride (90+ fps), spread stands down to keep turnover below the 255-frame cap.
        assert_eq!(effective_spread_cells(128, 8, true), None);
        assert_eq!(effective_spread_cells(128, 8, false), Some(128));
        assert_eq!(effective_spread_cells(128, 12, false), Some(144));
        assert_eq!(effective_spread_cells(128, 16, false), Some(192));
        assert_eq!(effective_spread_cells(128, 24, false), None);
    }
}
