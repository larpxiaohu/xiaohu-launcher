//! World things at driving speed (`XIAOHU_NATIVE_SMALL_CULL_AT_SPEED=1`, `XIAOHU_NATIVE_DETAIL_AT_SPEED=1`; both `When::Never`, off by itself).
//!
//! Small and far world props are drawn, shadowed, and recorded one by one, so leaving out tiny clutter at speed saves GPU draw/shadow/cull work
//! AND CPU command-list recording across every GPU vendor, with ray tracing on or off.
//!
//! Both settings (`small_cull_threshold` at `+0x55c` and `object_detail_distance` at `+0x524`) are `When::Now` fields in the engine's settings
//! block: committing them through [`super::hand_over`] sets `pending_flag_at` (never `restart_flag_at`), so they update live without a frame
//! reset, without reallocating render targets, and without compiling any new shader or pipeline.
//!
//! - `small_cull_at_speed`: above 12 m/s (back below 8 m/s via [`crate::render::samplers::camera_speed_mps`]), eases `small_cull_threshold` over
//!   1.5 s (6 discrete steps, 250 ms each) from the active baseline (2 in the optimised sets, 1 on console defaults) toward
//!   `XIAOHU_NATIVE_SMALL_CULL_SPEED_TO` (default `3.5`, clamped `1.0..=4.0`). Because culling is by projected screen size, houses, roads, cars,
//!   and near/medium signs and street lamps are naturally spared while tiny street clutter drops out sooner.
//! - `detail_at_speed`: above 12 m/s (back below 8 m/s), eases `object_detail_distance` over 1.5 s from the active baseline (e.g. `0.70`) down
//!   toward `XIAOHU_NATIVE_DETAIL_SPEED_TO` (default `0.55`, clamped `0.35..=0.95`). When `XIAOHU_NATIVE_OPTIMISED_FURTHER=1` already holds `0.55`
//!   this is a clean no-op unless `XIAOHU_NATIVE_DETAIL_SPEED_TO` is set lower.
//!
//! In Photo Mode, cutscenes, aiming, or when held off by a scene or turn, both snap back to step 0 immediately. When taking turns under
//! `XIAOHU_NATIVE_PC_PARTS`, active turns jump straight to steady state so 60-frame A/B turns measure the full effect rather than a ramp.
//! Explicit player choices (`settings.ini`, F1, Classic, env vars, `= own`, explicit `draw_distance`, or `XIAOHU_NATIVE_FARTHER=1`) are never
//! overridden.
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::Opt;
use crate::engine::parts::{DETAIL_AT_SPEED, SMALL_CULL_AT_SPEED};

/// Engine setting keys driven by this module.
pub(super) const SMALL_CULL: &str = "small_cull_threshold";
pub(super) const OBJECT_DETAIL: &str = "object_detail_distance";

const CULL_TO_ENV: &str = "XIAOHU_NATIVE_SMALL_CULL_SPEED_TO";
const DETAIL_TO_ENV: &str = "XIAOHU_NATIVE_DETAIL_SPEED_TO";

/// Shared speed hysteresis (m/s): engages above 12 m/s, disengages below 8 m/s.
const ENGAGE_MPS: f32 = 12.0;
const DISENGAGE_MPS: f32 = 8.0;

/// Soft easing in normal play: 6 discrete steps at 250 ms each = 1.5 s full transition.
pub(super) const STEPS: u8 = 6;
const STEP_PERIOD: Duration = Duration::from_millis(250);

/// Default speed targets and safe bounds.
const CULL_DEFAULT: f64 = 3.5;
const CULL_MIN: f64 = 1.0;
const CULL_MAX: f64 = 4.0;
const DETAIL_DEFAULT: f64 = 0.55;
const DETAIL_MIN: f64 = 0.35;
const DETAIL_MAX: f64 = 0.95;

#[derive(Clone, Copy, Debug)]
struct Config {
    cull: bool,
    cull_to: f64,
    detail: bool,
    detail_to: f64,
}

static CFG: OnceLock<Config> = OnceLock::new();
static CULL_STEP: AtomicU8 = AtomicU8::new(0);
static DETAIL_STEP: AtomicU8 = AtomicU8::new(0);
static TRACKER: Mutex<Tracker> = Mutex::new(Tracker::new());

static FRAMES: AtomicU64 = AtomicU64::new(0);
static ACTIVE_FRAMES: AtomicU64 = AtomicU64::new(0);
static RAMP_FRAMES: AtomicU64 = AtomicU64::new(0);
static GUARDED_FRAMES: AtomicU64 = AtomicU64::new(0);
static PEAK_SPEED_TENTHS: AtomicU32 = AtomicU32::new(0);
static COMMITS_CULL: AtomicU64 = AtomicU64::new(0);
static COMMITS_DETAIL: AtomicU64 = AtomicU64::new(0);
static LAST_CULL_MILLIS: AtomicU32 = AtomicU32::new(u32::MAX);
static LAST_DETAIL_MILLIS: AtomicU32 = AtomicU32::new(u32::MAX);
static DRAWS_ACTIVE_SUM: AtomicU64 = AtomicU64::new(0);
static DRAWS_ACTIVE_N: AtomicU64 = AtomicU64::new(0);
static DRAWS_IDLE_SUM: AtomicU64 = AtomicU64::new(0);
static DRAWS_IDLE_N: AtomicU64 = AtomicU64::new(0);

fn parse_target(said: Option<&str>, default: f64, lo: f64, hi: f64) -> f64 {
    said.and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map_or(default, |v| v.clamp(lo, hi))
}

/// Checks whether either speed-gated world-thing part is wanted and marks it in place before the renderer starts.
pub(super) fn install() {
    let cull = SMALL_CULL_AT_SPEED.wanted();
    let detail = DETAIL_AT_SPEED.wanted();
    if !cull && !detail {
        return;
    }
    let cull_to = parse_target(std::env::var(CULL_TO_ENV).ok().as_deref(), CULL_DEFAULT, CULL_MIN, CULL_MAX);
    let detail_to = parse_target(std::env::var(DETAIL_TO_ENV).ok().as_deref(), DETAIL_DEFAULT, DETAIL_MIN, DETAIL_MAX);
    let _ = CFG.set(Config { cull, cull_to, detail, detail_to });
    let secs = STEP_PERIOD.as_secs_f64() * f64::from(STEPS);
    if cull {
        SMALL_CULL_AT_SPEED.is_there(&format!(
            "small_cull_threshold eases to {cull_to:.2} above {ENGAGE_MPS:.0} m/s (back below {DISENGAGE_MPS:.0} m/s over {secs:.1} s; {CULL_TO_ENV})",
        ));
    }
    if detail {
        DETAIL_AT_SPEED.is_there(&format!(
            "object_detail_distance eases to {detail_to:.2} above {ENGAGE_MPS:.0} m/s (back below {DISENGAGE_MPS:.0} m/s over {secs:.1} s; {DETAIL_TO_ENV})",
        ));
    }
}

/// Smooth discrete ramp for one setting (`0..=STEPS`).
#[derive(Clone, Copy, Debug)]
struct Ramp {
    step: u8,
    last: Option<Instant>,
}

impl Ramp {
    const fn new() -> Ramp {
        Ramp { step: 0, last: None }
    }

    fn advance(&mut self, wanted: bool, immediate_off: bool, instant: bool, now: Instant) -> u8 {
        if immediate_off {
            self.step = 0;
            self.last = None;
            return 0;
        }
        let target = if wanted { STEPS } else { 0 };
        if instant {
            self.step = target;
            self.last = None;
            return self.step;
        }
        if self.step == target {
            self.last = None;
            return self.step;
        }
        let since = *self.last.get_or_insert(now);
        if now.saturating_duration_since(since) >= STEP_PERIOD {
            self.step = if target > self.step { self.step + 1 } else { self.step - 1 };
            self.last = (self.step != target).then_some(now);
        }
        self.step
    }
}

/// Shared hysteresis tracker plus independent ramps for both levers.
#[derive(Clone, Copy, Debug)]
struct Tracker {
    fast: bool,
    cull: Ramp,
    detail: Ramp,
}

impl Tracker {
    const fn new() -> Tracker {
        Tracker { fast: false, cull: Ramp::new(), detail: Ramp::new() }
    }

    fn step(&mut self, speed_mps: f32, guarded: bool, enabled: [bool; 2], works: [bool; 2], instant: [bool; 2], now: Instant) -> [u8; 2] {
        if guarded || !speed_mps.is_finite() {
            self.fast = false;
        } else if self.fast {
            if speed_mps < DISENGAGE_MPS {
                self.fast = false;
            }
        } else if speed_mps > ENGAGE_MPS {
            self.fast = true;
        }
        let c = if enabled[0] { self.cull.advance(self.fast, guarded || !works[0], instant[0], now) } else { 0 };
        let d = if enabled[1] { self.detail.advance(self.fast, guarded || !works[1], instant[1], now) } else { 0 };
        [c, d]
    }
}

/// Once a frame, on the thread that looks after the engine's settings: returns `[cull_changed, detail_changed]`.
pub(super) fn due() -> [bool; 2] {
    let Some(&cfg) = CFG.get() else { return [false, false] };
    let speed = crate::render::samplers::camera_speed_mps();
    let guarded = crate::script_watch::cutscene_plays()
        || crate::engine::is_looked_at_closely()
        || crate::engine::is_aiming()
        || crate::scene::photo::active()
        || crate::panels::menu_open();
    let works = [SMALL_CULL_AT_SPEED.works(), DETAIL_AT_SPEED.works()];
    let instant = [SMALL_CULL_AT_SPEED.turns(), DETAIL_AT_SPEED.turns()];
    let [cull_step, detail_step] = TRACKER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .step(speed, guarded, [cfg.cull, cfg.detail], works, instant, Instant::now());

    FRAMES.fetch_add(1, Relaxed);
    if guarded {
        GUARDED_FRAMES.fetch_add(1, Relaxed);
    }
    if speed.is_finite() && speed > 0.0 {
        let tenths = (speed * 10.0).round().clamp(0.0, 9999.0) as u32;
        PEAK_SPEED_TENTHS.fetch_max(tenths, Relaxed);
    }
    if cull_step == STEPS || detail_step == STEPS {
        ACTIVE_FRAMES.fetch_add(1, Relaxed);
    } else if cull_step > 0 || detail_step > 0 {
        RAMP_FRAMES.fetch_add(1, Relaxed);
    }

    let cull_changed = cfg.cull && CULL_STEP.swap(cull_step, Relaxed) != cull_step;
    let detail_changed = cfg.detail && DETAIL_STEP.swap(detail_step, Relaxed) != detail_step;
    [cull_changed, detail_changed]
}

/// Adjusts the resolved setting value for `o` by the active speed ramps.
/// `blocked` is true when the player explicitly chose `draw_distance` (including `= own`) or asked for `XIAOHU_NATIVE_FARTHER=1`.
pub(super) fn adjust(o: &Opt, own: f64, base: Option<f64>, blocked: bool) -> Option<f64> {
    let Some(&cfg) = CFG.get() else { return base };
    let steps = [
        if cfg.cull { CULL_STEP.load(Relaxed) } else { 0 },
        if cfg.detail { DETAIL_STEP.load(Relaxed) } else { 0 },
    ];
    adjust_at(o, own, base, blocked, steps, [cfg.cull_to, cfg.detail_to])
}

/// Pure adjustment helper for deterministic unit tests and [`adjust`].
pub(super) fn adjust_at(o: &Opt, own: f64, base: Option<f64>, blocked: bool, steps: [u8; 2], targets: [f64; 2]) -> Option<f64> {
    if o.value().is_some() || o.alone || blocked {
        return base;
    }
    let b = base.unwrap_or(own);
    match o.def.key {
        SMALL_CULL if steps[0] > 0 => {
            let target = targets[0].clamp(CULL_MIN, CULL_MAX);
            if target <= b + 1e-6 {
                return base;
            }
            let frac = f64::from(steps[0].min(STEPS)) / f64::from(STEPS);
            let v = (b + (target - b) * frac).clamp(b, CULL_MAX);
            Some((v * 1000.0).round() / 1000.0)
        }
        OBJECT_DETAIL if steps[1] > 0 && b > 0.0 => {
            let target = targets[1].clamp(DETAIL_MIN, DETAIL_MAX);
            if target >= b - 1e-6 {
                return base;
            }
            let frac = f64::from(steps[1].min(STEPS)) / f64::from(STEPS);
            let v = (b - (b - target) * frac).clamp(0.15, b);
            Some((v * 1000.0).round() / 1000.0)
        }
        _ => base,
    }
}

/// Notes live setting commits written into the engine's settings block.
pub(super) fn note_commit(cull: Option<f64>, detail: Option<f64>) {
    let Some(&cfg) = CFG.get() else { return };
    if cfg.cull && let Some(v) = cull {
        COMMITS_CULL.fetch_add(1, Relaxed);
        LAST_CULL_MILLIS.store((v * 1000.0).round().clamp(0.0, u32::MAX as f64) as u32, Relaxed);
    }
    if cfg.detail && let Some(v) = detail {
        COMMITS_DETAIL.fetch_add(1, Relaxed);
        LAST_DETAIL_MILLIS.store((v * 1000.0).round().clamp(0.0, u32::MAX as f64) as u32, Relaxed);
    }
}

/// Records per-frame draw counts split by steady-state active vs idle frames (called from `render/frames.rs::ends`).
pub(crate) fn record_draws(draws: u64, world: bool) {
    if !world || CFG.get().is_none() {
        return;
    }
    let c = CULL_STEP.load(Relaxed);
    let d = DETAIL_STEP.load(Relaxed);
    if c == STEPS || d == STEPS {
        DRAWS_ACTIVE_SUM.fetch_add(draws, Relaxed);
        DRAWS_ACTIVE_N.fetch_add(1, Relaxed);
    } else if c == 0 && d == 0 {
        DRAWS_IDLE_SUM.fetch_add(draws, Relaxed);
        DRAWS_IDLE_N.fetch_add(1, Relaxed);
    }
}

struct Snapshot {
    cfg: Config,
    cull_step: u8,
    detail_step: u8,
    cull_commits: u64,
    detail_commits: u64,
    last_cull: u32,
    last_detail: u32,
    frames: u64,
    active: u64,
    ramp: u64,
    guarded: u64,
    peak_tenths: u32,
    draws_active: (u64, u64),
    draws_idle: (u64, u64),
}

fn format_line(s: &Snapshot) -> String {
    let mut parts = Vec::new();
    if s.cfg.cull {
        let cur = if s.last_cull != u32::MAX { format!("{:.2}", f64::from(s.last_cull) / 1000.0) } else { "base".into() };
        parts.push(format!("small_cull={cur} (step {}/{STEPS}, to {:.2}, {} commits)", s.cull_step, s.cfg.cull_to, s.cull_commits));
    }
    if s.cfg.detail {
        let cur = if s.last_detail != u32::MAX { format!("{:.2}", f64::from(s.last_detail) / 1000.0) } else { "base".into() };
        parts.push(format!("detail={cur} (step {}/{STEPS}, to {:.2}, {} commits)", s.detail_step, s.cfg.detail_to, s.detail_commits));
    }
    let avg = |(sum, n): (u64, u64)| if n == 0 { "n/a".to_owned() } else { format!("{} ({n}f)", sum / n) };
    let peak = s.peak_tenths as f32 / 10.0;
    format!(
        "settings: world things at speed: {}; {}/{} frames active, {} ramping, {} guarded (peak {peak:.1} m/s; on > {ENGAGE_MPS:.0}, off < {DISENGAGE_MPS:.0}); draws active {} vs idle {}",
        parts.join(" | "),
        s.active,
        s.frames,
        s.ramp,
        s.guarded,
        avg(s.draws_active),
        avg(s.draws_idle),
    )
}

/// Periodic log line proving live operation (active/ramping/guarded frames, commits, effective values, and active vs idle draws).
pub(crate) fn line() -> Option<String> {
    let &cfg = CFG.get()?;
    if !cfg.cull && !cfg.detail {
        return None;
    }
    let snap = Snapshot {
        cfg,
        cull_step: CULL_STEP.load(Relaxed),
        detail_step: DETAIL_STEP.load(Relaxed),
        cull_commits: COMMITS_CULL.load(Relaxed),
        detail_commits: COMMITS_DETAIL.load(Relaxed),
        last_cull: LAST_CULL_MILLIS.load(Relaxed),
        last_detail: LAST_DETAIL_MILLIS.load(Relaxed),
        frames: FRAMES.swap(0, Relaxed),
        active: ACTIVE_FRAMES.swap(0, Relaxed),
        ramp: RAMP_FRAMES.swap(0, Relaxed),
        guarded: GUARDED_FRAMES.swap(0, Relaxed),
        peak_tenths: PEAK_SPEED_TENTHS.swap(0, Relaxed),
        draws_active: (DRAWS_ACTIVE_SUM.swap(0, Relaxed), DRAWS_ACTIVE_N.swap(0, Relaxed)),
        draws_idle: (DRAWS_IDLE_SUM.swap(0, Relaxed), DRAWS_IDLE_N.swap(0, Relaxed)),
    };
    Some(format_line(&snap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xiaohu_native_game::settings::SETTINGS;

    fn opt(key: &str, pick: Option<usize>, alone: bool, own: Option<f64>) -> Opt {
        let def = SETTINGS.iter().find(|def| def.key == key).unwrap();
        Opt { def, pick, env: None, classic: None, by_mode: false, alone, own, begun: None }
    }

    #[test]
    fn hysteresis_engages_above_12_holds_between_8_and_12_and_disengages_below_8() {
        let mut t = Tracker::new();
        let t0 = Instant::now();
        // Exactly 12.0 m/s does not engage yet; > 12.0 does.
        assert_eq!(t.step(12.0, false, [true, false], [true, false], [true, false], t0), [0, 0]);
        assert!(!t.fast);
        assert_eq!(t.step(12.1, false, [true, false], [true, false], [true, false], t0), [STEPS, 0]);
        assert!(t.fast);
        // Between 8.0 and 12.0 (inclusive) stays engaged.
        for v in [11.5, 10.0, 8.0] {
            assert_eq!(t.step(v, false, [true, false], [true, false], [true, false], t0), [STEPS, 0], "{v}");
            assert!(t.fast);
        }
        // Strictly below 8.0 disengages.
        assert_eq!(t.step(7.9, false, [true, false], [true, false], [true, false], t0), [0, 0]);
        assert!(!t.fast);
        // Stays off at 10.0 until > 12.0 again.
        assert_eq!(t.step(10.0, false, [true, false], [true, false], [true, false], t0), [0, 0]);
        assert!(!t.fast);
    }

    #[test]
    fn smooth_easing_takes_six_steps_without_single_frame_jump() {
        let mut t = Tracker::new();
        let t0 = Instant::now();
        // Crossing 12 m/s arms the ramp at step 0 (no jump in one frame).
        assert_eq!(t.step(20.0, false, [true, true], [true, true], [false, false], t0), [0, 0]);
        assert_eq!(t.step(20.0, false, [true, true], [true, true], [false, false], t0 + Duration::from_millis(200)), [0, 0]);
        // Each 250 ms advances by 1 step, reaching full step 6 at 1.5 s.
        for k in 1..=STEPS {
            let at = t0 + STEP_PERIOD * u32::from(k);
            assert_eq!(t.step(20.0, false, [true, true], [true, true], [false, false], at), [k, k], "up step {k}");
        }
        // Slowing below 8 m/s eases back down 1 step every 250 ms.
        let t_down = t0 + Duration::from_secs(3);
        assert_eq!(t.step(4.0, false, [true, true], [true, true], [false, false], t_down), [STEPS, STEPS]);
        for k in 1..=STEPS {
            let at = t_down + STEP_PERIOD * u32::from(k);
            let want = STEPS - k;
            assert_eq!(t.step(4.0, false, [true, true], [true, true], [false, false], at), [want, want], "down step {k}");
        }
    }

    #[test]
    fn mid_ramp_reversal_and_immediate_guard_reset() {
        let mut t = Tracker::new();
        let t0 = Instant::now();
        t.step(20.0, false, [true, true], [true, true], [false, false], t0);
        // Climb to step 3.
        for k in 1..=3u8 {
            assert_eq!(t.step(20.0, false, [true, true], [true, true], [false, false], t0 + STEP_PERIOD * u32::from(k)), [k, k]);
        }
        // Drop speed mid-ramp: steps back down to 2 on next 250 ms boundary.
        let t4 = t0 + STEP_PERIOD * 4;
        assert_eq!(t.step(3.0, false, [true, true], [true, true], [false, false], t4), [2, 2]);
        // Guarded (Photo Mode / cutscene / aiming) or !works snaps straight to 0 immediately.
        assert_eq!(t.step(25.0, true, [true, true], [true, true], [false, false], t4 + Duration::from_millis(16)), [0, 0]);
        assert!(!t.fast);
        // Re-engage to step 1, then hold off cull only (`works = [false, true]`): cull snaps to 0 while detail continues.
        let t5 = t4 + Duration::from_secs(1);
        t.step(25.0, false, [true, true], [true, true], [false, false], t5);
        assert_eq!(t.step(25.0, false, [true, true], [true, true], [false, false], t5 + STEP_PERIOD), [1, 1]);
        assert_eq!(t.step(25.0, false, [true, true], [false, true], [false, false], t5 + STEP_PERIOD * 2), [0, 2]);
        // NaN speed clears fast state safely.
        assert_eq!(t.step(f32::NAN, false, [true, true], [true, true], [true, true], t5 + STEP_PERIOD * 3), [0, 0]);
    }

    #[test]
    fn adjust_eases_monotonically_and_respects_player_choices() {
        let cull = opt(SMALL_CULL, None, false, Some(1.0));
        let detail = opt(OBJECT_DETAIL, None, false, Some(1.0));

        // Optimised set 2 baseline: small_cull 2.0 -> 3.5, object_detail 0.70 -> 0.55.
        assert_eq!(adjust_at(&cull, 1.0, Some(2.0), false, [0, 0], [3.5, 0.55]), Some(2.0));
        assert_eq!(adjust_at(&cull, 1.0, Some(2.0), false, [3, 0], [3.5, 0.55]), Some(2.75));
        assert_eq!(adjust_at(&cull, 1.0, Some(2.0), false, [6, 0], [3.5, 0.55]), Some(3.5));

        assert_eq!(adjust_at(&detail, 1.0, Some(0.70), false, [0, 0], [3.5, 0.55]), Some(0.70));
        assert_eq!(adjust_at(&detail, 1.0, Some(0.70), false, [0, 3], [3.5, 0.55]), Some(0.625));
        assert_eq!(adjust_at(&detail, 1.0, Some(0.70), false, [0, 6], [3.5, 0.55]), Some(0.55));

        // When OPTIMISED_FURTHER=1 already sets 0.55, default detail target 0.55 is a clean no-op.
        assert_eq!(adjust_at(&detail, 1.0, Some(0.55), false, [0, 6], [3.5, 0.55]), Some(0.55));
        // Lower explicit target (0.45) still eases 0.55 -> 0.45.
        assert_eq!(adjust_at(&detail, 1.0, Some(0.55), false, [0, 6], [3.5, 0.45]), Some(0.45));

        // Console default baseline (base = None, own = 1.0): still works and restores to None at step 0.
        assert_eq!(adjust_at(&cull, 1.0, None, false, [0, 0], [3.5, 0.55]), None);
        assert_eq!(adjust_at(&cull, 1.0, None, false, [6, 0], [3.5, 0.55]), Some(3.5));

        // Explicit player pick, `= own`, or blocked (`draw_distance` chosen / `FARTHER=1`): untouched.
        let picked = opt(SMALL_CULL, Some(0), false, Some(1.0));
        assert_eq!(adjust_at(&picked, 1.0, Some(0.0), false, [6, 6], [3.5, 0.55]), Some(0.0));
        let own_only = opt(SMALL_CULL, None, true, Some(1.0));
        assert_eq!(adjust_at(&own_only, 1.0, None, false, [6, 6], [3.5, 0.55]), None);
        assert_eq!(adjust_at(&cull, 1.0, Some(2.0), true, [6, 6], [3.5, 0.55]), Some(2.0));
        assert_eq!(adjust_at(&detail, 1.0, Some(0.70), true, [6, 6], [3.5, 0.55]), Some(0.70));

        // Other settings are never touched.
        let other = opt("shadow_soft_shadows", None, false, Some(2.0));
        assert_eq!(adjust_at(&other, 2.0, Some(1.0), false, [6, 6], [3.5, 0.55]), Some(1.0));
    }

    #[test]
    fn parse_target_clamps_and_falls_back() {
        assert_eq!(parse_target(None, CULL_DEFAULT, CULL_MIN, CULL_MAX), 3.5);
        assert_eq!(parse_target(Some(" 4.0 "), CULL_DEFAULT, CULL_MIN, CULL_MAX), 4.0);
        assert_eq!(parse_target(Some("9.0"), CULL_DEFAULT, CULL_MIN, CULL_MAX), 4.0);
        assert_eq!(parse_target(Some("0.1"), CULL_DEFAULT, CULL_MIN, CULL_MAX), 1.0);
        assert_eq!(parse_target(Some("NaN"), CULL_DEFAULT, CULL_MIN, CULL_MAX), 3.5);
        assert_eq!(parse_target(Some("0.45"), DETAIL_DEFAULT, DETAIL_MIN, DETAIL_MAX), 0.45);
        assert_eq!(parse_target(Some("0.1"), DETAIL_DEFAULT, DETAIL_MIN, DETAIL_MAX), 0.35);
    }

    #[test]
    fn periodic_log_line_includes_state_commits_and_draws() {
        let s = Snapshot {
            cfg: Config { cull: true, cull_to: 3.5, detail: true, detail_to: 0.55 },
            cull_step: 6,
            detail_step: 3,
            cull_commits: 12,
            detail_commits: 6,
            last_cull: 3500,
            last_detail: 625,
            frames: 300,
            active: 140,
            ramp: 24,
            guarded: 0,
            peak_tenths: 254,
            draws_active: (476_000, 140),
            draws_idle: (516_800, 136),
        };
        let line = format_line(&s);
        assert!(line.contains("small_cull=3.50 (step 6/6, to 3.50, 12 commits)"), "{line}");
        assert!(line.contains("detail=0.62 (step 3/6, to 0.55, 6 commits)") || line.contains("detail=0.63 (step 3/6, to 0.55, 6 commits)"), "{line}");
        assert!(line.contains("140/300 frames active, 24 ramping, 0 guarded (peak 25.4 m/s; on > 12, off < 8)"), "{line}");
        assert!(line.contains("draws active 3400 (140f) vs idle 3800 (136f)"), "{line}");
    }
}
