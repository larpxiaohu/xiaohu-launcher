//! Lock-free latency histogram and summary statistics (count, exact mean,
//! log-linear p99, exact max) for low-overhead telemetry across worker and
//! recording threads.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Number of linear sub-buckets per power-of-two octave (`2^4 = 16`, <= 6.25%
/// relative quantization width).
const SUB_BITS: u32 = 4;
const SUB_COUNT: usize = 1 << SUB_BITS;
/// 26 octaves in 0.1 us (100 ns) units covers `0.0 us .. ~53.68 s`.
const OCTAVES: usize = 26;
const BUCKETS: usize = OCTAVES * SUB_COUNT;

/// Lock-free latency statistics accumulator.
pub(crate) struct LatencyStats {
    count: AtomicU64,
    sum_ns: AtomicU64,
    max_ns: AtomicU64,
    buckets: [AtomicU64; BUCKETS],
}

/// Point-in-time snapshot of [`LatencyStats`] in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct LatencySummary {
    pub(crate) count: u64,
    pub(crate) mean_us: f64,
    pub(crate) p99_us: f64,
    pub(crate) max_us: f64,
}

impl LatencyStats {
    pub(crate) const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            sum_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
            buckets: [const { AtomicU64::new(0) }; BUCKETS],
        }
    }

    #[inline]
    pub(crate) fn record_ns(&self, ns: u64) {
        self.count.fetch_add(1, Relaxed);
        self.sum_ns.fetch_add(ns, Relaxed);
        self.max_ns.fetch_max(ns, Relaxed);
        let idx = bucket_for_tenths_us(ns / 100);
        self.buckets[idx].fetch_add(1, Relaxed);
    }

    pub(crate) fn count(&self) -> u64 {
        self.count.load(Relaxed)
    }

    /// All the time recorded so far, in nanoseconds.
    pub(crate) fn sum_ns(&self) -> u64 {
        self.sum_ns.load(Relaxed)
    }

    pub(crate) fn snapshot(&self) -> LatencySummary {
        let count = self.count.load(Relaxed);
        if count == 0 {
            return LatencySummary::default();
        }
        let sum_ns = self.sum_ns.load(Relaxed);
        let max_ns = self.max_ns.load(Relaxed);
        let max_us = max_ns as f64 / 1_000.0;
        let mean_us = (sum_ns as f64 / count as f64) / 1_000.0;
        let mut counts = [0u64; BUCKETS];
        let mut total = 0u64;
        for (dst, src) in counts.iter_mut().zip(self.buckets.iter()) {
            let v = src.load(Relaxed);
            *dst = v;
            total = total.saturating_add(v);
        }
        let p99_us = if total == 0 {
            0.0
        } else {
            percentile_us(&counts, total, 99).min(max_us)
        };
        LatencySummary {
            count,
            mean_us,
            p99_us,
            max_us,
        }
    }
}

/// Maps a duration in tenths of a microsecond (`100 ns` ticks) to a bucket index
/// in `0..BUCKETS`.
pub(crate) fn bucket_for_tenths_us(v: u64) -> usize {
    if v < SUB_COUNT as u64 {
        return v as usize;
    }
    let msb = 63 - v.leading_zeros();
    let shift = msb - SUB_BITS;
    let octave = shift as usize + 1;
    if octave >= OCTAVES {
        return BUCKETS - 1;
    }
    let sub = ((v >> shift) as usize) & (SUB_COUNT - 1);
    octave * SUB_COUNT + sub
}

/// Representative midpoint in microseconds for bucket `idx`.
pub(crate) fn bucket_mid_us(idx: usize) -> f64 {
    let idx = idx.min(BUCKETS - 1);
    if idx < SUB_COUNT {
        return idx as f64 * 0.1;
    }
    let octave = idx / SUB_COUNT;
    let sub = idx % SUB_COUNT;
    let shift = octave - 1;
    let low = ((SUB_COUNT + sub) as u64) << shift;
    let high = (((SUB_COUNT + sub + 1) as u64) << shift) - 1;
    ((low as f64 + high as f64) * 0.5) * 0.1
}

/// Nearest-rank `pct` percentile (1..=100) from bucket counts, in microseconds.
pub(crate) fn percentile_us(counts: &[u64; BUCKETS], total: u64, pct: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    let target = (total.saturating_mul(pct)).div_ceil(100).max(1);
    let mut seen = 0u64;
    for (idx, &c) in counts.iter().enumerate() {
        if c == 0 {
            continue;
        }
        seen = seen.saturating_add(c);
        if seen >= target {
            return bucket_mid_us(idx);
        }
    }
    bucket_mid_us(BUCKETS - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_mapping_is_monotonic_and_bounded() {
        let mut prev = 0usize;
        for v in [
            0u64, 1, 15, 16, 17, 31, 32, 33, 63, 64, 127, 128, 1_000, 10_000, 1_000_000,
            100_000_000, u64::MAX,
        ] {
            let b = bucket_for_tenths_us(v);
            assert!(b < BUCKETS, "bucket {b} out of range for {v}");
            assert!(b >= prev, "bucket moved backwards for {v}: {b} < {prev}");
            prev = b;
        }
        assert_eq!(bucket_for_tenths_us(0), 0);
        assert_eq!(bucket_for_tenths_us(15), 15);
        assert_eq!(bucket_for_tenths_us(16), 16);
        assert_eq!(bucket_for_tenths_us(31), 31);
        assert_eq!(bucket_for_tenths_us(32), 32);
        assert_eq!(bucket_for_tenths_us(u64::MAX), BUCKETS - 1);
    }

    #[test]
    fn empty_and_single_sample_snapshots() {
        let stats = LatencyStats::new();
        assert_eq!(stats.snapshot(), LatencySummary::default());

        stats.record_ns(2_500); // 2.5 us -> 25 tenths
        let s = stats.snapshot();
        assert_eq!(s.count, 1);
        assert!((s.mean_us - 2.5).abs() < 1e-6);
        assert!((s.p99_us - 2.5).abs() < 1e-6);
        assert!((s.max_us - 2.5).abs() < 1e-6);
    }

    #[test]
    fn bimodal_p99_tracks_tail_and_exact_mean_max() {
        let stats = LatencyStats::new();
        // 98 fast samples at 10 us, 2 slow samples at 10_000 us (10 ms).
        for _ in 0..98 {
            stats.record_ns(10_000);
        }
        stats.record_ns(10_000_000);
        stats.record_ns(12_000_000);

        let s = stats.snapshot();
        assert_eq!(s.count, 100);
        let expected_mean = (98.0 * 10.0 + 10_000.0 + 12_000.0) / 100.0;
        assert!((s.mean_us - expected_mean).abs() < 1e-3, "mean={}", s.mean_us);
        assert!((s.max_us - 12_000.0).abs() < 1e-3, "max={}", s.max_us);
        // 99th sample out of 100 is the 10_000 us sample; bucket width <= 6.25%.
        assert!(
            s.p99_us >= 9_375.0 && s.p99_us <= 10_625.0,
            "p99={} expected ~10000 us",
            s.p99_us
        );
    }
}
