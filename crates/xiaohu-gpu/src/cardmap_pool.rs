//! Narrow background spare pool for `D3D12_HEAP_TYPE_GPU_UPLOAD` committed
//! buffers in `Host::card_mapped_buffer_inner` (`XIAOHU_CARDMAP_BUF_POOL`,
//! alias `VICTORY_CARDMAP_BUF_POOL`, default off).
//!
//! Targets the `32 MiB` card-mapped staging arena size class (`staging::ARENA_CARD_32MB`,
//! `uav = false`), which is the dominant source of foreground `buf_cardmap_us`
//! stalls during first-3D-frame upload bursts and mid-drive arena refills after
//! idle trimming.
//!
//! Keeps at most [`MAX_SPARES`] (`2`) freshly created, pre-mapped `32 MiB`
//! `GPU_UPLOAD` buffers (`32–64 MiB` VRAM ceiling, `0 MiB` system RAM) only on
//! cards with `>= 10 GB` dedicated VRAM and comfortable card-memory headroom.
//! Requests outside `[MIN_FIT_BYTES, SPARE_SIZE_BYTES]`, UAV requests, or empty-
//! pool misses fall back immediately to the synchronous committed path. Idle
//! spares trim down to 1 after 60 s and evict to 0 immediately under VRAM
//! pressure or `vram_governor` spare release.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, Once};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_GPU_UPLOAD,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12Device, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

/// Size of each pre-made `GPU_UPLOAD` spare buffer (`32 MiB`), matching
/// `staging::ARENA_CARD_32MB`.
pub(crate) const SPARE_SIZE_BYTES: u64 = 32 << 20;

/// Minimum request size eligible to take a [`SPARE_SIZE_BYTES`] spare (`16 MiB`,
/// bounding over-allocation to at most `2x`). Smaller requests (`256 KiB` /
/// `1 MiB` / `4 MiB` scratch chunks, `8 MiB` stride/shift tables) and oversized
/// requests (`> 32 MiB`) fall back to the synchronous path.
pub(crate) const MIN_FIT_BYTES: u64 = 16 << 20;

/// Hard upper bound on ready spares held ahead (`2 x 32 MiB = 64 MiB` VRAM max,
/// `0 MiB` system RAM).
pub(crate) const MAX_SPARES: usize = 2;

/// Minimum DXGI local VRAM headroom required to hold or refill the first
/// `32 MiB` spare (`512 MiB`, matching `alloc_bg::VRAM_PREALLOC_RESERVE`).
pub(crate) const ONE_SPARE_HEADROOM_RESERVE: u64 = crate::alloc_bg::VRAM_PREALLOC_RESERVE;

/// Minimum DXGI local VRAM headroom required to hold or refill a second
/// `32 MiB` spare (`1 GiB`).
pub(crate) const TWO_SPARE_HEADROOM_RESERVE: u64 = 1 << 30;

/// Idle duration (ms) without a take after which a 2-spare pool trims down to
/// 1 ready spare (`32 MiB`) while keeping 1 spare warm for sudden spikes.
const SPARE_IDLE_MS: u64 = 60_000;

/// Whether the narrow `XIAOHU_CARDMAP_BUF_POOL` spare pool is active for this
/// run. Fast path when off is one relaxed atomic load (`false`). Defers to
/// `XIAOHU_BUF_COMMIT_POOL` if both are enabled.
#[inline(always)]
pub(crate) fn is_active() -> bool {
    crate::perf_flags::cardmap_buf_pool() && !crate::perf_flags::buf_commit_pool()
}

/// Maps a `card_mapped_buffer_inner` request `(size, uav)` to the spare size
/// class it may take, or `None` if it must use the synchronous fallback.
///
/// Spares are created with `D3D12_RESOURCE_FLAG_NONE` (`uav = false`), so UAV
/// requests (`shadow::window_mapped_for`) always return `None`.
#[inline]
pub(crate) const fn size_class_for(size: u64, uav: bool) -> Option<u64> {
    if uav {
        return None;
    }
    if size >= MIN_FIT_BYTES && size <= SPARE_SIZE_BYTES {
        Some(SPARE_SIZE_BYTES)
    } else {
        None
    }
}

/// Snapshot of `cardmem` budget and pressure signals used by the pure gating
/// helpers so unit tests can verify every threshold deterministically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeadroomState {
    /// Cached DXGI local `(budget, used)` in bytes, or `None` before the first sample.
    pub(crate) figures: Option<(u64, u64)>,
    /// `crate::cardmem::trim_pressure()`
    pub(crate) trim_pressure: bool,
    /// `crate::cardmem::low_reserve()`
    pub(crate) low_reserve: bool,
    /// `crate::cardmem::may_grow(SPARE_SIZE_BYTES)`
    pub(crate) may_grow: bool,
    /// `crate::cardmem::may_place(SPARE_SIZE_BYTES)`
    pub(crate) may_place: bool,
}

/// Pure gate deciding whether `alloc_bg` may allocate one more [`SPARE_SIZE_BYTES`]
/// `GPU_UPLOAD` spare given `current_ready` spares already held.
pub(crate) fn can_refill_one(current_ready: usize, h: HeadroomState) -> bool {
    if current_ready >= MAX_SPARES {
        return false;
    }
    if h.trim_pressure || h.low_reserve || !h.may_grow || !h.may_place {
        return false;
    }
    let reserve = if current_ready == 0 {
        ONE_SPARE_HEADROOM_RESERVE
    } else {
        TWO_SPARE_HEADROOM_RESERVE
    };
    match h.figures {
        Some((budget, used)) => {
            crate::alloc_bg::has_vram_headroom(budget, used, SPARE_SIZE_BYTES, reserve)
        }
        // Before the first DXGI sample at device creation, prewarm at most 1 spare.
        None => current_ready == 0,
    }
}

/// Pure trim target deciding how many already-allocated spares may remain held
/// during 1 Hz `Host::sweep` maintenance.
///
/// - Under any pressure (`under_pressure`, `trim_pressure`, `low_reserve`, or
///   current VRAM headroom below `ONE_SPARE_HEADROOM_RESERVE`): `0` (evict all).
/// - With headroom below `TWO_SPARE_HEADROOM_RESERVE` or idle for at least
///   [`SPARE_IDLE_MS`]: at most `1` (`32 MiB`).
/// - Otherwise: up to [`MAX_SPARES`] (`2` = `64 MiB`).
pub(crate) fn trim_keep_count(h: HeadroomState, under_pressure: bool, idle_ms: u64) -> usize {
    if under_pressure || h.trim_pressure || h.low_reserve {
        return 0;
    }
    let headroom_cap = match h.figures {
        Some((budget, used)) => {
            if !crate::alloc_bg::has_vram_headroom(budget, used, 0, ONE_SPARE_HEADROOM_RESERVE) {
                0
            } else if crate::alloc_bg::has_vram_headroom(
                budget,
                used,
                0,
                TWO_SPARE_HEADROOM_RESERVE,
            ) {
                MAX_SPARES
            } else {
                1
            }
        }
        None => 1,
    };
    if headroom_cap == 0 {
        return 0;
    }
    if idle_ms >= SPARE_IDLE_MS {
        headroom_cap.min(1)
    } else {
        headroom_cap
    }
}

fn sample_headroom() -> HeadroomState {
    let figures = crate::cardmem::last_figures()
        .or_else(crate::cardmem::figures)
        .map(|f| (f.budget, f.used));
    HeadroomState {
        figures,
        trim_pressure: crate::cardmem::trim_pressure(),
        low_reserve: crate::cardmem::low_reserve(),
        may_grow: crate::cardmem::may_grow(SPARE_SIZE_BYTES),
        may_place: crate::cardmem::may_place(SPARE_SIZE_BYTES),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TakeOutcome<T> {
    /// Request does not match the pooled size class (or requested UAV).
    Ineligible,
    /// Returned a ready spare; `enqueue_refill` indicates whether to wake `alloc_bg`.
    Hit { item: T, enqueue_refill: bool },
    /// Eligible request, but pool was empty; `enqueue_refill` indicates whether to wake `alloc_bg`.
    Miss { enqueue_refill: bool },
}

/// Bounded spare pool generic over the buffer type `T` for device-free unit testing.
struct SparePool<T> {
    ready: Vec<T>,
    refill_in_flight: bool,
    last_take_ms: u64,
}

impl<T> SparePool<T> {
    const fn new() -> Self {
        Self {
            ready: Vec::new(),
            refill_in_flight: false,
            last_take_ms: 0,
        }
    }

    fn take(&mut self, size: u64, uav: bool, target: usize, now_ms: u64) -> TakeOutcome<T> {
        if size_class_for(size, uav).is_none() {
            return TakeOutcome::Ineligible;
        }
        self.last_take_ms = now_ms;
        let taken = self.ready.pop();
        let target = target.min(MAX_SPARES);
        let enqueue_refill = if self.ready.len() < target && !self.refill_in_flight {
            self.refill_in_flight = true;
            true
        } else {
            false
        };
        match taken {
            Some(item) => TakeOutcome::Hit { item, enqueue_refill },
            None => TakeOutcome::Miss { enqueue_refill },
        }
    }

    fn request_refill(&mut self, target: usize) -> bool {
        let target = target.min(MAX_SPARES);
        if target == 0 || self.ready.len() >= target || self.refill_in_flight {
            return false;
        }
        self.refill_in_flight = true;
        true
    }

    fn clear_in_flight(&mut self) {
        self.refill_in_flight = false;
    }

    fn install(&mut self, item: T, max_spares: usize) -> Result<(), T> {
        let cap = max_spares.min(MAX_SPARES);
        if cap == 0 || self.ready.len() >= cap {
            return Err(item);
        }
        self.ready.push(item);
        Ok(())
    }

    fn trim_to(&mut self, keep: usize) -> Vec<T> {
        let mut removed = Vec::new();
        while self.ready.len() > keep {
            if let Some(item) = self.ready.pop() {
                removed.push(item);
            }
        }
        removed
    }

    fn release_all(&mut self) -> Vec<T> {
        std::mem::take(&mut self.ready)
    }

    fn ready_len(&self) -> usize {
        self.ready.len()
    }
}

/// One freshly created, zeroed, persistently mapped `GPU_UPLOAD` spare buffer.
struct SpareBuffer {
    resource: ID3D12Resource,
    data: *mut u8,
    bytes: u64,
}

// SAFETY: `ID3D12Resource` is free-threaded in D3D12 and `data` is a persistently
// mapped process-wide virtual address valid for the lifetime of `resource`.
// Each `SpareBuffer` is owned exclusively by `CARDMAP_POOL` until moved out by `take`.
unsafe impl Send for SpareBuffer {}

struct LivePool(Mutex<SparePool<SpareBuffer>>);

// SAFETY: guarded by `Mutex`; contained `SpareBuffer` is `Send`.
unsafe impl Send for LivePool {}
unsafe impl Sync for LivePool {}

static CARDMAP_POOL: LivePool = LivePool(Mutex::new(SparePool::new()));
static PREWARMED: Once = Once::new();

/// Counters for `XIAOHU_CARDMAP_BUF_POOL`:
/// `[0]` hits, `[1]` misses (eligible request, pool empty), `[2]` skipped
/// (ineligible size or UAV), `[3]` refilled on bg workers, `[4]` trimmed/evicted.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const C_HITS: usize = 0;
const C_MISSES: usize = 1;
const C_SKIPPED: usize = 2;
const C_REFILLED: usize = 3;
const C_TRIMMED: usize = 4;

/// Idempotent one-time prewarm at device creation when `XIAOHU_CARDMAP_BUF_POOL`
/// is active and the adapter supports `D3D12_HEAP_TYPE_GPU_UPLOAD`.
pub(crate) fn prewarm_once(device: &ID3D12Device) {
    if !is_active() {
        return;
    }
    PREWARMED.call_once(|| {
        let requested = {
            let mut pool = CARDMAP_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
            pool.request_refill(MAX_SPARES)
        };
        if requested && !crate::alloc_bg::enqueue_cardmap_buf_refill(device.clone()) {
            CARDMAP_POOL
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_in_flight();
        }
    });
}

/// Attempts to take a ready pre-mapped `GPU_UPLOAD` spare buffer for a request
/// of `(size, uav)`. Returns `None` on ineligible requests or empty-pool misses
/// so the caller falls back immediately to synchronous `CreateCommittedResource`.
pub(crate) fn take(
    device: &ID3D12Device,
    size: u64,
    uav: bool,
) -> Option<(ID3D12Resource, *mut u8, u64)> {
    if !is_active() {
        return None;
    }
    if size_class_for(size, uav).is_none() {
        COUNTS[C_SKIPPED].fetch_add(1, Relaxed);
        return None;
    }
    let now = crate::host::now_ms();
    let target = if crate::cardmem::trim_pressure() || crate::cardmem::low_reserve() {
        0
    } else {
        MAX_SPARES
    };
    let outcome = {
        let mut pool = CARDMAP_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
        pool.take(size, uav, target, now)
    };
    let (taken, enqueue_refill) = match outcome {
        TakeOutcome::Ineligible => {
            COUNTS[C_SKIPPED].fetch_add(1, Relaxed);
            return None;
        }
        TakeOutcome::Hit { item, enqueue_refill } => {
            COUNTS[C_HITS].fetch_add(1, Relaxed);
            (Some((item.resource, item.data, item.bytes)), enqueue_refill)
        }
        TakeOutcome::Miss { enqueue_refill } => {
            COUNTS[C_MISSES].fetch_add(1, Relaxed);
            (None, enqueue_refill)
        }
    };
    if enqueue_refill && !crate::alloc_bg::enqueue_cardmap_buf_refill(device.clone()) {
        CARDMAP_POOL
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear_in_flight();
    }
    taken
}

/// Creates ready `32 MiB` `GPU_UPLOAD` spare buffer(s) on the `alloc_bg` worker
/// lane outside `CARDMAP_POOL`'s lock while VRAM headroom is comfortable.
pub(crate) fn refill_from_bg(device: &ID3D12Device) -> usize {
    struct ClearInFlight;
    impl Drop for ClearInFlight {
        fn drop(&mut self) {
            CARDMAP_POOL
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_in_flight();
        }
    }
    let _clear = ClearInFlight;

    if !is_active() {
        return 0;
    }

    let reported_heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: SPARE_SIZE_BYTES,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };

    let mut created = 0usize;
    loop {
        let current_ready = {
            let pool = CARDMAP_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
            pool.ready_len()
        };
        if !can_refill_one(current_ready, sample_headroom()) {
            break;
        }
        let Some(reservation) =
            crate::admission::begin_committed_buffer(crate::hostmem::Place::Card, SPARE_SIZE_BYTES)
        else {
            break;
        };

        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: free-threaded committed GPU_UPLOAD buffer creation and persistent Map on bg worker.
        let made = unsafe {
            let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::BufCommitCardMap);
            device
                .CreateCommittedResource(
                    &reported_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    b.Map(0, None, Some(&mut data))
                })
        };

        match made {
            Ok(()) => {
                let Some(resource) = buffer else {
                    drop(reservation);
                    break;
                };
                reservation.commit();
                crate::hostmem::committed(crate::hostmem::Pool::Upload, &reported_heap, &resource);
                crate::residency::set_resource(
                    device,
                    &resource,
                    crate::residency::Priority::Elevated,
                );
                let spare = SpareBuffer {
                    resource,
                    data: data.cast(),
                    bytes: SPARE_SIZE_BYTES,
                };
                let overflow = {
                    let mut pool = CARDMAP_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
                    pool.install(spare, MAX_SPARES).err()
                };
                if let Some(extra) = overflow {
                    drop(extra);
                    break;
                }
                created += 1;
                COUNTS[C_REFILLED].fetch_add(1, Relaxed);
            }
            Err(e) => {
                drop(reservation);
                tracing::debug!(
                    error = %e,
                    bytes = SPARE_SIZE_BYTES,
                    "cardmap_pool: background GPU_UPLOAD spare creation failed"
                );
                break;
            }
        }
    }
    created
}

/// Trims idle or pressure-evicted `GPU_UPLOAD` spares during 1 Hz `Host::sweep`,
/// offloading COM teardown to `xiaohu-drop`.
pub(crate) fn trim_spares(now_ms: u64, under_pressure: bool) -> (usize, u64) {
    if !is_active() {
        return (0, 0);
    }
    if CARDMAP_POOL
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ready_len()
        == 0
    {
        return (0, 0);
    }
    let h = sample_headroom();
    let (removed, removed_bytes) = {
        let mut pool = CARDMAP_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
        if pool.ready_len() == 0 {
            return (0, 0);
        }
        let idle_ms = if pool.last_take_ms == 0 {
            0
        } else {
            now_ms.saturating_sub(pool.last_take_ms)
        };
        let keep = trim_keep_count(h, under_pressure, idle_ms);
        let removed = pool.trim_to(keep);
        let bytes: u64 = removed.iter().map(|b| b.bytes).sum();
        (removed, bytes)
    };
    let n = removed.len();
    if n > 0 {
        COUNTS[C_TRIMMED].fetch_add(n as u64, Relaxed);
        crate::host::drop_later(removed);
        if under_pressure || h.trim_pressure || h.low_reserve {
            crate::cardmem::note_watermark_saved(
                crate::cardmem::WatermarkConsumer::Heaps,
                removed_bytes,
            );
        }
    }
    (n, removed_bytes)
}

/// Immediately releases every ready spare buffer (called by `heaps::trim_idle_card_spares`
/// and `heaps::release_empty_spares` / `vram_governor` under memory pressure).
pub(crate) fn release_all_spares() -> (usize, u64) {
    if !is_active() {
        return (0, 0);
    }
    let removed = {
        let mut pool = CARDMAP_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
        pool.release_all()
    };
    let n = removed.len();
    let bytes: u64 = removed.iter().map(|b| b.bytes).sum();
    if n > 0 {
        COUNTS[C_TRIMMED].fetch_add(n as u64, Relaxed);
        if crate::perf_flags::defer_empty_drops() {
            crate::host::release_later(crate::host::DeferredDropKind::Heap, removed, bytes);
        } else {
            drop(removed);
        }
    }
    (n, bytes)
}

fn format_status_line(
    d_hits: u64,
    d_misses: u64,
    d_skipped: u64,
    total_hits: u64,
    total_misses: u64,
    total_skipped: u64,
    total_refilled: u64,
    total_trimmed: u64,
    ready: usize,
) -> String {
    let ready_mb = (ready as u64).saturating_mul(SPARE_SIZE_BYTES) >> 20;
    format!(
        "  cardmap buffer pool (XIAOHU_CARDMAP_BUF_POOL): +{d_hits} hits (+{d_misses} misses, +{d_skipped} skipped) \
         since last line; total {total_hits} hits, {total_misses} misses, {total_skipped} skipped, \
         {total_refilled} refilled, {total_trimmed} trimmed; ready={ready} ({ready_mb} MiB)"
    )
}

/// Emits one 5-second status line when `XIAOHU_CARDMAP_BUF_POOL` is active.
/// Silent when off.
pub(crate) fn status_line() {
    if !is_active() {
        return;
    }
    static PREV: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let hits = COUNTS[C_HITS].load(Relaxed);
    let misses = COUNTS[C_MISSES].load(Relaxed);
    let skipped = COUNTS[C_SKIPPED].load(Relaxed);
    let refilled = COUNTS[C_REFILLED].load(Relaxed);
    let trimmed = COUNTS[C_TRIMMED].load(Relaxed);
    let ready = CARDMAP_POOL
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ready_len();
    let (d_hits, d_misses, d_skipped) = {
        let mut p = PREV.lock().unwrap_or_else(|e| e.into_inner());
        let dh = hits.saturating_sub(p[0]);
        let dm = misses.saturating_sub(p[1]);
        let ds = skipped.saturating_sub(p[2]);
        *p = [hits, misses, skipped];
        (dh, dm, ds)
    };
    tracing::info!(
        "{}",
        format_status_line(
            d_hits,
            d_misses,
            d_skipped,
            hits,
            misses,
            skipped,
            refilled,
            trimmed,
            ready,
        )
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    #[test]
    fn size_class_matches_16_to_32_mib_non_uav_only() {
        // Below 16 MiB (scratch chunks 256 KiB / 1 MiB / 4 MiB, 8 MiB tables) -> None.
        for small in [0, 1, 64 << 10, 256 << 10, MIB, 4 * MIB, 8 * MIB, MIN_FIT_BYTES - 1] {
            assert_eq!(size_class_for(small, false), None, "size {small} should skip");
        }
        // 16 MiB..=32 MiB non-UAV (32 MiB staging arenas, 16..32 MiB own uploads) -> 32 MiB.
        for fit in [MIN_FIT_BYTES, 20 * MIB, 24 * MIB, SPARE_SIZE_BYTES] {
            assert_eq!(
                size_class_for(fit, false),
                Some(SPARE_SIZE_BYTES),
                "size {fit} should fit 32 MiB class"
            );
        }
        // Oversized (> 32 MiB, e.g. 64 MiB or 174 MiB one-shot upload) -> None.
        for large in [SPARE_SIZE_BYTES + 1, 48 * MIB, 64 * MIB, 174 * MIB, u64::MAX] {
            assert_eq!(size_class_for(large, false), None, "size {large} should skip");
        }
        // UAV requests always fall back to synchronous path.
        assert_eq!(size_class_for(SPARE_SIZE_BYTES, true), None);
        assert_eq!(size_class_for(MIN_FIT_BYTES, true), None);
    }

    #[test]
    fn refill_headroom_gating_respects_reserves_cardmem_and_max_spares() {
        let comfortable = HeadroomState {
            figures: Some((11 * GIB, 7 * GIB)),
            trim_pressure: false,
            low_reserve: false,
            may_grow: true,
            may_place: true,
        };
        assert!(can_refill_one(0, comfortable));
        assert!(can_refill_one(1, comfortable));
        // Never exceeds MAX_SPARES (2).
        assert!(!can_refill_one(MAX_SPARES, comfortable));
        assert!(!can_refill_one(MAX_SPARES + 1, comfortable));

        // Any cardmem pressure or budget refusal stops all refills immediately.
        assert!(!can_refill_one(0, HeadroomState { trim_pressure: true, ..comfortable }));
        assert!(!can_refill_one(0, HeadroomState { low_reserve: true, ..comfortable }));
        assert!(!can_refill_one(0, HeadroomState { may_grow: false, ..comfortable }));
        assert!(!can_refill_one(0, HeadroomState { may_place: false, ..comfortable }));

        // Headroom between 512 MiB + 32 MiB and 1 GiB + 32 MiB: allows 1st spare, blocks 2nd.
        let mid_headroom = HeadroomState {
            figures: Some((11 * GIB, 10 * GIB + 256 * MIB)),
            ..comfortable
        };
        assert!(can_refill_one(0, mid_headroom));
        assert!(!can_refill_one(1, mid_headroom));

        // Headroom below 512 MiB + 32 MiB: blocks even the 1st spare.
        let tight = HeadroomState {
            figures: Some((11 * GIB, 10 * GIB + 500 * MIB)),
            ..comfortable
        };
        assert!(!can_refill_one(0, tight));

        // Zero budget or overflow fails closed.
        assert!(!can_refill_one(0, HeadroomState { figures: Some((0, 0)), ..comfortable }));
        assert!(!can_refill_one(
            0,
            HeadroomState { figures: Some((12 * GIB, u64::MAX)), ..comfortable }
        ));

        // Before first DXGI sample: allow only 1 conservative prewarm spare.
        let pre_sample = HeadroomState { figures: None, ..comfortable };
        assert!(can_refill_one(0, pre_sample));
        assert!(!can_refill_one(1, pre_sample));
    }

    #[test]
    fn trim_policy_drops_to_zero_under_pressure_and_one_when_idle() {
        let comfortable = HeadroomState {
            figures: Some((11 * GIB, 7 * GIB)),
            trim_pressure: false,
            low_reserve: false,
            may_grow: true,
            may_place: true,
        };
        // Active with ample headroom: keep 2.
        assert_eq!(trim_keep_count(comfortable, false, 0), 2);
        assert_eq!(trim_keep_count(comfortable, false, SPARE_IDLE_MS - 1), 2);
        // Idle >= 60 s: step down from 2 -> 1 (32 MiB).
        assert_eq!(trim_keep_count(comfortable, false, SPARE_IDLE_MS), 1);

        // Any pressure signal drops immediately to 0.
        assert_eq!(trim_keep_count(comfortable, true, 0), 0);
        assert_eq!(
            trim_keep_count(HeadroomState { trim_pressure: true, ..comfortable }, false, 0),
            0
        );
        assert_eq!(
            trim_keep_count(HeadroomState { low_reserve: true, ..comfortable }, false, 0),
            0
        );

        // Headroom between 512 MiB and 1 GiB caps at 1 even while active.
        let mid = HeadroomState {
            figures: Some((11 * GIB, 10 * GIB + 256 * MIB)),
            ..comfortable
        };
        assert_eq!(trim_keep_count(mid, false, 0), 1);

        // Headroom below 512 MiB evicts all spares to 0.
        let low = HeadroomState {
            figures: Some((11 * GIB, 10 * GIB + 600 * MIB)),
            ..comfortable
        };
        assert_eq!(trim_keep_count(low, false, 0), 0);
    }

    #[test]
    fn spare_pool_state_machine_handles_hits_misses_dedup_overflow_and_trim() {
        let mut pool: SparePool<u32> = SparePool::new();
        assert_eq!(pool.ready_len(), 0);

        // Ineligible request does not arm refill.
        assert_eq!(
            pool.take(4 * MIB, false, MAX_SPARES, 100),
            TakeOutcome::Ineligible
        );
        assert_eq!(
            pool.take(SPARE_SIZE_BYTES, true, MAX_SPARES, 100),
            TakeOutcome::Ineligible
        );

        // Eligible miss on empty pool arms refill once (deduplicated until cleared).
        assert_eq!(
            pool.take(SPARE_SIZE_BYTES, false, MAX_SPARES, 200),
            TakeOutcome::Miss { enqueue_refill: true }
        );
        assert_eq!(
            pool.take(SPARE_SIZE_BYTES, false, MAX_SPARES, 201),
            TakeOutcome::Miss { enqueue_refill: false }
        );

        // Install up to MAX_SPARES (2); 3rd is rejected as overflow.
        assert_eq!(pool.install(10, MAX_SPARES), Ok(()));
        assert_eq!(pool.install(20, MAX_SPARES), Ok(()));
        assert_eq!(pool.install(30, MAX_SPARES), Err(30));
        assert_eq!(pool.ready_len(), 2);
        pool.clear_in_flight();

        // Take 1st spare -> Hit + arms bg refill; take 2nd -> Hit (refill already in flight).
        assert_eq!(
            pool.take(SPARE_SIZE_BYTES, false, MAX_SPARES, 300),
            TakeOutcome::Hit { item: 20, enqueue_refill: true }
        );
        assert_eq!(
            pool.take(24 * MIB, false, MAX_SPARES, 301),
            TakeOutcome::Hit { item: 10, enqueue_refill: false }
        );
        assert_eq!(pool.ready_len(), 0);

        // Refill, trim to 1, then release_all.
        assert_eq!(pool.install(40, MAX_SPARES), Ok(()));
        assert_eq!(pool.install(50, MAX_SPARES), Ok(()));
        assert_eq!(pool.trim_to(1), vec![50]);
        assert_eq!(pool.ready_len(), 1);
        assert_eq!(pool.release_all(), vec![40]);
        assert_eq!(pool.ready_len(), 0);
    }

    #[test]
    fn status_line_formats_hits_misses_skipped_and_ready_mb() {
        let line = format_status_line(3, 1, 7, 15, 2, 40, 17, 1, 2);
        assert!(line.contains("XIAOHU_CARDMAP_BUF_POOL"));
        assert!(line.contains("+3 hits (+1 misses, +7 skipped)"));
        assert!(line.contains("total 15 hits, 2 misses, 40 skipped, 17 refilled, 1 trimmed"));
        assert!(line.contains("ready=2 (64 MiB)"));
    }
}
