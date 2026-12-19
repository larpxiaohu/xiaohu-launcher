//! Lightweight cross-crate hooks for background thread placement and hybrid
//! CPU core-count hints, registered once at startup by `xiaohu-hle::placement`
//! and consumed by worker pools in `xiaohu-gpu` and `xiaohu-hle` without
//! introducing cyclic crate dependencies.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static BACKGROUND_HINT: OnceLock<fn()> = OnceLock::new();
static HYBRID_FAST_CORES: AtomicUsize = AtomicUsize::new(0);
static PROCESS_PRIORITY_RAISED: AtomicBool = AtomicBool::new(false);

/// Register the process-wide background-thread placement callback (for example
/// steering worker threads onto compute-tile E-cores on hybrid Intel CPUs).
pub fn set_background_hint(hint: fn()) {
    let _ = BACKGROUND_HINT.set(hint);
}

/// Apply the registered background-thread placement hint to the calling thread,
/// if one was installed at startup.
#[inline]
pub fn hint_background() {
    if let Some(hint) = BACKGROUND_HINT.get() {
        hint();
    }
}

/// Record the number of P-cores (fast cores) on a hybrid CPU so GPU worker
/// pools (such as parallel command-list recording) avoid oversubscribing them.
pub fn set_hybrid_fast_cores(count: usize) {
    HYBRID_FAST_CORES.store(count, Ordering::Relaxed);
}

/// Return the hybrid P-core count when running on a hybrid CPU, or `None` on
/// homogeneous CPUs.
#[inline]
pub fn hybrid_fast_cores() -> Option<usize> {
    let n = HYBRID_FAST_CORES.load(Ordering::Relaxed);
    (n > 0).then_some(n)
}

/// Record that startup raised this process's priority class via
/// `XIAOHU_PROCESS_PRIORITY` (`VICTORY_PROCESS_PRIORITY`), so child processes
/// we spawn explicitly request `NORMAL_PRIORITY_CLASS` instead of inheriting it.
pub fn set_process_priority_raised() {
    PROCESS_PRIORITY_RAISED.store(true, Ordering::Release);
}

pub use crate::critical_threads::{
    CriticalThreadsMode, CriticalTier, MAX_JOB_MMCSS_SLOTS, critical_threads_enabled,
    critical_threads_status_line, init_critical_threads, is_critical_tid,
    note_pending_critical_tid, promote_critical_thread, promote_pending_critical_thread,
    record_clobber_prevented,
};

/// Whether startup raised this process's priority class.
#[inline]
pub fn process_priority_raised() -> bool {
    PROCESS_PRIORITY_RAISED.load(Ordering::Acquire)
}
