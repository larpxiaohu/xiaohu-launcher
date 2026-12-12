//! Times the first successful sample claim. A racing reader can see the value before the sample opens.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off(&ON, "XIAOHU_DIAG_FENCE", "relay fence consumer timing")
}

pub(crate) fn clock_ns() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[derive(Default)]
pub(super) struct Publication {
    // Writers serialize under Fence::waiters. Odd means a claim is available.
    generation: AtomicU64,
    start_ns: AtomicU64,
    expected: AtomicU64,
}

impl Publication {
    pub(super) fn publish(&self, slot: &AtomicU64, value: u64, observed: Option<u64>) {
        self.publish_ordered(slot, value, observed, Ordering::Release);
    }

    pub(super) fn publish_ordered(
        &self,
        slot: &AtomicU64,
        value: u64,
        observed: Option<u64>,
        order: Ordering,
    ) {
        let next = (self.generation.load(Ordering::Relaxed) & !1).wrapping_add(2);
        self.generation.store(next, Ordering::Release);
        slot.store(value, order);
        if let Some(observed) = observed {
            self.start_ns.store(observed, Ordering::Relaxed);
            self.expected.store(value, Ordering::Relaxed);
            self.generation.store(next | 1, Ordering::Release);
            PUBLISHED.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn observe(
        &self,
        slot: &AtomicU64,
        target: u64,
        kind: &'static str,
        fence: usize,
    ) -> u64 {
        let generation = self.generation.load(Ordering::Acquire);
        let value = slot.load(Ordering::Acquire);
        if generation & 1 != 0 && value >= target && self.expected.load(Ordering::Relaxed) == value
        {
            let start = self.start_ns.load(Ordering::Relaxed);
            let us = clock_ns().saturating_sub(start) / 1000;
            if self
                .generation
                .compare_exchange(
                    generation,
                    generation & !1,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                if let Ok(mut window) = WINDOW.try_lock() {
                    if window.count == 0 || us > window.max_us {
                        window.max_us = us;
                        window.kind = kind;
                        window.fence = fence;
                        window.value = value;
                    }
                    window.count += 1;
                    window.total_us += us;
                } else {
                    DROPPED.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        value
    }
}

#[derive(Default)]
struct Window {
    count: u64,
    total_us: u64,
    max_us: u64,
    kind: &'static str,
    fence: usize,
    value: u64,
}

static WINDOW: Mutex<Window> = Mutex::new(Window {
    count: 0,
    total_us: 0,
    max_us: 0,
    kind: "",
    fence: 0,
    value: 0,
});
static PUBLISHED: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static LAST: AtomicU64 = AtomicU64::new(0);

pub(crate) fn report() {
    if !enabled() {
        return;
    }
    let now = clock_ns();
    let last = LAST.load(Ordering::Relaxed);
    if now.saturating_sub(last) < 1_000_000_000 {
        return;
    }
    let Ok(mut guard) = WINDOW.try_lock() else {
        return;
    };
    if LAST
        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let stats = std::mem::take(&mut *guard);
    let published = PUBLISHED.swap(0, Ordering::Relaxed);
    let dropped = DROPPED.swap(0, Ordering::Relaxed);
    drop(guard);
    tracing::info!(
        published,
        dropped,
        samples = stats.count,
        mean_us = stats.total_us.checked_div(stats.count).unwrap_or(0),
        max_us = stats.max_us,
        max_kind = stats.kind,
        max_fence = stats.fence,
        max_value = stats.value,
        "relay completed-fence query to first successful title consumer sample claim"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_once_per_relay_publication() {
        let p = Publication::default();
        let slot = AtomicU64::new(0);
        p.publish(&slot, 7, Some(clock_ns()));
        p.observe(&slot, 8, "queue_wait", 0);
        assert_eq!(p.generation.load(Ordering::Relaxed) & 1, 1);
        assert_eq!(p.observe(&slot, 7, "poll", 0), 7);
        assert_eq!(p.generation.load(Ordering::Relaxed) & 1, 0);
        p.publish(&slot, 7, Some(clock_ns()));
        assert_eq!(p.generation.load(Ordering::Relaxed) & 1, 1);
        assert_eq!(p.observe(&slot, 7, "event_request", 0), 7);
        assert_eq!(p.generation.load(Ordering::Relaxed) & 1, 0);
        p.publish(&slot, 2, None);
        assert_eq!(p.observe(&slot, 0, "poll", 0), 2);
        assert_eq!(p.generation.load(Ordering::Relaxed) & 1, 0);
    }
}
