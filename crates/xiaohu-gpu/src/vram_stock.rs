//! Dynamic DXGI VRAM stock budget (`XIAOHU_VRAM_STOCK` / `VICTORY_VRAM_STOCK`,
//! default OFF).
//!
//! Samples live unsmoothed DXGI local and shared (`NON_LOCAL`) video memory
//! headroom every 250 ms with a 64 MiB slab-quantized hysteresis window so
//! small driver budget wobbles never thrash allocations while real budget
//! shifts (including other apps claiming or releasing VRAM at runtime) take
//! effect immediately instead of waiting for `BudgetSmoother`'s 32-sample lag.
//!
//! Available headroom counts current idle stock (`kept_mips + empty_tex_heaps`)
//! back into the allowance so cached/idle stock never shrinks its own ceiling.
//!
//! Behaviour invariants:
//! - When `XIAOHU_VRAM_STOCK` is off (the default), every query is a single
//!   relaxed atomic check and all existing paths are unchanged.
//! - When enabled and DXGI headroom is comfortable, the kept-texture ceiling
//!   is never lowered below `base_limit` (and can expand up to the RAM-safe
//!   cap when abundant VRAM headroom is free), and streaming admission excess
//!   stays `0` (zero texture quality loss when there is room).
//! - When real DXGI headroom shrinks (tight 8 GB card or another app taking
//!   VRAM), idle kept textures and spare pools trim smoothly in 64 MiB slabs
//!   ahead of WDDM paging; only if live usage exceeds real DXGI budget does
//!   streaming admission excess engage (and always yields during
//!   `STREAMING_PAUSE`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;

/// Slab quantum for hysteresis-clamped stock ceilings (64 MiB).
pub(crate) const SLAB: u64 = 64 * MIB;
/// Minimum headroom kept free under DXGI budget before allowing any idle stock.
pub(crate) const BIND_FLOOR: u64 = 512 * MIB;
/// Headroom kept free under DXGI budget before growing idle stock past one slab.
pub(crate) const REUSE_HEADROOM: u64 = 1024 * MIB;
/// Maximum spare-heap stock ceiling exported to empty-heap caches (1 GiB).
const SPARE_STOCK_MAX: u64 = 1024 * MIB;
/// Minimum cadence between dynamic stock budget recalculations.
const SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
/// Shared-memory utilization percentage on discrete adapters above which shared
/// free room also bounds idle VRAM stock.
const SHARED_TIGHT_PCT: u64 = 80;
/// Minimum runtime drop below peak DXGI local budget before noting external
/// app VRAM contention (128 MiB).
const EXTERNAL_DROP_LOG_MIN: u64 = 128 * MIB;

/// One raw DXGI memory reading fed into [`StockController::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawSample {
    /// Effective local DXGI budget (min of raw DXGI budget and `--card-budget`
    /// if set; already reflects `XIAOHU_SIMULATE_VRAM_MB` and other apps' use).
    pub(crate) local_budget: u64,
    /// Current process local VRAM usage from DXGI.
    pub(crate) local_used: u64,
    /// DXGI `NON_LOCAL` (shared system) budget.
    pub(crate) shared_budget: u64,
    /// DXGI `NON_LOCAL` (shared system) usage.
    pub(crate) shared_used: u64,
    /// True when the adapter is known discrete (`uma == Some(false)`).
    pub(crate) discrete: bool,
    /// Current idle/reclaimable VRAM stock held by our caches (`kept_mips +
    /// empty_tex_heaps`) so idle stock does not shrink its own allowance.
    pub(crate) idle_stock: u64,
}

/// Output of one [`StockController::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StockDecision {
    /// Hysteresis-damped idle stock ceiling in bytes (64 MiB quantized).
    pub(crate) stock_limit: u64,
    /// Over-budget streaming admission excess in bytes (`0` while under budget).
    pub(crate) stream_excess: u64,
    /// True when live usage exceeds the effective raw DXGI local budget.
    pub(crate) over_budget: bool,
    /// Drop from peak observed effective local DXGI budget (other apps' VRAM).
    pub(crate) external_drop: u64,
}

/// Pure slab-quantized ceiling from `free` bytes of available headroom.
#[inline]
pub(crate) const fn stock_ceiling(free: u64) -> u64 {
    let small = free.saturating_sub(BIND_FLOOR);
    let small = if small > SLAB { SLAB } else { small };
    let wide = free.saturating_sub(REUSE_HEADROOM);
    let raw = if wide > small { wide } else { small };
    (raw / SLAB) * SLAB
}

/// Pure hysteresis state machine for the dynamic VRAM stock budget.
#[derive(Clone, Debug, Default)]
pub(crate) struct StockController {
    initialized: bool,
    limit: u64,
    stream_excess: u64,
    peak_budget: u64,
    samples: u64,
    trims: u64,
    expansions: u64,
}

impl StockController {
    pub(crate) const fn new() -> Self {
        Self {
            initialized: false,
            limit: 0,
            stream_excess: 0,
            peak_budget: 0,
            samples: 0,
            trims: 0,
            expansions: 0,
        }
    }

    pub(crate) fn step(&mut self, s: RawSample) -> StockDecision {
        self.samples = self.samples.saturating_add(1);
        if s.local_budget == 0 {
            self.stream_excess = 0;
            return StockDecision {
                stock_limit: u64::MAX,
                stream_excess: 0,
                over_budget: false,
                external_drop: 0,
            };
        }

        if s.local_budget > self.peak_budget {
            self.peak_budget = s.local_budget;
        }
        let external_drop = self.peak_budget.saturating_sub(s.local_budget);
        let over_budget = s.local_used > s.local_budget;

        // Credit current idle stock back into available headroom so held stock
        // never shrinks its own allowance.
        let mut available = s
            .local_budget
            .saturating_add(s.idle_stock)
            .saturating_sub(s.local_used);

        // On discrete GPUs, when shared GPU memory is >= 80% full, also bound
        // available headroom by remaining shared free room so idle VRAM stock
        // cannot force WDDM evictions into an already tight shared segment.
        if s.discrete
            && s.shared_budget > 0
            && u128::from(s.shared_used) * 100 >= u128::from(s.shared_budget) * u128::from(SHARED_TIGHT_PCT)
        {
            let shared_free = s.shared_budget.saturating_sub(s.shared_used);
            available = available.min(shared_free);
        }

        let hi = stock_ceiling(available);
        let lo = stock_ceiling(available.saturating_sub(SLAB));
        let prev = self.limit;
        let next = if !self.initialized {
            self.initialized = true;
            hi
        } else {
            prev.clamp(lo, hi)
        };
        if self.samples > 1 {
            if next < prev {
                self.trims = self.trims.saturating_add(1);
            } else if next > prev {
                self.expansions = self.expansions.saturating_add(1);
            }
        }
        self.limit = next;

        if over_budget {
            let over = s.local_used.saturating_sub(s.local_budget);
            let quantized = over.next_multiple_of(SLAB);
            self.stream_excess = self.stream_excess.max(quantized);
        } else {
            self.stream_excess = self.stream_excess.saturating_sub(SLAB);
        }

        StockDecision {
            stock_limit: self.limit,
            stream_excess: self.stream_excess,
            over_budget,
            external_drop,
        }
    }
}

/// Computes the effective kept-texture ceiling under `XIAOHU_VRAM_STOCK=1`:
/// - Explicit `XIAOHU_KEPT_CAP_MB` override is always respected unchanged.
/// - While `stock_limit >= base_limit` and `!over_budget` (there is room),
///   never lowers below `base_limit` and dynamically expands up to
///   `stock_limit.min(ram_safe_cap)` so spare VRAM caches more streamed mips.
/// - When real DXGI headroom tightens (`stock_limit < base_limit`) or
///   `over_budget`, smoothly lowers toward `stock_limit` (or `0` when over
///   budget) ahead of WDDM paging.
#[inline]
pub(crate) fn adapt_kept_ceiling(
    base_limit: u64,
    ram_safe_cap: u64,
    override_env: bool,
    stock_limit: u64,
    over_budget: bool,
) -> u64 {
    if override_env || base_limit == u64::MAX || stock_limit == u64::MAX {
        return base_limit;
    }
    if over_budget {
        return 0;
    }
    if stock_limit >= base_limit {
        let cap = ram_safe_cap.max(base_limit);
        stock_limit.min(cap).max(base_limit)
    } else {
        stock_limit
    }
}

#[inline(always)]
pub(crate) fn enabled() -> bool {
    crate::perf_flags::vram_stock()
}

struct LiveState {
    controller: StockController,
    sampled_at: Option<Instant>,
    last_budget: u64,
    last_used: u64,
    last_idle: u64,
    last_decision: StockDecision,
    logged_external_drop: bool,
}

impl LiveState {
    const fn new() -> Self {
        Self {
            controller: StockController::new(),
            sampled_at: None,
            last_budget: 0,
            last_used: 0,
            last_idle: 0,
            last_decision: StockDecision {
                stock_limit: u64::MAX,
                stream_excess: 0,
                over_budget: false,
                external_drop: 0,
            },
            logged_external_drop: false,
        }
    }
}

static STATE: Mutex<LiveState> = Mutex::new(LiveState::new());

/// Lock-free published outputs for hot paths (`mips`, `pager`, `staging`, `heaps`).
static STOCK_LIMIT: AtomicU64 = AtomicU64::new(u64::MAX);
static STREAM_EXCESS: AtomicU64 = AtomicU64::new(0);
static OVER_BUDGET: AtomicBool = AtomicBool::new(false);
static LAST_KEPT_CEILING: AtomicU64 = AtomicU64::new(0);

/// Feeds a fresh raw DXGI reading from `cardmem` (called outside `LOOK`).
/// Rate-limited to once every 250 ms; immediate no-op when `XIAOHU_VRAM_STOCK`
/// is off.
pub(crate) fn sample(
    raw: Option<[u64; 4]>,
    asked_budget: u64,
    uma: Option<bool>,
    idle_stock: u64,
) {
    if !enabled() {
        return;
    }
    let Some([raw_local_budget, local_used, shared_budget, shared_used]) = raw else {
        return;
    };
    let now = Instant::now();
    let effective_budget = if asked_budget == 0 {
        raw_local_budget
    } else {
        raw_local_budget.min(asked_budget)
    };
    let mut log_external: Option<(u64, u64, u64)> = None;
    {
        let mut s = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.sampled_at.is_some_and(|t| now.saturating_duration_since(t) < SAMPLE_INTERVAL) {
            return;
        }
        s.sampled_at = Some(now);
        let decision = s.controller.step(RawSample {
            local_budget: effective_budget,
            local_used,
            shared_budget,
            shared_used,
            discrete: uma == Some(false),
            idle_stock,
        });
        s.last_budget = effective_budget;
        s.last_used = local_used;
        s.last_idle = idle_stock;
        s.last_decision = decision;

        STOCK_LIMIT.store(decision.stock_limit, Ordering::Release);
        STREAM_EXCESS.store(decision.stream_excess, Ordering::Release);
        OVER_BUDGET.store(decision.over_budget, Ordering::Release);

        if decision.external_drop >= EXTERNAL_DROP_LOG_MIN && !s.logged_external_drop {
            s.logged_external_drop = true;
            log_external = Some((
                s.controller.peak_budget >> 20,
                effective_budget >> 20,
                decision.external_drop >> 20,
            ));
        }
    }
    if let Some((peak_mb, now_mb, drop_mb)) = log_external {
        tracing::info!(
            peak_budget_mb = peak_mb,
            live_budget_mb = now_mb,
            external_drop_mb = drop_mb,
            "vram_stock: detected runtime DXGI budget drop from external GPU use (XIAOHU_VRAM_STOCK)"
        );
    }
}

/// Dynamic kept-texture ceiling override for `mips::Store::trim`.
/// Returns `None` when `XIAOHU_VRAM_STOCK` is off or before the first sample.
#[inline]
pub(crate) fn kept_ceiling_for(base_limit: u64, ram_safe_cap: u64, override_env: bool) -> Option<u64> {
    if !enabled() {
        return None;
    }
    let limit = STOCK_LIMIT.load(Ordering::Acquire);
    if limit == u64::MAX {
        return None;
    }
    let over = OVER_BUDGET.load(Ordering::Acquire);
    let adapted = adapt_kept_ceiling(base_limit, ram_safe_cap, override_env, limit, over);
    LAST_KEPT_CEILING.store(adapted, Ordering::Relaxed);
    Some(adapted)
}

/// Dynamic over-budget streaming admission excess in bytes for `pager.rs`.
/// Always `0` when off or while usage is under real DXGI budget.
#[inline]
pub(crate) fn stream_excess() -> u64 {
    if !enabled() {
        return 0;
    }
    STREAM_EXCESS.load(Ordering::Acquire)
}

/// Dynamic ceiling in bytes for idle empty texture heaps and spare card heaps.
#[inline]
pub(crate) fn spare_pool_limit() -> u64 {
    if !enabled() {
        return u64::MAX;
    }
    STOCK_LIMIT.load(Ordering::Acquire).min(SPARE_STOCK_MAX)
}

/// True when `XIAOHU_VRAM_STOCK` is active and idle staging/heap spares should
/// release immediately instead of waiting for their normal idle timeout.
#[inline]
pub(crate) fn should_trim_spares() -> bool {
    if !enabled() {
        return false;
    }
    OVER_BUDGET.load(Ordering::Acquire) || STOCK_LIMIT.load(Ordering::Acquire) == 0
}

/// True when `XIAOHU_VRAM_STOCK` is active and spare card heap pre-grow should
/// pause to preserve headroom.
#[inline]
pub(crate) fn should_pause_pregrow() -> bool {
    if !enabled() {
        return false;
    }
    OVER_BUDGET.load(Ordering::Acquire) || STOCK_LIMIT.load(Ordering::Acquire) < SLAB
}

/// Emits the once-per-run `INFO` proof line (once samples have been collected)
/// and returns a concise status suffix for `cardmem::line`. Empty when off.
pub(crate) fn status_line() -> String {
    if !enabled() {
        return String::new();
    }
    let (samples, trims, expansions, budget_mb, used_mb, idle_mb, limit_mb, excess_mb, drop_mb, over) = {
        let Ok(s) = STATE.try_lock() else {
            return String::new();
        };
        let d = s.last_decision;
        let limit_mb = if d.stock_limit == u64::MAX {
            0
        } else {
            d.stock_limit >> 20
        };
        (
            s.controller.samples,
            s.controller.trims,
            s.controller.expansions,
            s.last_budget >> 20,
            s.last_used >> 20,
            s.last_idle >> 20,
            limit_mb,
            d.stream_excess >> 20,
            d.external_drop >> 20,
            d.over_budget,
        )
    };
    if samples > 0 {
        static PROOF_ONCE: Once = Once::new();
        let kept_mb = LAST_KEPT_CEILING.load(Ordering::Relaxed) >> 20;
        PROOF_ONCE.call_once(|| {
            tracing::info!(
                samples,
                raw_budget_mb = budget_mb,
                used_mb,
                idle_stock_mb = idle_mb,
                stock_limit_mb = limit_mb,
                kept_ceiling_mb = kept_mb,
                stream_excess_mb = excess_mb,
                external_drop_mb = drop_mb,
                trims,
                expansions,
                over_budget = over,
                "vram_stock: dynamic VRAM stock budget active (XIAOHU_VRAM_STOCK)"
            );
        });
    }
    format!(
        "; vram stock: limit {limit_mb} MB (raw_budget {budget_mb} MB, idle {idle_mb} MB, excess {excess_mb} MB, ext_drop {drop_mb} MB, trims {trims}, exp {expansions})"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * MIB;

    #[test]
    fn stock_ceiling_quantizes_to_64mib_slabs_with_bind_floor() {
        assert_eq!(stock_ceiling(0), 0);
        assert_eq!(stock_ceiling(512 * MIB), 0);
        assert_eq!(stock_ceiling(575 * MIB), 0);
        assert_eq!(stock_ceiling(576 * MIB), 64 * MIB);
        assert_eq!(stock_ceiling(1024 * MIB), 64 * MIB);
        assert_eq!(stock_ceiling(1088 * MIB), 64 * MIB);
        assert_eq!(stock_ceiling(1152 * MIB), 128 * MIB);
        assert_eq!(stock_ceiling(4200 * MIB), 3136 * MIB);
    }

    #[test]
    fn hysteresis_ignores_small_wobbles_but_tracks_external_app_drop() {
        let mut c = StockController::new();
        // 12 GB card: 11,200 MiB budget, 7,000 MiB used, 256 MiB idle stock -> available = 4,456 MiB
        // ceiling(4456) = floor((4456 - 1024) / 64) * 64 = 3392 MiB.
        let d0 = c.step(RawSample {
            local_budget: 11_200 * MIB,
            local_used: 7_000 * MIB,
            shared_budget: 16 * GIB,
            shared_used: 1 * GIB,
            discrete: true,
            idle_stock: 256 * MIB,
        });
        assert_eq!(d0.stock_limit, 3_392 * MIB);
        assert_eq!(d0.stream_excess, 0);
        assert!(!d0.over_budget);
        assert_eq!(d0.external_drop, 0);

        // 40 MiB DXGI wobble downward: within 1-slab hysteresis band -> limit unchanged!
        let d1 = c.step(RawSample {
            local_budget: 11_160 * MIB,
            local_used: 7_000 * MIB,
            shared_budget: 16 * GIB,
            shared_used: 1 * GIB,
            discrete: true,
            idle_stock: 256 * MIB,
        });
        assert_eq!(d1.stock_limit, 3_392 * MIB);
        assert_eq!(c.trims, 0);

        // External app steals 3,800 MiB of VRAM: DXGI budget drops to 7,400 MiB!
        // available = 7400 + 256 - 7000 = 656 MiB -> ceiling = 64 MiB.
        let d2 = c.step(RawSample {
            local_budget: 7_400 * MIB,
            local_used: 7_000 * MIB,
            shared_budget: 16 * GIB,
            shared_used: 1 * GIB,
            discrete: true,
            idle_stock: 256 * MIB,
        });
        assert_eq!(d2.stock_limit, 64 * MIB);
        assert_eq!(d2.external_drop, 3_800 * MIB);
        assert!(!d2.over_budget);
        assert_eq!(d2.stream_excess, 0);
        assert_eq!(c.trims, 1);

        // External app steals another 600 MiB: budget drops to 6,800 MiB (< used 7,000 MiB)!
        let d3 = c.step(RawSample {
            local_budget: 6_800 * MIB,
            local_used: 7_000 * MIB,
            shared_budget: 16 * GIB,
            shared_used: 1 * GIB,
            discrete: true,
            idle_stock: 256 * MIB,
        });
        assert!(d3.over_budget);
        assert_eq!(d3.stock_limit, 0);
        // 200 MiB over budget rounds up to 256 MiB slab excess.
        assert_eq!(d3.stream_excess, 256 * MIB);

        // External app closes: budget recovers to 11,200 MiB -> stock expands and excess decays smoothly.
        let d4 = c.step(RawSample {
            local_budget: 11_200 * MIB,
            local_used: 7_000 * MIB,
            shared_budget: 16 * GIB,
            shared_used: 1 * GIB,
            discrete: true,
            idle_stock: 0,
        });
        assert!(!d4.over_budget);
        assert!(d4.stock_limit >= 3_000 * MIB);
        assert_eq!(d4.stream_excess, 192 * MIB); // decayed by 64 MiB
        assert_eq!(c.expansions, 1);
    }

    #[test]
    fn kept_ceiling_never_lowers_with_room_and_respects_override() {
        // Explicit override always wins.
        assert_eq!(adapt_kept_ceiling(512 * MIB, 1024 * MIB, true, 64 * MIB, false), 512 * MIB);
        assert_eq!(adapt_kept_ceiling(512 * MIB, 1024 * MIB, true, 0, true), 512 * MIB);

        // Abundant headroom on 12 GB card (base 256 MiB, RAM cap 1024 MiB, stock 3000 MiB):
        // expands up to RAM-safe cap (1024 MiB), never lowers below base.
        assert_eq!(
            adapt_kept_ceiling(256 * MIB, 1024 * MIB, false, 3_000 * MIB, false),
            1024 * MIB
        );

        // Moderate headroom (stock 512 MiB, base 256 MiB): expands to 512 MiB.
        assert_eq!(
            adapt_kept_ceiling(256 * MIB, 1024 * MIB, false, 512 * MIB, false),
            512 * MIB
        );

        // Tight headroom (stock 128 MiB < base 256 MiB): smoothly trims to 128 MiB.
        assert_eq!(
            adapt_kept_ceiling(256 * MIB, 1024 * MIB, false, 128 * MIB, false),
            128 * MIB
        );

        // Over hard budget: sheds idle kept cache to 0.
        assert_eq!(
            adapt_kept_ceiling(256 * MIB, 1024 * MIB, false, 64 * MIB, true),
            0
        );
    }

    #[test]
    fn discrete_shared_memory_pressure_clamps_stock_limit() {
        let mut c = StockController::new();
        // Local has 3 GiB free, but discrete shared memory is 95% full (only 400 MiB free).
        let d = c.step(RawSample {
            local_budget: 10 * GIB,
            local_used: 7 * GIB,
            shared_budget: 8 * GIB,
            shared_used: 8 * GIB - 400 * MIB,
            discrete: true,
            idle_stock: 0,
        });
        assert_eq!(d.stock_limit, 0);
    }
}
