//! Always-on lightweight hitch log: one `INFO` line when a single frame takes
//! over 100 ms while the world is shown (at most one every 5 s, 200 per
//! session), assembled solely from counters already maintained without
//! `XIAOHU_HITCH_EXPLAIN`.
//!
//! Reading it: "frame heaps" counts every buffer heap a frame thread made, but
//! only those of the shared pools (`crate::heaps`) are timed, so "3 (0.0 ms)"
//! is possible, and heaps for textures are in neither figure. The line is the
//! first long frame in 5 s, not the longest.
//!
//! Cost design:
//! - Hot path (once per present, inside [`crate::loadwatch::presented`] under
//!   its existing `WATCH` mutex and reusing its `clock_us()` timestamp):
//!   zero new locks, zero new timing calls, zero allocations, and a fixed set
//!   of relaxed atomic loads of monotonic counters (skipped completely once the
//!   200-line session cap is reached). The per-frame texture-landing max atomic
//!   is cleared only on frames where `MIPS_MADE_LANDING` actually moved.
//! - Cold path (at most once per 5 s on a >100 ms world frame, after `WATCH` is
//!   dropped): reads `pipeline::waiting_now()`, `heaps::sampled_free_ram()`
//!   (1 s cached, lock-free), `cardmem::last_used_and_budget()` (2 relaxed
//!   loads, no DXGI call), and `stall::held_counts()` (lock-free scan of active
//!   wait slots, no `OpenThread`).

use std::fmt::Write as _;

use crate::stall::{DOING_COUNT, Doing};

/// Minimum present-to-present interval (strictly exceeded) to emit a line: 100 ms.
pub(crate) const THRESHOLD_US: u64 = 100_000;
/// Minimum spacing between emitted lines: 5 s.
pub(crate) const COOLDOWN_US: u64 = 5_000_000;
/// Maximum lines emitted in a session.
pub(crate) const MAX_LINES: u32 = 200;

/// Monotonic counters already maintained without `XIAOHU_HITCH_EXPLAIN`,
/// sampled once per present with pure relaxed atomic loads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Snap {
    pub(crate) heaps_made: u64,
    pub(crate) heaps_us: u64,
    pub(crate) pipelines_waited: u64,
    pub(crate) pipelines_blocked_us: u64,
    pub(crate) tex_landings: u64,
    pub(crate) card_waits: u64,
    pub(crate) card_wait_us: u64,
    pub(crate) evict_kept: u64,
    pub(crate) evict_pool: u64,
    pub(crate) evict_warm: u64,
    pub(crate) evict_upload: u64,
}

impl Snap {
    /// Reads all counters with relaxed atomic loads (no locks, no syscalls, no timing).
    pub(crate) fn now() -> Self {
        let (pipelines_waited, pipelines_blocked_us) = crate::pipeline::waited_so_far();
        let (card_waits, card_wait_us) = crate::host::card_waits_so_far();
        Self {
            heaps_made: crate::alloc_bg::fg_heap_grows_total(),
            heaps_us: crate::heaps::waited_creates_us_total(),
            pipelines_waited,
            pipelines_blocked_us,
            tex_landings: crate::mips::landings_so_far(),
            card_waits,
            card_wait_us,
            evict_kept: crate::cardmem::kept_dropped_so_far(),
            evict_pool: crate::poolheap::evicted_so_far(),
            evict_warm: crate::pager::warm_evicted_so_far(),
            evict_upload: crate::heaps::kept_released_so_far(),
        }
    }

    fn since(self, prev: Self, tex_landing_max_ns: u64) -> Delta {
        Delta {
            heaps_made: self.heaps_made.saturating_sub(prev.heaps_made),
            heaps_us: self.heaps_us.saturating_sub(prev.heaps_us),
            pipelines_waited: self.pipelines_waited.saturating_sub(prev.pipelines_waited),
            pipelines_blocked_us: self.pipelines_blocked_us.saturating_sub(prev.pipelines_blocked_us),
            tex_landings: self.tex_landings.saturating_sub(prev.tex_landings),
            tex_landing_max_ns,
            card_waits: self.card_waits.saturating_sub(prev.card_waits),
            card_wait_us: self.card_wait_us.saturating_sub(prev.card_wait_us),
            evict_kept: self.evict_kept.saturating_sub(prev.evict_kept),
            evict_pool: self.evict_pool.saturating_sub(prev.evict_pool),
            evict_warm: self.evict_warm.saturating_sub(prev.evict_warm),
            evict_upload: self.evict_upload.saturating_sub(prev.evict_upload),
        }
    }
}

/// Per-frame counter deltas over the single hitch interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Delta {
    pub(crate) heaps_made: u64,
    pub(crate) heaps_us: u64,
    pub(crate) pipelines_waited: u64,
    pub(crate) pipelines_blocked_us: u64,
    pub(crate) tex_landings: u64,
    pub(crate) tex_landing_max_ns: u64,
    pub(crate) card_waits: u64,
    pub(crate) card_wait_us: u64,
    pub(crate) evict_kept: u64,
    pub(crate) evict_pool: u64,
    pub(crate) evict_warm: u64,
    pub(crate) evict_upload: u64,
}

impl Delta {
    pub(crate) fn evictions_total(&self) -> u64 {
        self.evict_kept
            .saturating_add(self.evict_pool)
            .saturating_add(self.evict_warm)
            .saturating_add(self.evict_upload)
    }
}

/// Point-in-time figures sampled ONLY on the cold path (after `WATCH` is
/// released, at most once every 5 s on a >100 ms world frame).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Live {
    pub(crate) pipelines_queued: u64,
    pub(crate) free_ram_bytes: Option<u64>,
    pub(crate) card_used_budget: Option<(u64, u64)>,
    pub(crate) held_threads: [u32; DOING_COUNT],
    pub(crate) streaming_hold: bool,
}

impl Live {
    pub(crate) fn sample(streaming_hold: bool) -> Self {
        Self {
            pipelines_queued: crate::pipeline::waiting_now(),
            free_ram_bytes: crate::heaps::sampled_free_ram(),
            card_used_budget: crate::cardmem::last_used_and_budget(),
            held_threads: crate::stall::held_counts(),
            streaming_hold,
        }
    }
}

/// A single hitch frame approved by the rate/cap rule, ready for formatting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) frame: u64,
    pub(crate) took_us: u64,
    pub(crate) seq: u32,
    pub(crate) streaming_hold: bool,
    pub(crate) delta: Delta,
}

impl Report {
    /// Formats the single-line log message naming every counter and unit.
    pub(crate) fn text(&self, live: &Live) -> String {
        let d = &self.delta;
        let mut out = String::with_capacity(256);
        let _ = write!(
            out,
            "hitch: frame {} took {:.1} ms ({}/{MAX_LINES}); frame heaps {} ({:.1} ms); \
             pipelines waited {} ({:.1} ms blocked, {} queued); \
             tex landings {} (max {:.1} ms); card waits {} ({:.1} ms); ",
            self.frame,
            self.took_us as f64 / 1e3,
            self.seq,
            d.heaps_made,
            d.heaps_us as f64 / 1e3,
            d.pipelines_waited,
            d.pipelines_blocked_us as f64 / 1e3,
            live.pipelines_queued,
            d.tex_landings,
            d.tex_landing_max_ns as f64 / 1e6,
            d.card_waits,
            d.card_wait_us as f64 / 1e3,
        );

        let evictions = d.evictions_total();
        if evictions == 0 {
            out.push_str("evictions 0; ");
        } else {
            let _ = write!(out, "evictions {evictions} (");
            let mut first = true;
            for (name, n) in [
                ("kept", d.evict_kept),
                ("pool", d.evict_pool),
                ("warm", d.evict_warm),
                ("upload", d.evict_upload),
            ] {
                if n > 0 {
                    if !first {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "{name} {n}");
                    first = false;
                }
            }
            out.push_str("); ");
        }

        match live.free_ram_bytes {
            Some(bytes) => {
                let _ = write!(out, "free RAM {} MB; ", bytes >> 20);
            }
            None => out.push_str("free RAM ? MB; "),
        }

        match live.card_used_budget {
            Some((used, budget)) => {
                let used_mb = used >> 20;
                let budget_mb = budget >> 20;
                let over = if budget > 0 && used > budget { " (over)" } else { "" };
                let _ = write!(out, "card {used_mb}/{budget_mb} MB{over}; ");
            }
            None => out.push_str("card ?/? MB; "),
        }

        let held_total: u32 = live.held_threads.iter().copied().sum();
        let _ = write!(out, "threads held {held_total}");
        if held_total > 0 || live.streaming_hold {
            out.push_str(" (");
            let mut first = true;
            for (idx, &n) in live.held_threads.iter().enumerate() {
                if n > 0 {
                    if !first {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "{}={n}", Doing::from(idx as u32).short_name());
                    first = false;
                }
            }
            if live.streaming_hold {
                if !first {
                    out.push_str(", ");
                }
                out.push_str("streaming pause");
            }
            out.push(')');
        }
        out
    }
}

/// Per-session state embedded inside [`crate::loadwatch`]'s `Watch`.
pub(crate) struct HitchLight {
    prev: Option<Snap>,
    last_logged_us: Option<u64>,
    logged: u32,
}

impl HitchLight {
    pub(crate) const fn new() -> Self {
        Self {
            prev: None,
            last_logged_us: None,
            logged: 0,
        }
    }

    /// False once [`MAX_LINES`] have been logged in this session, letting the
    /// caller skip even the relaxed counter loads.
    #[inline]
    pub(crate) const fn active(&self) -> bool {
        self.logged < MAX_LINES
    }

    /// Advances the per-frame baseline and returns a [`Report`] iff:
    /// - this is not the first present (a baseline exists),
    /// - `world_shown` is true,
    /// - `took_us > THRESHOLD_US` (strictly over 100 ms),
    /// - at least [`COOLDOWN_US`] (5 s) has passed since the last logged line,
    /// - fewer than [`MAX_LINES`] (200) lines have been logged this session.
    ///
    /// `take_landing_max_ns` is invoked only when `snap.tex_landings` moved
    /// since the previous present, avoiding atomic writes on quiet frames.
    pub(crate) fn step(
        &mut self,
        frame: u64,
        now_us: u64,
        took_us: u64,
        world_shown: bool,
        streaming_hold: bool,
        snap: Snap,
        take_landing_max_ns: impl FnOnce() -> u64,
    ) -> Option<Report> {
        if !self.active() {
            return None;
        }
        let Some(prev) = self.prev.replace(snap) else {
            if snap.tex_landings > 0 {
                let _ = take_landing_max_ns();
            }
            return None;
        };
        let d_landings = snap.tex_landings.saturating_sub(prev.tex_landings);
        let tex_landing_max_ns = if d_landings > 0 { take_landing_max_ns() } else { 0 };
        if !world_shown || took_us <= THRESHOLD_US {
            return None;
        }
        if let Some(last) = self.last_logged_us
            && now_us.saturating_sub(last) < COOLDOWN_US
        {
            return None;
        }
        self.logged += 1;
        self.last_logged_us = Some(now_us);
        Some(Report {
            frame,
            took_us,
            seq: self.logged,
            streaming_hold,
            delta: snap.since(prev, tex_landing_max_ns),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000;
    const S: u64 = 1_000_000;

    #[test]
    fn rule_requires_baseline_world_shown_and_strictly_over_100_ms() {
        let mut h = HitchLight::new();
        // First present establishes baseline only; never logs even if > 100 ms.
        assert!(h.step(1, 500 * MS, 500 * MS, true, false, Snap::default(), || 0).is_none());
        // Exact 100 ms cutoff is excluded.
        assert!(h.step(2, 600 * MS, 100 * MS, true, false, Snap::default(), || 0).is_none());
        // Over 100 ms while world is NOT shown is excluded.
        assert!(h.step(3, 850 * MS, 250 * MS, false, false, Snap::default(), || 0).is_none());
        // 100.001 ms while world IS shown logs immediately.
        let r = h
            .step(4, 950 * MS + 1, 100 * MS + 1, true, false, Snap::default(), || 0)
            .expect("over 100 ms in world must log");
        assert_eq!((r.frame, r.took_us, r.seq), (4, 100 * MS + 1, 1));
    }

    #[test]
    fn rule_enforces_five_second_cooldown_and_keeps_single_frame_deltas() {
        let mut h = HitchLight::new();
        let mut s = Snap::default();
        assert!(h.step(1, 10 * S, 16 * MS, true, false, s, || 0).is_none());

        // First hitch at t = 10.2 s.
        s.heaps_made += 2;
        s.heaps_us += 140 * MS;
        let r1 = h
            .step(2, 10 * S + 200 * MS, 200 * MS, true, false, s, || 0)
            .expect("first hitch logs");
        assert_eq!(r1.seq, 1);
        assert_eq!((r1.delta.heaps_made, r1.delta.heaps_us), (2, 140 * MS));

        // 4.999999 s later: still within 5 s cooldown -> suppressed, but baseline advances!
        s.heaps_made += 10;
        s.heaps_us += 500 * MS;
        s.tex_landings += 3;
        let mut cleared_during_cooldown = false;
        let suppressed = h.step(
            3,
            15 * S + 200 * MS - 1,
            250 * MS,
            true,
            false,
            s,
            || {
                cleared_during_cooldown = true;
                99_000_000
            },
        );
        assert!(suppressed.is_none(), "within 5 s cooldown must be suppressed");
        assert!(cleared_during_cooldown, "landing max must still be cleared on frames with landings");

        // Exactly 5.0 s after r1: logs ONLY this single frame's deltas (not the suppressed frame's).
        s.heaps_made += 1;
        s.heaps_us += 55 * MS;
        s.card_waits += 2;
        s.card_wait_us += 80 * MS;
        let mut called_without_landings = false;
        let r2 = h
            .step(
                4,
                15 * S + 200 * MS,
                180 * MS,
                true,
                false,
                s,
                || {
                    called_without_landings = true;
                    123
                },
            )
            .expect("at exactly 5 s cooldown must allow next line");
        assert!(!called_without_landings, "must not touch landing max atomic when no landings occurred");
        assert_eq!(r2.seq, 2);
        assert_eq!((r2.delta.heaps_made, r2.delta.heaps_us), (1, 55 * MS));
        assert_eq!((r2.delta.card_waits, r2.delta.card_wait_us), (2, 80 * MS));
        assert_eq!((r2.delta.tex_landings, r2.delta.tex_landing_max_ns), (0, 0));
    }

    #[test]
    fn rule_stops_permanently_at_200_lines_per_session() {
        let mut h = HitchLight::new();
        let mut t = 1 * S;
        assert!(h.step(1, t, 16 * MS, true, false, Snap::default(), || 0).is_none());

        for i in 1..=MAX_LINES {
            t += 6 * S;
            let r = h
                .step(u64::from(i) + 1, t, 150 * MS, true, false, Snap::default(), || 0)
                .expect("hitch under cap must log");
            assert_eq!(r.seq, i);
        }
        assert!(!h.active(), "inactive after 200 lines");

        t += 60 * S;
        let mut landing_called = false;
        let extra = h.step(
            999,
            t,
            500 * MS,
            true,
            false,
            Snap { tex_landings: 5, ..Snap::default() },
            || {
                landing_called = true;
                1
            },
        );
        assert!(extra.is_none(), "201st hitch must not log");
        assert!(!landing_called, "past session cap must do no work");
    }

    #[test]
    fn text_formats_all_eight_fields_on_one_line() {
        let report = Report {
            frame: 12_345,
            took_us: 214_600,
            seq: 7,
            streaming_hold: true,
            delta: Delta {
                heaps_made: 3,
                heaps_us: 182_400,
                pipelines_waited: 1,
                pipelines_blocked_us: 14_200,
                tex_landings: 4,
                tex_landing_max_ns: 8_500_000,
                card_waits: 2,
                card_wait_us: 11_300,
                evict_kept: 3,
                evict_pool: 1,
                evict_warm: 2,
                evict_upload: 4,
            },
        };
        let mut held = [0u32; DOING_COUNT];
        held[Doing::LineWait as usize] = 1;
        held[Doing::PipelineWait as usize] = 2;
        let live = Live {
            pipelines_queued: 5,
            free_ram_bytes: Some(1_480 << 20),
            card_used_budget: Some((12_753 << 20, 11_352 << 20)),
            held_threads: held,
            streaming_hold: true,
        };
        let line = report.text(&live);
        assert!(!line.contains('\n'), "must be a single line: {line:?}");
        for part in [
            "hitch: frame 12345 took 214.6 ms (7/200)",
            "frame heaps 3 (182.4 ms)",
            "pipelines waited 1 (14.2 ms blocked, 5 queued)",
            "tex landings 4 (max 8.5 ms)",
            "card waits 2 (11.3 ms)",
            "evictions 10 (kept 3, pool 1, warm 2, upload 4)",
            "free RAM 1480 MB",
            "card 12753/11352 MB (over)",
            "threads held 3 (LineWait=1, PipelineWait=2, streaming pause)",
        ] {
            assert!(line.contains(part), "missing {part:?} in {line:?}");
        }
    }

    #[test]
    fn text_handles_zeros_under_budget_and_unknown_memory() {
        let report = Report {
            frame: 42,
            took_us: 105_000,
            seq: 1,
            streaming_hold: false,
            delta: Delta::default(),
        };
        let live = Live {
            pipelines_queued: 0,
            free_ram_bytes: None,
            card_used_budget: None,
            held_threads: [0; DOING_COUNT],
            streaming_hold: false,
        };
        let line = report.text(&live);
        assert!(!line.contains('\n'));
        for part in [
            "hitch: frame 42 took 105.0 ms (1/200)",
            "frame heaps 0 (0.0 ms)",
            "pipelines waited 0 (0.0 ms blocked, 0 queued)",
            "tex landings 0 (max 0.0 ms)",
            "card waits 0 (0.0 ms)",
            "evictions 0;",
            "free RAM ? MB;",
            "card ?/? MB;",
            "threads held 0",
        ] {
            assert!(line.contains(part), "missing {part:?} in {line:?}");
        }
        assert!(!line.contains("(over)"));
        assert!(!line.contains("streaming pause"));

        let under = Live {
            card_used_budget: Some((8_420 << 20, 15_419 << 20)),
            streaming_hold: true,
            ..live
        };
        let line2 = report.text(&under);
        assert!(line2.contains("card 8420/15419 MB;"), "{line2}");
        assert!(!line2.contains("(over)"), "{line2}");
        assert!(line2.contains("threads held 0 (streaming pause)"), "{line2}");
    }
}
