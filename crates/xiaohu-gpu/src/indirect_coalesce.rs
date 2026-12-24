//! Coalescing of consecutive compatible uncounted indirect mesh draws
//! (`XIAOHU_INDIRECT_COALESCE`, alias `VICTORY_INDIRECT_COALESCE`, default OFF).
//!
//! When enabled on the direct recording path, an eligible uncounted indirect
//! mesh draw (`D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH`, `pCountBuffer == NULL`)
//! whose pipeline, root signature, descriptors, and fixed state are already
//! bound on the host list is held as a pending run on [`crate::host::HostList`].
//! Each immediately following compatible indirect mesh draw whose arguments
//! continue contiguously in both title VA space and the same host argument
//! buffer extends `MaxCommandCount` without re-binding or issuing another
//! D3D12 `ExecuteIndirect` call.
//!
//! Any state mutation that actually changes effective graphics state, any
//! non-coalesceable draw/dispatch/copy/clear/query/barrier/marker/cut, or
//! `Close` flushes the pending run first with `pCountBuffer = None` and
//! `CountBufferOffset = 0` (never aliasing a count buffer with the argument
//! buffer, keeping AMD command-processor execution safe).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{ID3D12CommandSignature, ID3D12Resource};

use crate::host::HostList;

/// Minimum byte stride for a single-argument `DISPATCH_MESH` record (3x u32).
pub(crate) const MESH_MIN_STRIDE: u32 = 12;

/// Maximum `MaxCommandCount` combined into one multi-draw `ExecuteIndirect`.
pub(crate) const MAX_COALESCE_COMMANDS: u32 = 1024;

/// Compatibility identity shared by all indirect mesh draws in one coalesced run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RunKey {
    pub(crate) list_id: u64,
    pub(crate) signature_raw: usize,
    pub(crate) stride: u32,
    pub(crate) buffer_raw: usize,
    pub(crate) shadow_ptr: usize,
    pub(crate) host_pipeline: usize,
    pub(crate) host_root: usize,
    pub(crate) host_rests: u64,
    pub(crate) uses_key: (u64, u64),
    pub(crate) descriptor_seq: u64,
    pub(crate) frame: u64,
}

/// Contiguous title and host byte range covered by a coalesced multi-draw run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RunRange {
    pub(crate) title_start: u64,
    pub(crate) title_end: u64,
    pub(crate) host_start: u64,
    pub(crate) host_end: u64,
    pub(crate) max_count: u32,
    pub(crate) draws: u32,
    pub(crate) buffer_limit: u64,
}

impl RunRange {
    /// Builds an initial run range for one uncounted indirect mesh draw,
    /// validating alignment, non-zero count, and checked byte bounds.
    pub(crate) fn new(
        title_start: u64,
        host_start: u64,
        stride: u32,
        max_count: u32,
        buffer_limit: u64,
    ) -> Option<Self> {
        if max_count == 0
            || stride < MESH_MIN_STRIDE
            || !stride.is_multiple_of(4)
            || !host_start.is_multiple_of(4)
        {
            return None;
        }
        let bytes = u64::from(stride).checked_mul(u64::from(max_count))?;
        let title_end = title_start.checked_add(bytes)?;
        let host_end = host_start.checked_add(bytes)?;
        if host_end > buffer_limit {
            return None;
        }
        Some(Self {
            title_start,
            title_end,
            host_start,
            host_end,
            max_count,
            draws: 1,
            buffer_limit,
        })
    }
}

/// Pure grouping predicate: extends `(key, range)` with the next uncounted
/// indirect mesh draw when every compatibility invariant and exact byte
/// contiguity in both title and host buffers hold.
pub(crate) fn try_extend_range(
    key: &RunKey,
    range: &mut RunRange,
    next_key: &RunKey,
    next_title_addr: u64,
    next_host_offset: u64,
    next_max: u32,
    max_cap: u32,
) -> bool {
    if key != next_key || next_max == 0 || !next_host_offset.is_multiple_of(4) {
        return false;
    }
    if range.title_end != next_title_addr || range.host_end != next_host_offset {
        return false;
    }
    let Some(new_max) = range.max_count.checked_add(next_max) else {
        return false;
    };
    if new_max > max_cap {
        return false;
    }
    let Some(new_draws) = range.draws.checked_add(1) else {
        return false;
    };
    let Some(next_bytes) = u64::from(key.stride).checked_mul(u64::from(next_max)) else {
        return false;
    };
    let Some(new_title_end) = next_title_addr.checked_add(next_bytes) else {
        return false;
    };
    let Some(new_host_end) = next_host_offset.checked_add(next_bytes) else {
        return false;
    };
    if new_host_end > range.buffer_limit {
        return false;
    }
    range.title_end = new_title_end;
    range.host_end = new_host_end;
    range.max_count = new_max;
    range.draws = new_draws;
    true
}

/// Live pending indirect mesh run held on a [`HostList`] until extended or flushed.
pub(crate) struct PendingRun {
    pub(crate) key: RunKey,
    pub(crate) range: RunRange,
    pub(crate) signature: ID3D12CommandSignature,
    pub(crate) buffer: ID3D12Resource,
    pub(crate) has_color: bool,
    pub(crate) has_depth: bool,
}

/// Per-`HostList` buffer for deferred indirect mesh coalescing.
///
/// With `XIAOHU_INDIRECT_COALESCE` off (default), `enabled` is `false` so
/// hot-path checks return immediately without touching an atomic or mutex.
pub(crate) struct Pending {
    enabled: bool,
    active: AtomicBool,
    slot: Mutex<Option<PendingRun>>,
}

impl Default for Pending {
    fn default() -> Self {
        Self::with_enabled(false)
    }
}

impl Pending {
    pub(crate) fn from_switch() -> Self {
        Self::with_enabled(crate::perf_flags::indirect_coalesce())
    }

    pub(crate) fn with_enabled(enabled: bool) -> Self {
        Self {
            enabled,
            active: AtomicBool::new(false),
            slot: Mutex::new(None),
        }
    }

    #[inline(always)]
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[inline(always)]
    pub(crate) fn is_active(&self) -> bool {
        self.enabled && self.active.load(Ordering::Relaxed)
    }

    /// Discards any unflushed run when the host list is reset or cleared.
    pub(crate) fn clear(&self) {
        if !self.is_active() {
            return;
        }
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        self.active.store(false, Ordering::Relaxed);
    }

    /// Attempts to absorb the next indirect mesh draw into the active pending run.
    pub(crate) fn try_extend(
        &self,
        next_key: &RunKey,
        next_title_addr: u64,
        next_host_offset: u64,
        next_max: u32,
    ) -> bool {
        if !self.is_active() {
            return false;
        }
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let Some(run) = guard.as_mut() else {
            self.active.store(false, Ordering::Relaxed);
            return false;
        };
        try_extend_range(
            &run.key,
            &mut run.range,
            next_key,
            next_title_addr,
            next_host_offset,
            next_max,
            MAX_COALESCE_COMMANDS,
        )
    }

    /// Stores a fresh pending run (caller must flush any prior run first).
    pub(crate) fn start(&self, run: PendingRun) {
        debug_assert!(self.enabled);
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(guard.is_none(), "pending indirect mesh run overwritten without flush");
        *guard = Some(run);
        self.active.store(true, Ordering::Relaxed);
    }

    fn take(&self) -> Option<PendingRun> {
        if !self.is_active() {
            return None;
        }
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let taken = guard.take();
        self.active.store(false, Ordering::Relaxed);
        taken
    }
}

static RUNS_FLUSHED: AtomicU64 = AtomicU64::new(0);
static DRAWS_IN: AtomicU64 = AtomicU64::new(0);
static DRAWS_SAVED: AtomicU64 = AtomicU64::new(0);
static MAX_RUN_LEN: AtomicU64 = AtomicU64::new(0);
static REPORTED: AtomicBool = AtomicBool::new(false);

fn record_flush_stats(draws: u32) {
    let d = u64::from(draws);
    RUNS_FLUSHED.fetch_add(1, Ordering::Relaxed);
    DRAWS_IN.fetch_add(d, Ordering::Relaxed);
    if draws > 1 {
        DRAWS_SAVED.fetch_add(d - 1, Ordering::Relaxed);
    }
    MAX_RUN_LEN.fetch_max(d, Ordering::Relaxed);
}

/// Emits any pending coalesced indirect mesh run on `list` before another
/// command, barrier, state change, list cut, or `Close`.
///
/// Always passes `pCountBuffer = None` and `CountBufferOffset = 0` so the
/// count buffer never aliases the argument buffer.
#[inline]
pub(crate) fn flush(list: &HostList) {
    if !list.pending_indirect.is_active() {
        return;
    }
    flush_slow(list);
}

#[cold]
fn flush_slow(list: &HostList) {
    let Some(run) = list.pending_indirect.take() else {
        return;
    };
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_gfx(list, run.has_color, run.has_depth);
    // SAFETY: `list.list` is open with `run`'s pipeline, root signature,
    // bindings, and render state still active; `run.signature` and `run.buffer`
    // are held live through this call and on `list` until reset; `range` was
    // bounds-checked against `buffer_limit` and uses no count buffer.
    unsafe {
        crate::bind_watch::time(crate::bind_watch::Call::Indirect, || {
            list.list.ExecuteIndirect(
                &run.signature,
                run.range.max_count,
                &run.buffer,
                run.range.host_start,
                None,
                0,
            );
        });
    }
    record_flush_stats(run.range.draws);
}

/// Emits one INFO line per run once `XIAOHU_INDIRECT_COALESCE` has flushed
/// activity, proving the feature ran with observed counts.
pub(crate) fn report_once() {
    if !crate::perf_flags::indirect_coalesce() {
        return;
    }
    let runs = RUNS_FLUSHED.load(Ordering::Relaxed);
    if runs == 0 || REPORTED.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::info!(
        runs,
        draws_in = DRAWS_IN.load(Ordering::Relaxed),
        draws_saved = DRAWS_SAVED.load(Ordering::Relaxed),
        max_run = MAX_RUN_LEN.load(Ordering::Relaxed),
        "indirect mesh draw coalescing active (XIAOHU_INDIRECT_COALESCE=1; said once)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_key() -> RunKey {
        RunKey {
            list_id: 42,
            signature_raw: 0x1000,
            stride: 12,
            buffer_raw: 0x2000,
            shadow_ptr: 0x3000,
            host_pipeline: 0x4000,
            host_root: 0x5000,
            host_rests: 0,
            uses_key: (7, 11),
            descriptor_seq: 99,
            frame: 120,
        }
    }

    #[test]
    fn disabled_pending_is_inactive() {
        let p = Pending::with_enabled(false);
        assert!(!p.is_enabled());
        assert!(!p.is_active());
        assert!(!p.try_extend(&sample_key(), 0x1000, 0, 1));
    }

    #[test]
    fn range_validation_rejects_bad_stride_alignment_zero_and_oob() {
        assert!(RunRange::new(0x1000, 0, 12, 0, 1024).is_none());
        assert!(RunRange::new(0x1000, 0, 8, 1, 1024).is_none());
        assert!(RunRange::new(0x1000, 0, 14, 1, 1024).is_none());
        assert!(RunRange::new(0x1000, 2, 12, 1, 1024).is_none());
        assert!(RunRange::new(0x1000, 1020, 12, 1, 1024).is_none());
        assert!(RunRange::new(u64::MAX - 4, 0, 12, 1, 1024).is_none());
        let ok = RunRange::new(0x1000, 16, 12, 1, 1024).unwrap();
        assert_eq!(ok.title_end, 0x100c);
        assert_eq!(ok.host_end, 28);
        assert_eq!(ok.max_count, 1);
        assert_eq!(ok.draws, 1);
    }

    #[test]
    fn contiguous_single_and_multi_command_draws_coalesce_in_order() {
        let key = sample_key();
        let mut range = RunRange::new(0x10_0000, 64, 12, 1, 4096).unwrap();

        // Seven consecutive 1-command draws (classic shadow cascade run).
        for i in 1..7u64 {
            assert!(try_extend_range(
                &key,
                &mut range,
                &key,
                0x10_0000 + i * 12,
                64 + i * 12,
                1,
                MAX_COALESCE_COMMANDS,
            ));
        }
        assert_eq!(range.draws, 7);
        assert_eq!(range.max_count, 7);
        assert_eq!(range.title_start, 0x10_0000);
        assert_eq!(range.title_end, 0x10_0000 + 84);
        assert_eq!(range.host_start, 64);
        assert_eq!(range.host_end, 64 + 84);

        // Multi-command draw continuing contiguously also merges.
        assert!(try_extend_range(
            &key,
            &mut range,
            &key,
            0x10_0000 + 84,
            64 + 84,
            3,
            MAX_COALESCE_COMMANDS,
        ));
        assert_eq!(range.draws, 8);
        assert_eq!(range.max_count, 10);
        assert_eq!(range.host_end, 64 + 120);
    }

    #[test]
    fn non_contiguous_title_or_host_offset_is_rejected() {
        let key = sample_key();
        let mut range = RunRange::new(0x10_0000, 64, 12, 1, 4096).unwrap();
        let snapshot = range;

        // Gap in title address.
        assert!(!try_extend_range(&key, &mut range, &key, 0x10_0000 + 24, 76, 1, MAX_COALESCE_COMMANDS));
        // Overlap / backward title address.
        assert!(!try_extend_range(&key, &mut range, &key, 0x10_0000, 76, 1, MAX_COALESCE_COMMANDS));
        // Gap in host offset even if title address matches.
        assert!(!try_extend_range(&key, &mut range, &key, 0x10_000c, 80, 1, MAX_COALESCE_COMMANDS));
        // Unaligned host offset.
        assert!(!try_extend_range(&key, &mut range, &key, 0x10_000c, 74, 1, MAX_COALESCE_COMMANDS));
        assert_eq!(range, snapshot);
    }

    #[test]
    fn any_key_field_change_breaks_run() {
        let base = sample_key();
        let mut variants = Vec::new();
        variants.push(RunKey { list_id: base.list_id + 1, ..base });
        variants.push(RunKey { signature_raw: base.signature_raw + 8, ..base });
        variants.push(RunKey { stride: 16, ..base });
        variants.push(RunKey { buffer_raw: base.buffer_raw + 8, ..base });
        variants.push(RunKey { shadow_ptr: base.shadow_ptr + 8, ..base });
        variants.push(RunKey { host_pipeline: base.host_pipeline + 8, ..base });
        variants.push(RunKey { host_root: base.host_root + 8, ..base });
        variants.push(RunKey { host_rests: base.host_rests + 1, ..base });
        variants.push(RunKey { uses_key: (7, 12), ..base });
        variants.push(RunKey { descriptor_seq: base.descriptor_seq + 1, ..base });
        variants.push(RunKey { frame: base.frame + 1, ..base });

        for next_key in variants {
            let mut range = RunRange::new(0x10_0000, 64, 12, 1, 4096).unwrap();
            assert!(!try_extend_range(
                &base,
                &mut range,
                &next_key,
                0x10_000c,
                76,
                1,
                MAX_COALESCE_COMMANDS,
            ));
            assert_eq!(range.draws, 1);
            assert_eq!(range.max_count, 1);
        }
    }

    #[test]
    fn buffer_limit_cap_and_overflow_stop_extension_cleanly() {
        let key = sample_key();
        // Buffer limit fits exactly 2 records (24 bytes from offset 0).
        let mut range = RunRange::new(0x10_0000, 0, 12, 1, 24).unwrap();
        assert!(try_extend_range(&key, &mut range, &key, 0x10_000c, 12, 1, MAX_COALESCE_COMMANDS));
        assert!(!try_extend_range(&key, &mut range, &key, 0x10_0018, 24, 1, MAX_COALESCE_COMMANDS));
        assert_eq!(range.max_count, 2);

        // Command count cap stops extension at exact boundary.
        let mut capped = RunRange::new(0x10_0000, 0, 12, 2, 4096).unwrap();
        assert!(try_extend_range(&key, &mut capped, &key, 0x10_0018, 24, 2, 4));
        assert!(!try_extend_range(&key, &mut capped, &key, 0x10_0030, 48, 1, 4));
        assert_eq!(capped.max_count, 4);

        // u32 max_count overflow is rejected.
        let mut over = RunRange::new(0x10_0000, 0, 12, 1, u64::MAX).unwrap();
        assert!(!try_extend_range(&key, &mut over, &key, 0x10_000c, 12, u32::MAX, u32::MAX));
    }

    #[test]
    fn padded_stride_preserves_exact_contiguous_stride_spacing() {
        let key = RunKey { stride: 16, ..sample_key() };
        let mut range = RunRange::new(0x20_0000, 32, 16, 1, 1024).unwrap();
        assert!(try_extend_range(&key, &mut range, &key, 0x20_0010, 48, 1, MAX_COALESCE_COMMANDS));
        assert!(!try_extend_range(&key, &mut range, &key, 0x20_001c, 60, 1, MAX_COALESCE_COMMANDS));
        assert_eq!(range.max_count, 2);
        assert_eq!(range.host_end, 64);
    }
}
