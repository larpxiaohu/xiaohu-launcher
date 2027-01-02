//! The sun's tiled shadow rasterization (`CS_ShadowRenderTiled*`) on a dedicated sixth compute queue
//! (`XIAOHU_NATIVE_PC_SUN_TILED_QUEUE=1`, `sun_tiled_queue` among the parts that take turns; on by itself via `SAVINGS`).
//!
//! Across day/rain/interior/tunnel scenes, all 18 contiguous `CS_ShadowRenderTiled*` indirect dispatches
//! (including both full-res and checkerboard `CB` variants via `sun_chequered`) write only three UAVs
//! (tile-cost buffer, tinted shadow output, primary tiled shadow mask), which are not read until
//! `CS_ShadowRevealTilesInitial` 453–569 compute-only commands later (zero draws, zero write hazards).
//! Moving those 18 dispatches onto a sixth compute queue lets them overlap ~2.1–3.5 ms of GI/probe compute
//! on the graphics queue without deadlocking the title's four parked compute queues.
//!
//! Eligible on NVIDIA RTX 30, 40, and 50 (>= 10 GB) with ray tracing on, under Windows, and not after a lost card
//! (same card/VRAM guards as `SECOND_QUEUE`). Supports live per-frame turns (`XIAOHU_NATIVE_PC_PARTS=sun_tiled_queue,nothing:60`).
//! Any queue wait is bounded (`Submission::check_sixth_timeout`, 500 ms CPU fence fallback) so a stalled sixth
//! queue can never hang the graphics queue.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::d3d::err;
use crate::engine::parts::SUN_TILED_QUEUE;

const NVIDIA: u32 = 0x10de;
const LEAST_MB: u64 = 9_500;
/// Ring of in-flight GPU timestamp slots (well above max frames in flight).
const SLOTS: usize = 32;

/// True once the sixth queue and its timestamp heaps are live for this run.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Set on any runtime error or bounded timeout: routes back to the graphics queue for the rest of the run.
static STOPPED: AtomicBool = AtomicBool::new(false);
/// Monotonic frame-block id (starts at 1; 0 means none).
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// Latest active block id awaiting its `CS_ShadowRevealTiles*` join timestamp.
static ACTIVE_SLOT: AtomicU64 = AtomicU64::new(0);

struct Counters {
    frames: AtomicU64,
    dispatches: AtomicU64,
    joined_reveal: AtomicU64,
    joined_fallback: AtomicU64,
    timeouts: AtomicU64,
}

static COUNTS: Counters = Counters {
    frames: AtomicU64::new(0),
    dispatches: AtomicU64::new(0),
    joined_reveal: AtomicU64::new(0),
    joined_fallback: AtomicU64::new(0),
    timeouts: AtomicU64::new(0),
};

/// Dedicated GPU timestamp storage (separate readback buffers for graphics and compute queues so
/// concurrent queues never write the same D3D12 resource).
struct Timing {
    compute_heap: ID3D12QueryHeap,
    _compute_buf: ID3D12Resource,
    compute_ptr: usize,
    graphics_heap: ID3D12QueryHeap,
    _graphics_buf: ID3D12Resource,
    graphics_ptr: usize,
    /// Ticks per millisecond on each queue.
    rate_g: f64,
    rate_c: f64,
    /// Last block id stamped into each slot's split/join/compute queries, for race-free pairing.
    split_id: [AtomicU64; SLOTS],
    join_id: [AtomicU64; SLOTS],
    compute_id: [AtomicU64; SLOTS],
    sums: Mutex<Sums>,
}

// SAFETY: D3D12 objects are free-threaded; each slot is only read after its queue fence lands.
unsafe impl Send for Timing {}
// SAFETY: as above.
unsafe impl Sync for Timing {}

#[derive(Default)]
struct Sums {
    compute_frames: u64,
    compute_ticks: u64,
    overlap_frames: u64,
    beside_ticks: u64,
    overlap_ticks: u64,
    wait_ticks: u64,
}

static TIMING: OnceLock<Timing> = OnceLock::new();

/// Whether this PC's card and runtime flags allow the sixth queue (RTX 30/40/50 >= 10 GB, rays on, Windows, clean).
fn eligible(rtx_30_40_50: bool, card: Option<(u32, u64)>, rays_wanted: bool, wine: bool, lost: bool, near: bool, aliasing: bool) -> Result<(), &'static str> {
    if wine {
        return Err("not under Wine");
    }
    if !rays_wanted {
        return Err("with ray tracing on alone");
    }
    if lost {
        return Err("the card was lost while compute ran beside draws in this version");
    }
    if near || aliasing {
        return Err("requires shared layouts without single-queue-only near layouts or target aliasing");
    }
    let ok_card = rtx_30_40_50 && card.is_some_and(|(maker, mb)| maker == NVIDIA && mb >= LEAST_MB);
    if !ok_card {
        return Err("for RTX 30, 40 and 50 cards with 10 GB or more alone");
    }
    Ok(())
}

/// Checks whether `SUN_TILED_QUEUE` is requested and this PC is eligible to create the sixth queue.
pub(super) fn wanted_and_eligible() -> bool {
    if !SUN_TILED_QUEUE.wanted() {
        return false;
    }
    let name = super::card_to_be().map(|(_, name, _)| name).unwrap_or_default();
    let rtx_30_40_50 = super::is_rtx_30(&name) || super::is_rtx_40_or_50(&name);
    let card = super::first_card();
    let rays_wanted = super::rays_and_pictures_wanted()[0];
    let wine = crate::panels::on_wine();
    let lost = super::lost_lately() || crate::settings::was_lost_beside_draws();
    let near = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_RENDER_NEAR");
    let aliasing = xiaohu_native_core::switch::on("XIAOHU_NATIVE_TARGET_ALIASING");
    match eligible(rtx_30_40_50, card, rays_wanted, wine, lost, near, aliasing) {
        Ok(()) => true,
        Err(why) => {
            SUN_TILED_QUEUE.is_not(why);
            false
        }
    }
}

fn make_query_pair(device: &ID3D12Device) -> Result<(ID3D12QueryHeap, ID3D12Resource, usize), String> {
    let count = (SLOTS * 2) as u32;
    let qdesc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: count, NodeMask: 0 };
    let hprops = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let bdesc = super::space::buffer_desc(u64::from(count) * 8, D3D12_RESOURCE_FLAG_NONE);
    // SAFETY: plain D3D12 creations; readback buffer stays mapped for the lifetime of `Timing`.
    unsafe {
        let mut heap: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(&qdesc, &mut heap).map_err(err("sixth-queue timestamps"))?;
        let heap = heap.ok_or("no sixth-queue timestamp heap")?;
        let mut buf: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(&hprops, D3D12_HEAP_FLAG_NONE, &bdesc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut buf)
            .map_err(err("sixth-queue timestamp buffer"))?;
        let buf = buf.ok_or("no sixth-queue timestamp buffer")?;
        let mut ptr = std::ptr::null_mut();
        buf.Map(0, None, Some(&mut ptr)).map_err(err("sixth-queue timestamp map"))?;
        Ok((heap, buf, ptr as usize))
    }
}

/// Initializes timestamp telemetry and activates the part once the sixth queue has been created.
pub(super) fn init(device: &ID3D12Device, graphics: &ID3D12CommandQueue, sixth: &ID3D12CommandQueue) {
    // SAFETY: plain timestamp-frequency queries on live queues.
    let rate_g = unsafe { graphics.GetTimestampFrequency() }.map_or(0.0, |r| r as f64 / 1000.0);
    let rate_c = unsafe { sixth.GetTimestampFrequency() }.map_or(0.0, |r| r as f64 / 1000.0);
    if rate_g > 0.0 && rate_c > 0.0 {
        match make_query_pair(device).and_then(|c| make_query_pair(device).map(|g| (c, g))) {
            Ok(((compute_heap, _compute_buf, compute_ptr), (graphics_heap, _graphics_buf, graphics_ptr))) => {
                let _ = TIMING.set(Timing {
                    compute_heap,
                    _compute_buf,
                    compute_ptr,
                    graphics_heap,
                    _graphics_buf,
                    graphics_ptr,
                    rate_g,
                    rate_c,
                    split_id: [const { AtomicU64::new(0) }; SLOTS],
                    join_id: [const { AtomicU64::new(0) }; SLOTS],
                    compute_id: [const { AtomicU64::new(0) }; SLOTS],
                    sums: Mutex::new(Sums::default()),
                });
            }
            Err(why) => tracing::warn!("sun's tiled shadows on 6th queue: timing disabled: {why}"),
        }
    }
    ACTIVE.store(true, Release);
    SUN_TILED_QUEUE.is_there("the sun's tiled shadows run on a sixth compute queue beside GI/probes (RTX 30/40/50 >= 10 GB, rays on)");
}

/// Whether the sixth queue is active and has not been stopped by a fault or timeout.
#[inline]
pub(crate) fn is_active() -> bool {
    ACTIVE.load(Acquire) && !STOPPED.load(Relaxed)
}

/// Whether the current frame should route `CS_ShadowRenderTiled*` onto the sixth queue (supports live turns and rays-on gate).
#[inline]
pub(super) fn runs(rays_on: bool) -> bool {
    is_active() && rays_on && SUN_TILED_QUEUE.works()
}

/// Permanently falls back to the graphics queue for the rest of this run.
pub(super) fn stops(why: &str) {
    if ACTIVE.load(Acquire) && !STOPPED.swap(true, Relaxed) {
        tracing::warn!("sun's tiled shadows on 6th queue: {why}: falling back to the graphics queue for this run (XIAOHU_NATIVE_PC_SUN_TILED_QUEUE=0: from the start)");
    }
}

/// Matches all 18 tiled sun-shadow shaders (full-res, checkerboard `CB`, `Alpha`, `Hair`, `Misc`, `PPPC`, including `sun_every_other` / `sun_chequered`).
#[inline]
pub(super) fn is_tiled(title: &str) -> bool {
    title.starts_with("CS_ShadowRenderTiled")
}

/// Matches the first consumer of the tiled sun-shadow outputs (`CS_ShadowRevealTilesInitial`).
#[inline]
pub(super) fn is_reveal(title: &str) -> bool {
    title.starts_with("CS_ShadowRevealTiles")
}

/// Allocates a new slot id for one frame's tiled-shadow block on the sixth queue.
pub(super) fn begin_frame() -> u64 {
    let id = NEXT_ID.fetch_add(1, AcqRel);
    ACTIVE_SLOT.store(id, Release);
    COUNTS.frames.fetch_add(1, Relaxed);
    id
}

/// Returns the latest active slot id awaiting its reveal join, if any.
#[inline]
pub(super) fn active_slot() -> Option<u64> {
    let id = ACTIVE_SLOT.load(Acquire);
    (id != 0).then_some(id)
}

/// Clears `ACTIVE_SLOT` if it still holds `id` (used when joining without an open list or cancelling an empty block).
#[inline]
pub(super) fn clear_active_slot(id: u64) {
    let _ = ACTIVE_SLOT.compare_exchange(id, 0, AcqRel, Relaxed);
}

#[inline]
pub(super) fn note_dispatch() {
    COUNTS.dispatches.fetch_add(1, Relaxed);
}

#[inline]
pub(super) fn note_joined(fallback: bool) {
    if fallback {
        COUNTS.joined_fallback.fetch_add(1, Relaxed);
    } else {
        COUNTS.joined_reveal.fetch_add(1, Relaxed);
    }
}

#[inline]
pub(super) fn note_timeout() {
    COUNTS.timeouts.fetch_add(1, Relaxed);
}

/// Records the graphics-queue split timestamp right before closing the pre-tiled list.
///
/// # Safety
/// `list` is an open graphics command list.
pub(super) unsafe fn mark_graphics_split(list: &ID3D12GraphicsCommandList7, id: u64) {
    let Some(t) = TIMING.get() else { return };
    let slot = (id as usize) % SLOTS;
    let q = (slot * 2) as u32;
    t.split_id[slot].store(id, Release);
    // SAFETY: valid query index and mapped readback buffer owned by `Timing`.
    unsafe {
        list.EndQuery(&t.graphics_heap, D3D12_QUERY_TYPE_TIMESTAMP, q);
        list.ResolveQueryData(&t.graphics_heap, D3D12_QUERY_TYPE_TIMESTAMP, q, 1, &t._graphics_buf, u64::from(q) * 8);
    }
}

/// Records the graphics-queue join timestamp right before closing the last concurrent GI/probe list.
///
/// # Safety
/// `list` is an open graphics command list.
pub(super) unsafe fn mark_graphics_join(list: &ID3D12GraphicsCommandList7, id: u64) {
    let _ = ACTIVE_SLOT.compare_exchange(id, 0, AcqRel, Relaxed);
    let Some(t) = TIMING.get() else { return };
    let slot = (id as usize) % SLOTS;
    let q = (slot * 2 + 1) as u32;
    t.join_id[slot].store(id, Release);
    // SAFETY: valid query index and mapped readback buffer owned by `Timing`.
    unsafe {
        list.EndQuery(&t.graphics_heap, D3D12_QUERY_TYPE_TIMESTAMP, q);
        list.ResolveQueryData(&t.graphics_heap, D3D12_QUERY_TYPE_TIMESTAMP, q, 1, &t._graphics_buf, u64::from(q) * 8);
    }
}

/// Records the start timestamp on the sixth compute queue list.
///
/// # Safety
/// `list` is an open compute command list.
pub(super) unsafe fn mark_compute_begin(list: &ID3D12GraphicsCommandList7, id: u64) {
    let Some(t) = TIMING.get() else { return };
    let slot = (id as usize) % SLOTS;
    let q = (slot * 2) as u32;
    // SAFETY: valid query index in `compute_heap`.
    unsafe {
        list.EndQuery(&t.compute_heap, D3D12_QUERY_TYPE_TIMESTAMP, q);
    }
}

/// Records and resolves the end timestamp on the sixth compute queue list.
///
/// # Safety
/// `list` is an open compute command list.
pub(super) unsafe fn mark_compute_end(list: &ID3D12GraphicsCommandList7, id: u64) {
    let Some(t) = TIMING.get() else { return };
    let slot = (id as usize) % SLOTS;
    let q = (slot * 2) as u32;
    t.compute_id[slot].store(id, Release);
    // SAFETY: valid query indices and mapped readback buffer owned by `Timing`.
    unsafe {
        list.EndQuery(&t.compute_heap, D3D12_QUERY_TYPE_TIMESTAMP, q + 1);
        list.ResolveQueryData(&t.compute_heap, D3D12_QUERY_TYPE_TIMESTAMP, q, 2, &t._compute_buf, u64::from(q) * 8);
    }
}

/// Computes `(tiled_ticks, beside_ticks, overlap_ticks, wait_ticks)` from `[c0, c1]` and `[g0, g1]`.
fn interval_stats(c: [u64; 2], g: [u64; 2]) -> Option<[u64; 4]> {
    if c[1] <= c[0] || g[1] <= g[0] {
        return None;
    }
    let tiled = c[1] - c[0];
    let beside = g[1] - g[0];
    let overlap = c[1].min(g[1]).saturating_sub(c[0].max(g[0]));
    let wait = c[1].saturating_sub(g[1]);
    Some([tiled, beside, overlap, wait])
}

/// Called from `Submission::land()` after the sixth queue's fence has completed for `id`.
pub(super) fn compute_landed(id: u64) {
    let Some(t) = TIMING.get() else { return };
    if id == 0 || STOPPED.load(Acquire) {
        return;
    }
    let slot = (id as usize) % SLOTS;
    if t.compute_id[slot].load(Acquire) != id {
        return;
    }
    // SAFETY: the sixth queue fence has completed, so these two u64s are written and visible.
    let [c0, c1] = unsafe { *(t.compute_ptr as *const [u64; 2]).add(slot) };
    if c1 > c0 {
        let mut s = t.sums.lock().unwrap_or_else(|e| e.into_inner());
        s.compute_frames += 1;
        s.compute_ticks += c1 - c0;
    }
}

/// Called from `Submission::land()` after the graphics batch carrying `JoinBeside(id)` has completed.
pub(super) fn graphics_joined_landed(id: u64) {
    let Some(t) = TIMING.get() else { return };
    if id == 0 || STOPPED.load(Acquire) || (t.rate_g - t.rate_c).abs() > 1e-3 {
        return;
    }
    let slot = (id as usize) % SLOTS;
    if t.split_id[slot].load(Acquire) != id || t.join_id[slot].load(Acquire) != id || t.compute_id[slot].load(Acquire) != id {
        return;
    }
    // SAFETY: both the graphics join batch and the sixth-queue fence it waited on have completed.
    let c = unsafe { *(t.compute_ptr as *const [u64; 2]).add(slot) };
    let g = unsafe { *(t.graphics_ptr as *const [u64; 2]).add(slot) };
    if let Some([_, beside, overlap, wait]) = interval_stats(c, g) {
        let mut s = t.sums.lock().unwrap_or_else(|e| e.into_inner());
        s.overlap_frames += 1;
        s.beside_ticks += beside;
        s.overlap_ticks += overlap;
        s.wait_ticks += wait;
    }
}

/// Periodic log line: how often tiled shadows ran on the sixth queue, and how long they ran beside GI/probes.
pub(super) fn line() -> Option<String> {
    let frames = COUNTS.frames.swap(0, Relaxed);
    let dispatches = COUNTS.dispatches.swap(0, Relaxed);
    let reveal = COUNTS.joined_reveal.swap(0, Relaxed);
    let fallback = COUNTS.joined_fallback.swap(0, Relaxed);
    let timeouts = COUNTS.timeouts.swap(0, Relaxed);
    let timing = TIMING.get().map(|t| {
        let s = std::mem::take(&mut *t.sums.lock().unwrap_or_else(|e| e.into_inner()));
        (s, t.rate_c, t.rate_g)
    });
    format_line(frames, dispatches, reveal, fallback, timeouts, timing)
}

fn format_line(frames: u64, dispatches: u64, reveal: u64, fallback: u64, timeouts: u64, timing: Option<(Sums, f64, f64)>) -> Option<String> {
    if frames == 0 && timeouts == 0 {
        return None;
    }
    let mut text = format!(
        "the sun's tiled shadows on 6th queue: {frames} frames ({dispatches} dispatches, {reveal} joined at reveal, {fallback} fallback, {timeouts} timed out)"
    );
    if let Some((s, rate_c, rate_g)) = timing {
        if s.compute_frames > 0 && rate_c > 0.0 {
            let tiled_ms = s.compute_ticks as f64 / rate_c / s.compute_frames as f64;
            if s.overlap_frames > 0 && rate_g > 0.0 {
                let beside_ms = s.beside_ticks as f64 / rate_g / s.overlap_frames as f64;
                let overlap_ms = s.overlap_ticks as f64 / rate_g / s.overlap_frames as f64;
                let wait_ms = s.wait_ticks as f64 / rate_g / s.overlap_frames as f64;
                text.push_str(&format!(
                    ", tiled {tiled_ms:.2} ms beside {beside_ms:.2} ms of GI/probes (overlap {overlap_ms:.2} ms, waited {wait_ms:.2} ms)"
                ));
            } else {
                text.push_str(&format!(", tiled {tiled_ms:.2} ms on 6th queue"));
            }
        }
    }
    text.push_str(" (XIAOHU_NATIVE_PC_SUN_TILED_QUEUE=0: graphics)");
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rtx_30_40_50_windows_clean_with_ten_gb_and_rays_is_eligible() {
        assert!(eligible(true, Some((NVIDIA, 12_010)), true, false, false, false, false).is_ok());
        assert!(eligible(true, Some((NVIDIA, 10_050)), true, false, false, false, false).is_ok());
        // RTX 40 8 GB, RTX 20 / GTX (`rtx_30_40_50 = false`), AMD, Intel, rays off, Wine, lost card, single-queue-only near/aliasing all rejected.
        for bad in [
            (true, Some((NVIDIA, 8_188)), true, false, false, false, false),
            (false, Some((NVIDIA, 24_000)), true, false, false, false, false),
            (true, Some((0x1002, 16_384)), true, false, false, false, false),
            (true, None, true, false, false, false, false),
            (true, Some((NVIDIA, 12_010)), false, false, false, false, false),
            (true, Some((NVIDIA, 12_010)), true, true, false, false, false),
            (true, Some((NVIDIA, 12_010)), true, false, true, false, false),
            (true, Some((NVIDIA, 12_010)), true, false, false, true, false),
            (true, Some((NVIDIA, 12_010)), true, false, false, false, true),
        ] {
            assert!(eligible(bad.0, bad.1, bad.2, bad.3, bad.4, bad.5, bad.6).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn matches_all_tiled_shadow_variants_including_chequered_and_reveal() {
        for yes in [
            "CS_ShadowRenderTiledCascades",
            "CS_ShadowRenderTiledMisc",
            "CS_ShadowRenderTiledCascadesCB",
            "CS_ShadowRenderTiledCascadesAlphaCB",
            "CS_ShadowRenderTiledMiscHairAlphaPPPC",
        ] {
            assert!(is_tiled(yes) && !is_reveal(yes), "{yes}");
        }
        assert!(is_reveal("CS_ShadowRevealTilesInitial") && !is_tiled("CS_ShadowRevealTilesInitial"));
        for no in ["CS_SetShadowMaskIndirectArgs", "CS_ShadowUnifiedClearRaster", "CS_RaytracingResolve", ""] {
            assert!(!is_tiled(no) && !is_reveal(no), "{no}");
        }
    }

    #[test]
    fn overlap_and_wait_math_and_log_line_are_exact() {
        // Full overlap inside GI/probes window: tiled 800, beside 3000, overlap 800, wait 0.
        assert_eq!(interval_stats([1050, 1850], [1000, 4000]), Some([800, 3000, 800, 0]));
        // Partial overlap with graphics waiting 200 ticks at join.
        assert_eq!(interval_stats([1000, 2200], [1000, 2000]), Some([1200, 1000, 1000, 200]));
        // Invalid/non-monotonic timestamps ignored.
        assert_eq!(interval_stats([2000, 2000], [1000, 3000]), None);
        assert_eq!(format_line(0, 0, 0, 0, 0, None), None);
        let sums = Sums { compute_frames: 100, compute_ticks: 78_000, overlap_frames: 100, beside_ticks: 291_000, overlap_ticks: 74_000, wait_ticks: 4_000 };
        let line = format_line(100, 1800, 100, 0, 0, Some((sums, 1000.0, 1000.0))).unwrap();
        assert!(line.starts_with("the sun's tiled shadows on 6th queue: 100 frames (1800 dispatches, 100 joined at reveal, 0 fallback, 0 timed out)"), "{line}");
        assert!(line.contains("tiled 0.78 ms beside 2.91 ms of GI/probes (overlap 0.74 ms, waited 0.04 ms)"), "{line}");
    }
}
