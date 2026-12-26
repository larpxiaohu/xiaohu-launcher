//! Weighted shader-compile permits (`XIAOHU_COMPILE_PERMITS`, default OFF).
//!
//! Gates cold driver PSO compilations (`Create*PipelineState(None)`) by each
//! pipeline's translated DXIL IR byte size, stage kind, and live host
//! physical/commit memory headroom. Cached blob loads bypass the gate so warm
//! reloads remain unblocked.
//!
//! Invariants:
//! - When `XIAOHU_COMPILE_PERMITS` is off (default), [`acquire`] returns `None`
//!   after a single `OnceLock` read with zero lock acquisitions or OS calls.
//! - Forward progress: whenever `active_total == 0`, the next compile is always
//!   admitted regardless of IR size or memory pressure, so the gate can never
//!   deadlock.
//! - Urgent/inline priority: background workers yield immediately whenever any
//!   urgent or inline title compile is waiting (`urgent_waiting > 0`), and
//!   during live play (`!hold_or_phases`) background concurrency is capped so a
//!   cold new-area burst cannot saturate all CPU cores or exhaust host RAM.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// Minimum peak compiler working-set charge per cold driver compile (64 MiB).
pub(crate) const MIN_CHARGE_BYTES: u64 = 64 * MIB;
/// Maximum peak compiler working-set charge per single cold compile (4 GiB).
pub(crate) const MAX_CHARGE_BYTES: u64 = 4 * GIB;
/// Fallback memory budget when `GlobalMemoryStatusEx` is unavailable (4 GiB).
pub(crate) const FALLBACK_BUDGET_BYTES: u64 = 4 * GIB;
/// Extra memory grace granted to the first concurrent urgent/inline compile so
/// a small frame-blocking shader does not wait behind background compiles near
/// the budget edge.
pub(crate) const URGENT_GRACE_BYTES: u64 = 256 * MIB;

/// DXIL IR byte thresholds for classifying compile weight tiers (calibrated
/// from real translated shader corpus: p50 ~26 KiB, p90 ~135 KiB, p99 ~460 KiB).
pub(crate) const HEAVY_COMPUTE_OR_MESH_BYTES: usize = 128 * 1024;
pub(crate) const MEDIUM_COMPUTE_OR_MESH_BYTES: usize = 48 * 1024;
pub(crate) const HEAVY_GRAPHICS_BYTES: usize = 256 * 1024;
pub(crate) const MEDIUM_GRAPHICS_BYTES: usize = 64 * 1024;

/// Estimated driver peak RAM bytes per byte of translated DXIL IR.
const GRAPHICS_RAM_PER_DXIL_BYTE: u64 = 2048;
const COMPUTE_OR_MESH_RAM_PER_DXIL_BYTE: u64 = 3072;

/// Condvar re-check interval while waiting on host memory pressure so external
/// Windows memory releases wake waiters promptly.
const MEMORY_RECHECK_WAIT: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompileKind {
    Compute,
    Mesh,
    Graphics,
}

impl CompileKind {
    pub(crate) fn from_str(kind: &str) -> Self {
        if kind.starts_with("compute") {
            Self::Compute
        } else if kind.starts_with("mesh") {
            Self::Mesh
        } else {
            Self::Graphics
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompileTier {
    Normal,
    Medium,
    Heavy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompileLane {
    Urgent,
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CompileRequest {
    pub(crate) kind: CompileKind,
    pub(crate) tier: CompileTier,
    pub(crate) lane: CompileLane,
    pub(crate) units: usize,
    pub(crate) charge_bytes: u64,
}

impl CompileRequest {
    pub(crate) fn new(kind: CompileKind, ir_bytes: usize, lane: CompileLane) -> Self {
        let (tier, units, charge_bytes) = classify_compile(ir_bytes, kind);
        Self {
            kind,
            tier,
            lane,
            units,
            charge_bytes,
        }
    }
}

/// Classifies a cold driver compile by translated DXIL byte size and pipeline
/// kind into `(tier, weight_units, estimated_peak_ram_bytes)`.
pub(crate) fn classify_compile(ir_bytes: usize, kind: CompileKind) -> (CompileTier, usize, u64) {
    let (tier, units) = match kind {
        CompileKind::Compute | CompileKind::Mesh => {
            if ir_bytes >= HEAVY_COMPUTE_OR_MESH_BYTES {
                (CompileTier::Heavy, 4)
            } else if ir_bytes >= MEDIUM_COMPUTE_OR_MESH_BYTES {
                (CompileTier::Medium, 2)
            } else {
                (CompileTier::Normal, 1)
            }
        }
        CompileKind::Graphics => {
            if ir_bytes >= HEAVY_GRAPHICS_BYTES {
                (CompileTier::Heavy, 4)
            } else if ir_bytes >= MEDIUM_GRAPHICS_BYTES {
                (CompileTier::Medium, 2)
            } else {
                (CompileTier::Normal, 1)
            }
        }
    };
    let factor = match kind {
        CompileKind::Graphics => GRAPHICS_RAM_PER_DXIL_BYTE,
        CompileKind::Compute | CompileKind::Mesh => COMPUTE_OR_MESH_RAM_PER_DXIL_BYTE,
    };
    let raw = u64::try_from(ir_bytes)
        .unwrap_or(u64::MAX)
        .saturating_mul(factor);
    let charge_bytes = raw.clamp(MIN_CHARGE_BYTES, MAX_CHARGE_BYTES);
    (tier, units, charge_bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MemorySnapshot {
    pub(crate) total_phys: u64,
    pub(crate) avail_phys: u64,
    pub(crate) avail_commit: u64,
}

/// Computes the byte budget available for concurrent cold driver compiles from
/// live `(total_phys, avail_phys, avail_commit)`.
///
/// Reserves safety headroom for the OS, title, and GPU driver (`1.5 GiB` on
/// `< 20 GiB` hosts, `2 GiB` otherwise) and caps total concurrent compile
/// commitment to `60%` of installed RAM (`75%` on `>= 64 GiB` hosts).
pub(crate) fn memory_budget_bytes(mem: Option<MemorySnapshot>) -> u64 {
    let Some(m) = mem else {
        return FALLBACK_BUDGET_BYTES;
    };
    let reserve = if m.total_phys > 0 && m.total_phys < 20 * GIB {
        1536 * MIB
    } else {
        2 * GIB
    };
    let usable_avail = m.avail_phys.min(m.avail_commit).saturating_sub(reserve);
    if m.total_phys == 0 {
        return usable_avail;
    }
    let cap_pct = if m.total_phys >= 64 * GIB { 75 } else { 60 };
    let total_cap = m.total_phys.saturating_mul(cap_pct) / 100;
    usable_avail.min(total_cap)
}

/// Maximum simultaneous heavy compiles allowed during warmup/hold by host RAM.
pub(crate) fn heavy_cap_for_ram(total_phys: Option<u64>, max_workers: usize) -> usize {
    let cap = max_workers.max(1);
    let scaled = match total_phys {
        Some(total) if total > 0 && total <= 24 * GIB => 2,
        Some(total) if total > 0 && total <= 40 * GIB => 3,
        Some(total) if total > 40 * GIB => 4,
        _ => 2,
    };
    scaled.min(cap)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GateLimits {
    pub(crate) max_units: usize,
    pub(crate) bg_play_units: usize,
    pub(crate) heavy_cap: usize,
}

impl GateLimits {
    pub(crate) fn compute(
        total_workers: usize,
        logical_threads: usize,
        total_phys: Option<u64>,
    ) -> Self {
        let workers = total_workers.max(1);
        let bg_play_slots = logical_threads.max(1).div_ceil(4).clamp(2, 4);
        let bg_play_units = bg_play_slots.saturating_mul(2);
        let max_units = workers
            .max(2)
            .saturating_mul(2)
            .max(bg_play_units.saturating_add(4));
        let heavy_cap = heavy_cap_for_ram(total_phys, workers);
        Self {
            max_units,
            bg_play_units,
            heavy_cap,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdmitBlock {
    Allowed,
    UrgentWaiting,
    MemoryBudget,
    HeavyCap,
    PlayBgCap,
    TotalUnitCap,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GateState {
    pub(crate) active_total: usize,
    pub(crate) active_urgent: usize,
    pub(crate) active_heavy: usize,
    pub(crate) active_units: usize,
    pub(crate) active_bg_units: usize,
    pub(crate) active_bytes: u64,
    pub(crate) urgent_waiting: usize,
}

impl GateState {
    /// Decides whether `req` may start compiling right now.
    pub(crate) fn check_admit(
        &self,
        req: CompileRequest,
        limits: GateLimits,
        budget_bytes: u64,
        hold_or_phases: bool,
    ) -> AdmitBlock {
        // Forward-progress invariant: never stall when nothing is compiling.
        if self.active_total == 0 {
            return AdmitBlock::Allowed;
        }
        if req.lane == CompileLane::Background && self.urgent_waiting > 0 {
            return AdmitBlock::UrgentWaiting;
        }
        let eff_budget = if req.lane == CompileLane::Urgent && self.active_urgent == 0 {
            budget_bytes.saturating_add(URGENT_GRACE_BYTES)
        } else {
            budget_bytes
        };
        if self.active_bytes.saturating_add(req.charge_bytes) > eff_budget {
            return AdmitBlock::MemoryBudget;
        }
        if req.tier == CompileTier::Heavy {
            let hcap = if req.lane == CompileLane::Background && !hold_or_phases {
                1
            } else {
                limits.heavy_cap.max(1)
            };
            if self.active_heavy >= hcap {
                return AdmitBlock::HeavyCap;
            }
        }
        if req.lane == CompileLane::Background
            && !hold_or_phases
            && self.active_bg_units.saturating_add(req.units) > limits.bg_play_units
        {
            return AdmitBlock::PlayBgCap;
        }
        if self.active_units.saturating_add(req.units) > limits.max_units {
            return AdmitBlock::TotalUnitCap;
        }
        AdmitBlock::Allowed
    }

    pub(crate) fn enter(&mut self, req: CompileRequest) {
        self.active_total += 1;
        if req.lane == CompileLane::Urgent {
            self.active_urgent += 1;
        } else {
            self.active_bg_units = self.active_bg_units.saturating_add(req.units);
        }
        if req.tier == CompileTier::Heavy {
            self.active_heavy += 1;
        }
        self.active_units = self.active_units.saturating_add(req.units);
        self.active_bytes = self.active_bytes.saturating_add(req.charge_bytes);
    }

    pub(crate) fn leave(&mut self, req: CompileRequest) {
        self.active_total = self.active_total.saturating_sub(1);
        if req.lane == CompileLane::Urgent {
            self.active_urgent = self.active_urgent.saturating_sub(1);
        } else {
            self.active_bg_units = self.active_bg_units.saturating_sub(req.units);
        }
        if req.tier == CompileTier::Heavy {
            self.active_heavy = self.active_heavy.saturating_sub(1);
        }
        self.active_units = self.active_units.saturating_sub(req.units);
        self.active_bytes = self.active_bytes.saturating_sub(req.charge_bytes);
    }
}

pub(crate) struct PermitMetrics {
    pub(crate) acquired: AtomicU64,
    pub(crate) heavy: AtomicU64,
    pub(crate) medium: AtomicU64,
    pub(crate) normal: AtomicU64,
    pub(crate) urgent_acquired: AtomicU64,
    pub(crate) waited: AtomicU64,
    pub(crate) wait_us: AtomicU64,
    pub(crate) urgent_yields: AtomicU64,
    pub(crate) mem_throttles: AtomicU64,
    pub(crate) heavy_throttles: AtomicU64,
    pub(crate) play_caps: AtomicU64,
    pub(crate) peak_active: AtomicU64,
    pub(crate) peak_charge_bytes: AtomicU64,
}

impl PermitMetrics {
    pub(crate) const fn new() -> Self {
        Self {
            acquired: AtomicU64::new(0),
            heavy: AtomicU64::new(0),
            medium: AtomicU64::new(0),
            normal: AtomicU64::new(0),
            urgent_acquired: AtomicU64::new(0),
            waited: AtomicU64::new(0),
            wait_us: AtomicU64::new(0),
            urgent_yields: AtomicU64::new(0),
            mem_throttles: AtomicU64::new(0),
            heavy_throttles: AtomicU64::new(0),
            play_caps: AtomicU64::new(0),
            peak_active: AtomicU64::new(0),
            peak_charge_bytes: AtomicU64::new(0),
        }
    }
}

pub(crate) struct PermitGate {
    state: Mutex<GateState>,
    /// Who holds what of `state`: thread and request.
    held: Mutex<Vec<(u32, CompileRequest)>>,
    cv: Condvar,
    metrics: PermitMetrics,
}

impl PermitGate {
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(GateState {
                active_total: 0,
                active_urgent: 0,
                active_heavy: 0,
                active_units: 0,
                active_bg_units: 0,
                active_bytes: 0,
                urgent_waiting: 0,
            }),
            held: Mutex::new(Vec::new()),
            cv: Condvar::new(),
            metrics: PermitMetrics::new(),
        }
    }

    /// Acquires a weighted compile permit, blocking until admitted by IR size,
    /// available memory, concurrency ceilings, and urgent priority.
    pub(crate) fn acquire_with<'a>(
        &'a self,
        req: CompileRequest,
        limits: GateLimits,
        mut read_memory: impl FnMut() -> Option<MemorySnapshot>,
        mut is_hold_or_phases: impl FnMut() -> bool,
    ) -> CompilePermit<'a> {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut waited_started: Option<Instant> = None;
        let mut counted_urgent_wait = false;
        let mut counted_urgent_yield = false;
        let mut counted_mem = false;
        let mut counted_heavy = false;
        let mut counted_play = false;

        loop {
            let hold = is_hold_or_phases();
            let budget = if g.active_total == 0 {
                u64::MAX
            } else {
                memory_budget_bytes(read_memory())
            };
            match g.check_admit(req, limits, budget, hold) {
                AdmitBlock::Allowed => {
                    if counted_urgent_wait {
                        g.urgent_waiting = g.urgent_waiting.saturating_sub(1);
                    }
                    g.enter(req);
                    let active = g.active_total as u64;
                    let bytes = g.active_bytes;
                    drop(g);
                    let owner = crate::host::thread_id();
                    self.held.lock().unwrap_or_else(|e| e.into_inner()).push((owner, req));

                    self.metrics.acquired.fetch_add(1, Ordering::Relaxed);
                    match req.tier {
                        CompileTier::Heavy => {
                            self.metrics.heavy.fetch_add(1, Ordering::Relaxed);
                        }
                        CompileTier::Medium => {
                            self.metrics.medium.fetch_add(1, Ordering::Relaxed);
                        }
                        CompileTier::Normal => {
                            self.metrics.normal.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    if req.lane == CompileLane::Urgent {
                        self.metrics.urgent_acquired.fetch_add(1, Ordering::Relaxed);
                    }
                    self.metrics.peak_active.fetch_max(active, Ordering::Relaxed);
                    self.metrics
                        .peak_charge_bytes
                        .fetch_max(bytes, Ordering::Relaxed);
                    if let Some(started) = waited_started {
                        self.metrics.waited.fetch_add(1, Ordering::Relaxed);
                        let us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                        self.metrics.wait_us.fetch_add(us, Ordering::Relaxed);
                    }
                    return CompilePermit { gate: self, owner, req };
                }
                reason => {
                    if waited_started.is_none() {
                        waited_started = Some(Instant::now());
                    }
                    if req.lane == CompileLane::Urgent && !counted_urgent_wait {
                        g.urgent_waiting += 1;
                        counted_urgent_wait = true;
                    }
                    match reason {
                        AdmitBlock::UrgentWaiting if !counted_urgent_yield => {
                            counted_urgent_yield = true;
                            self.metrics.urgent_yields.fetch_add(1, Ordering::Relaxed);
                        }
                        AdmitBlock::MemoryBudget if !counted_mem => {
                            counted_mem = true;
                            self.metrics.mem_throttles.fetch_add(1, Ordering::Relaxed);
                        }
                        AdmitBlock::HeavyCap if !counted_heavy => {
                            counted_heavy = true;
                            self.metrics.heavy_throttles.fetch_add(1, Ordering::Relaxed);
                        }
                        AdmitBlock::PlayBgCap if !counted_play => {
                            counted_play = true;
                            self.metrics.play_caps.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                    if reason == AdmitBlock::MemoryBudget {
                        let (guard, _) = self
                            .cv
                            .wait_timeout(g, MEMORY_RECHECK_WAIT)
                            .unwrap_or_else(|e| e.into_inner());
                        g = guard;
                    } else {
                        g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        }
    }

    /// The thread `owner` never comes back from the driver: what it holds is
    /// given back for it, or whoever waits here waits for good.
    fn thread_parked(&self, owner: u32) {
        while self.give_back(|held| held.0 == owner) {}
    }

    fn release(&self, owner: u32, req: CompileRequest) {
        self.give_back(|held| *held == (owner, req));
    }

    /// Ends one permit `which` picks; `false` where it picks none.
    fn give_back(&self, which: impl FnMut(&(u32, CompileRequest)) -> bool) -> bool {
        let req = {
            let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            let Some(at) = held.iter().position(which) else {
                return false;
            };
            held.swap_remove(at).1
        };
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.leave(req);
        // Notify all so waiting urgent callers immediately preempt background
        // threads, and multiple small shaders can wake when a heavy one ends.
        self.cv.notify_all();
        true
    }

    #[cfg(test)]
    pub(crate) fn snapshot_state(&self) -> GateState {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(crate) struct CompilePermit<'a> {
    gate: &'a PermitGate,
    owner: u32,
    req: CompileRequest,
}

impl Drop for CompilePermit<'_> {
    fn drop(&mut self) {
        self.gate.release(self.owner, self.req);
    }
}

static GLOBAL_GATE: PermitGate = PermitGate::new();

/// [`PermitGate::thread_parked`] of the gate all compiles go through.
pub(super) fn thread_parked(owner: u32) {
    GLOBAL_GATE.thread_parked(owner);
}

fn read_host_memory() -> Option<MemorySnapshot> {
    super::make::host_memory_status().map(|(total_phys, avail_phys, avail_commit)| MemorySnapshot {
        total_phys,
        avail_phys,
        avail_commit,
    })
}

/// Acquires a weighted compile permit right before a cold driver
/// `Create*PipelineState(None)` call when `XIAOHU_COMPILE_PERMITS=1`.
/// Returns `None` immediately when the switch is off (default).
pub(super) fn acquire(kind: &str, ir_bytes: usize) -> Option<CompilePermit<'static>> {
    if !crate::perf_flags::compile_permits() {
        return None;
    }
    let compile_kind = CompileKind::from_str(kind);
    let effective_ir = if ir_bytes > 0 {
        ir_bytes
    } else {
        super::make::current_making_ir_bytes()
    };
    let lane = if super::make::current_compile_is_urgent() {
        CompileLane::Urgent
    } else {
        CompileLane::Background
    };
    let req = CompileRequest::new(compile_kind, effective_ir, lane);
    let logical = xiaohu_core::sim_pc::logical_processors(4);
    let total_workers = super::make::permit_worker_budget();
    let total_phys = read_host_memory().map(|m| m.total_phys);
    let limits = GateLimits::compute(total_workers, logical, total_phys);
    Some(GLOBAL_GATE.acquire_with(
        req,
        limits,
        read_host_memory,
        super::make::is_hold_or_phases_for_permits,
    ))
}

/// Logs one INFO summary line proving `XIAOHU_COMPILE_PERMITS` ran and
/// reporting live permit accounting counts (silent when off).
pub(super) fn summary_line(when: &str) {
    if !crate::perf_flags::compile_permits() {
        return;
    }
    let m = &GLOBAL_GATE.metrics;
    tracing::info!(
        when,
        acquired = m.acquired.load(Ordering::Relaxed),
        heavy = m.heavy.load(Ordering::Relaxed),
        medium = m.medium.load(Ordering::Relaxed),
        normal = m.normal.load(Ordering::Relaxed),
        urgent = m.urgent_acquired.load(Ordering::Relaxed),
        waited = m.waited.load(Ordering::Relaxed),
        wait_ms = m.wait_us.load(Ordering::Relaxed) / 1000,
        urgent_yields = m.urgent_yields.load(Ordering::Relaxed),
        mem_throttles = m.mem_throttles.load(Ordering::Relaxed),
        heavy_throttles = m.heavy_throttles.load(Ordering::Relaxed),
        play_caps = m.play_caps.load(Ordering::Relaxed),
        peak_active = m.peak_active.load(Ordering::Relaxed),
        peak_charge_mib = m.peak_charge_bytes.load(Ordering::Relaxed) >> 20,
        "pipelines (XIAOHU_COMPILE_PERMITS): summary"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn classify_compile_weights_by_dxil_size_and_stage_kind() {
        // Small graphics: Normal, 1 unit, clamped to MIN_CHARGE_BYTES (64 MiB).
        assert_eq!(
            classify_compile(16 * 1024, CompileKind::Graphics),
            (CompileTier::Normal, 1, MIN_CHARGE_BYTES)
        );
        // Medium graphics (64 KiB DXIL): 2 units, 128 MiB charge.
        assert_eq!(
            classify_compile(64 * 1024, CompileKind::Graphics),
            (CompileTier::Medium, 2, 128 * MIB)
        );
        // Heavy graphics (256 KiB DXIL): 4 units, 512 MiB charge.
        assert_eq!(
            classify_compile(256 * 1024, CompileKind::Graphics),
            (CompileTier::Heavy, 4, 512 * MIB)
        );
        // Compute hits Medium at 48 KiB and Heavy at 128 KiB (3 KiB RAM / B DXIL).
        assert_eq!(
            classify_compile(48 * 1024, CompileKind::Compute),
            (CompileTier::Medium, 2, 144 * MIB)
        );
        assert_eq!(
            classify_compile(128 * 1024, CompileKind::Compute),
            (CompileTier::Heavy, 4, 384 * MIB)
        );
        // Giant compute shader clamps to MAX_CHARGE_BYTES (4 GiB).
        assert_eq!(
            classify_compile(2 * 1024 * 1024, CompileKind::Compute),
            (CompileTier::Heavy, 4, MAX_CHARGE_BYTES)
        );
        // Mesh matches compute thresholds.
        assert_eq!(
            classify_compile(130 * 1024, CompileKind::Mesh).0,
            CompileTier::Heavy
        );
    }

    #[test]
    fn memory_budget_scales_with_available_phys_commit_and_reserve() {
        assert_eq!(memory_budget_bytes(None), FALLBACK_BUDGET_BYTES);
        // 16 GiB host (1.5 GiB reserve, 60% cap = 9.6 GiB), 6 GiB phys / 4 GiB commit -> 2.5 GiB.
        let mem16 = MemorySnapshot {
            total_phys: 16 * GIB,
            avail_phys: 6 * GIB,
            avail_commit: 4 * GIB,
        };
        assert_eq!(memory_budget_bytes(Some(mem16)), 2560 * MIB);
        // 32 GiB host (2 GiB reserve, 60% cap = 19.2 GiB), 24 GiB free -> capped by 60% of 32 GiB.
        let mem32 = MemorySnapshot {
            total_phys: 32 * GIB,
            avail_phys: 24 * GIB,
            avail_commit: 28 * GIB,
        };
        assert_eq!(memory_budget_bytes(Some(mem32)), (32 * GIB * 60) / 100);
        // Exhausted memory (< reserve) yields 0 budget (only forward-progress single compile allowed).
        let low = MemorySnapshot {
            total_phys: 16 * GIB,
            avail_phys: 512 * MIB,
            avail_commit: 2 * GIB,
        };
        assert_eq!(memory_budget_bytes(Some(low)), 0);
    }

    #[test]
    fn forward_progress_allows_single_huge_compile_even_at_zero_budget() {
        let state = GateState::default();
        let limits = GateLimits::compute(8, 16, Some(16 * GIB));
        let huge = CompileRequest::new(
            CompileKind::Compute,
            2 * 1024 * 1024,
            CompileLane::Background,
        );
        assert_eq!(
            state.check_admit(huge, limits, 0, false),
            AdmitBlock::Allowed
        );
    }

    #[test]
    fn admission_enforces_memory_budget_heavy_cap_play_cap_and_urgent_yield() {
        let limits = GateLimits::compute(12, 16, Some(32 * GIB));
        assert_eq!(limits.heavy_cap, 3);
        assert_eq!(limits.bg_play_units, 8);

        let mut state = GateState::default();
        let heavy_bg = CompileRequest::new(
            CompileKind::Compute,
            256 * 1024, // 4 units, 768 MiB
            CompileLane::Background,
        );
        let small_bg = CompileRequest::new(
            CompileKind::Graphics,
            16 * 1024, // 1 unit, 64 MiB
            CompileLane::Background,
        );
        let small_urgent = CompileRequest::new(
            CompileKind::Graphics,
            16 * 1024,
            CompileLane::Urgent,
        );

        // Admit first heavy background compile in live play.
        assert_eq!(
            state.check_admit(heavy_bg, limits, 4 * GIB, false),
            AdmitBlock::Allowed
        );
        state.enter(heavy_bg);

        // Second heavy background compile is blocked in live play (cap = 1),
        // but allowed during warmup/hold (heavy_cap = 3).
        assert_eq!(
            state.check_admit(heavy_bg, limits, 4 * GIB, false),
            AdmitBlock::HeavyCap
        );
        assert_eq!(
            state.check_admit(heavy_bg, limits, 4 * GIB, true),
            AdmitBlock::Allowed
        );

        // Tight memory budget (800 MiB) blocks a second 768 MiB compile even in hold.
        assert_eq!(
            state.check_admit(heavy_bg, limits, 800 * MIB, true),
            AdmitBlock::MemoryBudget
        );

        // Urgent waiting immediately blocks any new background compile.
        state.urgent_waiting = 1;
        assert_eq!(
            state.check_admit(small_bg, limits, 4 * GIB, true),
            AdmitBlock::UrgentWaiting
        );
        // Urgent itself is admitted even when tight on memory (within 256 MiB grace).
        assert_eq!(
            state.check_admit(small_urgent, limits, 768 * MIB, false),
            AdmitBlock::Allowed
        );

        // Clean release restores zero state.
        state.urgent_waiting = 0;
        state.leave(heavy_bg);
        assert_eq!(state, GateState::default());
    }

    #[test]
    fn a_thread_parked_in_the_driver_gives_its_permit_back() {
        let gate = PermitGate::new();
        let limits = GateLimits::compute(8, 16, Some(16 * GIB));
        let heavy = CompileRequest::new(CompileKind::Compute, 256 * 1024, CompileLane::Background);
        let mem = Some(MemorySnapshot { total_phys: 32 * GIB, avail_phys: 24 * GIB, avail_commit: 24 * GIB });
        let take = || gate.acquire_with(heavy, limits, || mem, || true);
        let (parked, other) = (take(), take());
        // As those of a parked thread: never dropped.
        std::mem::forget(parked);
        std::mem::forget(other);
        assert_eq!(gate.snapshot_state().active_heavy, 2);
        gate.thread_parked(crate::host::thread_id() + 1);
        assert_eq!(gate.snapshot_state().active_heavy, 2, "another thread's stay");
        gate.thread_parked(crate::host::thread_id());
        assert_eq!(gate.snapshot_state(), GateState::default());
        drop(take());
        assert_eq!(gate.snapshot_state(), GateState::default());
    }

    #[test]
    fn permit_gate_blocks_second_heavy_until_first_drops_and_tracks_metrics() {
        let gate = Arc::new(PermitGate::new());
        let limits = GateLimits::compute(8, 16, Some(16 * GIB));
        let heavy_bg = CompileRequest::new(
            CompileKind::Compute,
            256 * 1024,
            CompileLane::Background,
        );
        let mem = Some(MemorySnapshot {
            total_phys: 16 * GIB,
            avail_phys: 8 * GIB,
            avail_commit: 8 * GIB,
        });

        // Hold one heavy compile in live play (`hold_or_phases = false`).
        let first = gate.acquire_with(heavy_bg, limits, || mem, || false);
        assert_eq!(gate.snapshot_state().active_heavy, 1);

        let acquired_second = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&acquired_second);
        let gate2 = Arc::clone(&gate);
        let handle = std::thread::spawn(move || {
            let _second = gate2.acquire_with(heavy_bg, limits, || mem, || false);
            flag.store(true, Ordering::Release);
        });

        // Give the waiter thread a moment to hit the heavy cap and block.
        std::thread::sleep(Duration::from_millis(25));
        assert!(
            !acquired_second.load(Ordering::Acquire),
            "second heavy background compile must wait while first is active in live play"
        );

        drop(first);
        handle.join().unwrap();
        assert!(acquired_second.load(Ordering::Acquire));
        assert_eq!(gate.snapshot_state(), GateState::default());
        assert_eq!(gate.metrics.acquired.load(Ordering::Relaxed), 2);
        assert_eq!(gate.metrics.heavy.load(Ordering::Relaxed), 2);
        assert_eq!(gate.metrics.heavy_throttles.load(Ordering::Relaxed), 1);
        assert_eq!(gate.metrics.waited.load(Ordering::Relaxed), 1);
    }
}
