//! Optional native pre-input pacing. Learn when an unmodified tick starts
//! relative to the previous picture's completion. Move that phase forward
//! a little, never subtract a fixed amount from every frame interval.
use super::*;
use crate::host::{instant_for_us, now_us};

#[inline]
pub(crate) fn enabled() -> bool {
    crate::perf_flags::reflex_feed()
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Plan {
    native: u64,
    #[cfg(test)]
    due: u64,
    deadline: Instant,
    generation: u64,
    serial: u64,
}

const BASE_COOLDOWN_US: u64 = 2_000_000;
const MAX_BACKOFF_SHIFT: u32 = 4; // 2 s -> 4 s -> 8 s -> 16 s -> 32 s
const STABLE_TICKS: u64 = 240;

#[derive(Default)]
struct Controller {
    period: u64,
    landed: u64,
    at: u64,
    wake: u64,
    slept: u64,
    samples: u64,
    lead: u64,
    trim: u64,
    meter_at: u64,
    idle: u64,
    retry: u64,
    serial: u64,
    active_ticks: u64,
    exits: u32,
}

impl Controller {
    fn reset_with(&mut self, now: u64, penalize: bool) -> bool {
        let exited = self.trim != 0;
        if exited {
            let cooldown = if penalize {
                self.exits = self.exits.saturating_add(1);
                let shift = self.exits.saturating_sub(1).min(MAX_BACKOFF_SHIFT);
                BASE_COOLDOWN_US << shift
            } else {
                BASE_COOLDOWN_US
            };
            self.retry = now.saturating_add(cooldown);
        }
        self.samples = 0;
        self.trim = 0;
        self.lead = 0;
        self.active_ticks = 0;
        self.serial = self.serial.wrapping_add(1);
        exited
    }

    fn reset(&mut self, now: u64) -> bool {
        self.reset_with(now, true)
    }

    fn land(&mut self, frame: u64, now: u64) -> bool {
        let mut exited = false;
        let dt = now.saturating_sub(self.at);
        if frame != self.landed + 1 || !(10_000..=36_000).contains(&dt) {
            exited = self.reset(now);
            self.period = 0;
        } else if self.period == 0 {
            self.period = dt;
        } else {
            self.period = (7 * self.period + dt) / 8;
        }
        self.at = now;
        self.landed = frame;
        exited
    }

    fn update(&mut self, now: u64, idle: u64, valid: bool) -> bool {
        self.meter_at = now;
        self.idle = idle;
        if !valid || idle > 3_500 {
            let exited = self.reset(now);
            self.meter_at = 0;
            return exited;
        } else if self.trim != 0 {
            // One adjustment per second. Keep a little idle rather than
            // integrating into a backlog when the queue stays full.
            if idle > 500 {
                self.trim = (self.trim + 250).min(2_000);
            } else if idle < 100 {
                self.trim = self.trim.saturating_sub(250).max(250);
            }
        }
        false
    }

    fn plan(&mut self, now: u64, last: u64, allowed: bool) -> Option<Plan> {
        let p = self.period;
        let lag = last.saturating_sub(self.landed);
        if !allowed {
            self.reset_with(now, false);
            return None;
        }
        if now < self.retry || self.meter_at == 0 || now.saturating_sub(self.meter_at) > 1_600_000
            || !(14_000..=30_000).contains(&p) || !(1..=2).contains(&lag)
            || now.saturating_sub(self.at) > p + 4_000 || self.slept < 3_000
            || !(1_000..=24_000).contains(&now.saturating_sub(self.wake))
        {
            self.reset(now);
            return None;
        }
        // At entry the last tick has already run. Project the end of the
        // picture before it and compare that to its actual simulation start.
        let end = self.at + (lag - 1) * p;
        let lead = end.saturating_sub(self.wake);
        if self.samples < 32 {
            if self.idle < 400 || lead == 0 || lead > 32_000 {
                self.reset_with(now, false);
                return None;
            }
            self.lead += lead;
            self.samples += 1;
            if self.samples == 32 {
                self.lead /= 32;
                self.trim = 1_000;
            }
            return None;
        }
        let native = (end + p).saturating_sub(self.lead);
        let next = self.wake + p;
        // Quarter-error correction, with a 0.5 ms slew limit. Drop out
        // instead of catching up or queuing an extra picture on a bad forecast.
        let error = native as i64 - next as i64 - self.trim as i64;
        let due = next.saturating_add_signed((error / 4).clamp(-500, 500))
            .max(native.saturating_sub(2_000));
        if error.unsigned_abs() > 4_000
            || !(3_000..=16_000).contains(&due.saturating_sub(now))
        {
            self.reset(now);
            return None;
        }
        self.active_ticks += 1;
        if self.active_ticks >= STABLE_TICKS {
            self.exits = 0;
        }
        Some(Plan {
            native,
            #[cfg(test)]
            due,
            deadline: instant_for_us(due),
            generation: 0,
            serial: self.serial,
        })
    }
}

const MAX_FLIGHTS: usize = 8;

#[derive(Clone, Copy, Debug)]
struct Flight {
    flown: u64,
    frame: u64,
    generation: u64,
    epoch: u64,
}

#[derive(Default)]
struct Window {
    controlled: u64,
    trimmed: u64,
    idle: u64,
    frames: u64,
    exits: u64,
}

#[derive(Default)]
struct Feed {
    control: Controller,
    generation: u64,
    epoch: u64,
    last_finished: u64,
    flights: VecDeque<Flight>,
    window: Window,
}

impl Feed {
    fn sync_generation(&mut self, generation: u64) {
        if generation != self.generation {
            let next_serial = self.control.serial.wrapping_add(1);
            self.control = Controller { serial: next_serial, ..Controller::default() };
            self.generation = generation;
            self.epoch = self.epoch.wrapping_add(1);
            self.flights.clear();
        }
    }

    fn on_sent(&mut self, flown: u64, frame: u64, air: u64, now: u64) {
        if air != 0 || frame == 0 {
            if self.control.reset(now) {
                self.window.exits += 1;
            }
            if frame == 0 {
                self.control.period = 0;
                self.epoch = self.epoch.wrapping_add(1);
                self.flights.clear();
                return;
            }
        }
        if flown == 0 {
            return;
        }
        if flown <= self.last_finished {
            if self.control.land(frame, now) {
                self.window.exits += 1;
            }
            return;
        }
        if self.flights.len() >= MAX_FLIGHTS {
            self.flights.pop_front();
        }
        self.flights.push_back(Flight {
            flown,
            frame,
            generation: self.generation,
            epoch: self.epoch,
        });
    }

    fn on_landed(&mut self, last_finished: u64, now: u64) {
        self.last_finished = self.last_finished.max(last_finished);
        while self.flights.front().is_some_and(|f| f.flown <= self.last_finished) {
            let Some(f) = self.flights.pop_front() else { break };
            if f.frame != 0 && f.generation == self.generation && f.epoch == self.epoch
                && self.control.land(f.frame, now)
            {
                self.window.exits += 1;
            }
        }
    }

    fn should_wait(
        &self,
        plan: Plan,
        paused_live: bool,
        refused: bool,
        generation: u64,
        allowed: bool,
    ) -> bool {
        paused_live
            && !refused
            && plan.generation != 0
            && plan.generation == self.generation
            && plan.generation == generation
            && plan.serial == self.control.serial
            && allowed
    }
}

fn state() -> MutexGuard<'static, Feed> {
    static STATE: LazyLock<Mutex<Feed>> = LazyLock::new(Default::default);
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn sent(flown: u64, frame: &Presentation<'_>, air: u64) {
    let mut s = state();
    s.on_sent(flown, frame.frame, air, now_us());
}

pub(crate) fn landed(last_finished: u64) {
    let mut s = state();
    s.on_landed(last_finished, now_us());
}

pub(crate) fn meter(busy: Option<f64>, ms: f64, draws: f64, frames: f64) {
    let mut s = state();
    let idle = (ms * (100.0 - busy.unwrap_or(100.0)) * 10.0).round() as u64;
    let valid = busy.is_some() && draws >= 2_000.0 && (14.0..=30.0).contains(&ms);
    if s.control.update(now_us(), idle, valid) {
        s.window.exits += 1;
    }
    s.window.frames += frames as u64;
    s.window.idle += idle * frames as u64;
}

pub(super) fn external_hold() -> bool {
    crate::frame::fps_cap_interval().is_some()
        || crate::frame::active_cap_interval().is_some()
        || crate::frame::adaptive_holding()
        || crate::perf_flags::vsync_divisor_hold()
        || crate::overlay::middle_shown()
        || crate::minimised::slowed()
}

fn allowed_for(stamp: ModeStamp) -> bool {
    let (wanted, interval) = wanted_effective();
    stamp.active
        && !cpu_pause_held(wanted, interval)
        && PAUSE_SYNC.refused_gen.load(Relaxed) != stamp.generation
        && !external_hold()
}

// Reuse the existing generation-checked mode transition, exclusive with
// Sleep and Present. Never hold our sample lock across a driver or frame call.
pub(super) fn prepare() -> Option<Plan> {
    let Ok(api) = API.get()? else { return None };
    if api.streamline {
        return None;
    }
    let stamp = current_mode_stamp();
    let allowed = allowed_for(stamp);
    let mut s = state();
    s.sync_generation(stamp.generation);
    let was_active = s.control.trim != 0;
    let plan = s.control.plan(now_us(), stamp.last_issued, allowed).map(|mut p| {
        p.generation = stamp.generation;
        p
    });
    if was_active && plan.is_none() {
        s.window.exits += 1;
    }
    PAUSE_SYNC.generation.store(if plan.is_some() { stamp.generation } else { 0 }, Relaxed);
    plan
}

pub(super) fn finish(plan: Option<Plan>, before: Instant, refused: bool) {
    // Always give the driver its one call, even with low latency disabled.
    // Recheck plan generation/serial and current eligibility before waiting
    // so a reset, discontinuity, or newly enabled cap/FG cancels a stale plan.
    let active = plan.filter(|&p| {
        let paused_live = PAUSE_SYNC.paused_live.load(Relaxed);
        if !paused_live || refused {
            return false;
        }
        let stamp = current_mode_stamp();
        let allowed = allowed_for(stamp);
        let mut s = state();
        let ok = s.should_wait(p, paused_live, refused, stamp.generation, allowed);
        if !ok && !allowed {
            if s.control.reset_with(now_us(), false) {
                s.window.exits += 1;
            }
            let _ = PAUSE_SYNC.generation.compare_exchange(p.generation, 0, Relaxed, Relaxed);
        }
        ok
    });
    if let Some(p) = active {
        crate::frame::wait_for_cap_target(p.deadline);
    }
    let wake = now_us();
    let mut s = state();
    s.control.wake = wake;
    s.control.slept = if refused { 0 } else { before.elapsed().as_micros() as u64 };
    if let Some(p) = active {
        s.window.controlled += 1;
        s.window.trimmed += p.native.saturating_sub(wake);
    }
}

pub(super) fn line(slept: u64, sleeps: u64) {
    let (w, backoff_exits) = {
        let mut s = state();
        (std::mem::take(&mut s.window), s.control.exits)
    };
    let paused_live = PAUSE_SYNC.paused_live.load(Relaxed);
    let restore_pending = PAUSE_SYNC.restore_pending.load(Relaxed);
    let deferred = PAUSE_SYNC.deferred.swap(0, Relaxed);
    let resume_failed = PAUSE_SYNC.resume_failed.swap(0, Relaxed);
    let mode_refused = PAUSE_SYNC.refused_gen.load(Relaxed) != 0;
    tracing::info!(
        "Reflex feed: idle_ms={:.3} sleep_ms={:.3} trimmed_est_ms={:.3} controlled={}/{} exits={} backoff={} paused_live={} restore_pending={} deferred={} resume_failed={} mode_refused={}",
        w.idle as f64 / w.frames.max(1) as f64 / 1000.0,
        slept as f64 / sleeps.max(1) as f64 / 1000.0,
        w.trimmed as f64 / w.controlled.max(1) as f64 / 1000.0, w.controlled, sleeps,
        w.exits, backoff_exits, paused_live, restore_pending, deferred, resume_failed, mode_refused,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steady() -> Controller {
        Controller { period: 22_000, at: 100_000, landed: 10, wake: 106_000, slept: 12_000,
            idle: 1_600, meter_at: 100_000, ..Controller::default() }
    }

    #[test]
    fn learns_then_locks_to_completion_without_accumulating_advances() {
        let mut c = steady();
        for i in 0..128 {
            let plan = c.plan(c.wake + 10_000, c.landed + 2, true);
            if i < 32 {
                assert!(plan.is_none());
                c.wake += c.period;
            } else {
                let p = plan.unwrap();
                assert!((0..=1_000).contains(&(p.native - p.due)));
                assert!(p.due >= c.wake + 21_500);
                c.wake = p.due;
            }
            c.land(c.landed + 1, c.at + 22_000);
            c.meter_at = c.at;
        }
        assert!((5_000..=5_003).contains(&(c.wake - c.at)));
    }

    #[test]
    fn follows_a_faster_card_without_a_free_running_tick_clock() {
        let mut c = steady();
        (c.samples, c.lead, c.trim) = (32, 16_000, 1_000);
        let mut previous_end = 122_000u64;
        for _ in 0..256 {
            let plan = c.plan(c.wake + 10_000, c.landed + 2, true).unwrap();
            assert!(plan.due + 2_000 >= plan.native);
            // 20.4 ms of work, ready 17.6 ms after the simulation starts.
            let end = previous_end.max(c.wake + 17_600) + 20_400;
            c.land(c.landed + 1, previous_end);
            c.meter_at = c.at;
            c.wake = plan.due;
            previous_end = end;
        }
        assert!((20_990..=21_010).contains(&c.period));
        assert!(c.plan(c.wake + 10_000, c.landed + 3, true).is_none());
        assert_eq!(c.trim, 0);
    }

    #[test]
    fn trims_slowly_holds_dead_band_and_resets_for_caps_or_stalls() {
        let mut c = steady();
        c.trim = 1_000;
        for _ in 0..16 { c.update(c.at, 1_600, true); }
        assert_eq!(c.trim, 2_000);
        c.update(c.at, 300, true);
        assert_eq!(c.trim, 2_000);
        c.update(c.at, 0, true);
        assert_eq!(c.trim, 1_750);
        assert!(c.plan(c.wake + 10_000, 12, false).is_none());
        assert_eq!(c.trim, 0);
        assert!(c.retry > c.at);
        let mut c = steady();
        c.slept = 500;
        assert!(c.plan(c.wake + 10_000, 12, true).is_none());
        assert_eq!(c.samples, 0);
        c.land(12, c.at + 44_000);
        assert_eq!(c.period, 0);
    }

    #[test]
    fn stale_plan_does_not_wait_after_reset_or_discontinuity() {
        let make_ready = || {
            let mut f = Feed::default();
            f.sync_generation(4);
            f.control = steady();
            f.control.samples = 32;
            f.control.lead = 16_000;
            f.control.trim = 1_000;
            let mut plan = f.control.plan(f.control.wake + 10_000, f.control.landed + 2, true).unwrap();
            plan.generation = f.generation;
            (f, plan)
        };

        // Untouched plan is valid to wait on.
        let (f, plan) = make_ready();
        assert!(f.should_wait(plan, true, false, 4, true));
        // Eligibility lost before wait (e.g. menu/cap/FG toggled after prepare).
        assert!(!f.should_wait(plan, true, false, 4, false));

        // Backlog reset (air != 0) bumps serial and invalidates waiting plan.
        let (mut f, plan) = make_ready();
        f.on_sent(50, 12, 1, 118_000);
        assert!(!f.should_wait(plan, true, false, 4, true));

        // Repeat with frame ID 0 invalidates waiting plan and clears period.
        let (mut f, plan) = make_ready();
        f.on_sent(51, 0, 0, 118_000);
        assert!(!f.should_wait(plan, true, false, 4, true));
        assert_eq!(f.control.period, 0);

        // Invalid meter sample invalidates waiting plan.
        let (mut f, plan) = make_ready();
        f.control.update(118_000, 1_600, false);
        assert!(!f.should_wait(plan, true, false, 4, true));

        // Mode generation change invalidates waiting plan.
        let (mut f, plan) = make_ready();
        f.sync_generation(5);
        assert!(!f.should_wait(plan, true, false, 5, true));
    }

    #[test]
    fn flights_land_independent_of_present_and_reject_stale_epochs() {
        let mut f = Feed::default();
        f.sync_generation(2);

        // Submission 100 lands directly via FINISHED before any Present return.
        f.on_sent(100, 10, 0, 100_000);
        f.on_landed(100, 112_000);
        assert_eq!(f.control.landed, 10);
        assert_eq!(f.control.at, 112_000);

        // Submission 101 completes on the GPU before on_sent takes the lock.
        f.on_landed(101, 134_000);
        f.on_sent(101, 11, 0, 134_000);
        assert_eq!(f.control.landed, 11);
        assert_eq!(f.control.period, 22_000);

        // Two overlapping submissions do not overwrite each other.
        f.on_sent(102, 12, 0, 145_000);
        f.on_sent(103, 13, 1, 155_000);
        f.on_landed(102, 156_000);
        assert_eq!(f.control.landed, 12);
        f.on_landed(103, 178_000);
        assert_eq!(f.control.landed, 13);

        // Stale flight from a previous mode generation is dropped on arrival.
        f.on_sent(104, 14, 0, 190_000);
        f.sync_generation(3);
        f.on_landed(104, 200_000);
        assert_eq!(f.control.landed, 0);
    }

    #[test]
    fn plan_keeps_absolute_monotonic_deadline_across_preemption() {
        let now = now_us() + 100_000;
        let mut c = Controller {
            period: 22_000,
            at: now - 16_000,
            landed: 10,
            wake: now - 10_000,
            slept: 12_000,
            samples: 32,
            lead: 16_000,
            trim: 1_000,
            meter_at: now - 16_000,
            idle: 1_600,
            ..Controller::default()
        };
        let plan = c.plan(now, 12, true).expect("valid plan");
        assert_eq!(plan.deadline, instant_for_us(plan.due));
        // Simulate a preemption between prepare() and wait_for_cap_target():
        // the stored absolute deadline stays fixed and remaining time shrinks.
        let rem_before = plan.deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(5));
        let rem_after = plan.deadline.saturating_duration_since(Instant::now());
        assert!(rem_after < rem_before);
        // Past deadline returns immediately without re-adding a stale remainder.
        let past = instant_for_us(now_us().saturating_sub(1_000));
        let wake = crate::frame::wait_for_cap_target(past);
        assert!(wake >= past);
    }

    #[test]
    fn forecast_exits_count_and_back_off_then_clear_after_stable_stretch() {
        let mut c = steady();
        let expected_cooldowns = [2_000_000u64, 4_000_000, 8_000_000, 16_000_000, 32_000_000, 32_000_000];
        let mut now = 1_000_000u64;
        for (idx, &expected) in expected_cooldowns.iter().enumerate() {
            c.samples = 32;
            c.lead = 16_000;
            c.trim = 1_000;
            c.at = now.saturating_sub(12_000);
            c.meter_at = c.at;
            // Shift wake far enough from projected native to fail forecast check.
            c.wake = now.saturating_sub(4_000);
            assert!(c.plan(now, c.landed + 2, true).is_none());
            assert_eq!(c.exits, (idx + 1) as u32);
            assert_eq!(c.retry - now, expected);
            now = c.retry;
        }

        // External hold (allowed=false) does not escalate oscillation backoff.
        c.samples = 32;
        c.lead = 16_000;
        c.trim = 1_000;
        c.at = now.saturating_sub(16_000);
        c.meter_at = c.at;
        c.wake = now.saturating_sub(10_000);
        let prev_exits = c.exits;
        assert!(c.plan(now, c.landed + 2, false).is_none());
        assert_eq!(c.exits, prev_exits);
        assert_eq!(c.retry - now, BASE_COOLDOWN_US);

        // A sustained stable stretch resets backoff back to base cooldown.
        c.retry = 0;
        c.at = 100_000;
        c.meter_at = 100_000;
        c.landed = 10;
        c.wake = 106_000;
        c.slept = 12_000;
        c.period = 22_000;
        c.samples = 32;
        c.lead = 16_000;
        c.trim = 1_000;
        for _ in 0..STABLE_TICKS {
            let plan = c.plan(c.wake + 10_000, c.landed + 2, true).expect("stable plan");
            c.wake = plan.due;
            c.land(c.landed + 1, c.at + 22_000);
            c.meter_at = c.at;
        }
        assert_eq!(c.exits, 0);
        let fail_at = c.wake + 4_000;
        c.at = fail_at - 12_000;
        c.meter_at = c.at;
        assert!(c.plan(fail_at, c.landed + 2, true).is_none());
        assert_eq!(c.exits, 1);
        assert_eq!(c.retry - fail_at, BASE_COOLDOWN_US);
    }

    #[test]
    fn reflex_feed_switch_defaults_off_and_resolves_once() {
        assert!(!enabled());
        assert!(!crate::perf_flags::resolve_reflex_feed(None, None, false));
        assert!(crate::perf_flags::resolve_reflex_feed(Some("1"), None, false));
        assert!(crate::perf_flags::resolve_reflex_feed(None, Some("1"), false));
        assert!(!crate::perf_flags::resolve_reflex_feed(Some("0"), Some("1"), false));
        assert!(!crate::perf_flags::resolve_reflex_feed(Some("1"), None, true));
    }

    #[test]
    fn trimmed_target_tolerates_normal_gpu_jitter_and_learns_at_half_ms_idle() {
        // 0.3 ms idle stays below the learning gate; 0.5 ms idle learns and engages.
        let mut quiet = steady();
        quiet.idle = 300;
        assert!(quiet.plan(quiet.wake + 10_000, quiet.landed + 2, true).is_none());
        assert_eq!(quiet.samples, 0);

        let mut c = steady();
        c.idle = 500;
        for _ in 0..32 {
            assert!(c.plan(c.wake + 10_000, c.landed + 2, true).is_none());
            c.wake += c.period;
            c.land(c.landed + 1, c.at + 22_000);
            c.meter_at = c.at;
        }
        assert_eq!(c.trim, 1_000);
        assert!(c.plan(c.wake + 10_000, c.landed + 2, true).is_some());

        // With 1.5 ms trim active, +3.0 ms late GPU jitter puts native 4.5 ms
        // past next, but only 3.0 ms past the trimmed target: stay engaged.
        let mut jitter = steady();
        (jitter.samples, jitter.lead, jitter.trim) = (32, 16_000, 1_500);
        jitter.wake = 104_500; // already 1.5 ms ahead of native (106_000)
        jitter.at += 3_000;    // +3.0 ms late landing -> native=131_000, next=126_500
        jitter.meter_at = jitter.at;
        assert!(jitter.plan(jitter.wake + 12_000, jitter.landed + 2, true).is_some());

        // A genuine +4.5 ms error beyond the trimmed target still resets.
        jitter.at += 1_500;    // total +4.5 ms late -> error = +4_500 > 4_000
        jitter.meter_at = jitter.at;
        assert!(jitter.plan(jitter.wake + 12_000, jitter.landed + 2, true).is_none());
        assert_eq!(jitter.trim, 0);
    }
}
