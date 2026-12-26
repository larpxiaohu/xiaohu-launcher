//! Opt-in shadows-only NVIDIA DLSS Ray Reconstruction
//! (`XIAOHU_DLSS_RR_SHADOWS=1` / `VICTORY_DLSS_RR_SHADOWS=1`, default OFF),
//! evaluated directly through NGX (`NVSDK_NGX_Feature_RayReconstruction = 13`)
//! at the title's upscaler dispatch (`ffxDispatch`).
//!
//! This module intentionally touches **ray-traced shadows only**:
//! - Zero reflection, glass, mirror, water, or SSR title patches.
//! - Zero reflection shader variants, zero added rays, zero reflection stores.
//! - Only the two verified RT shadow-mask denoiser bypass sites (`0x142_8187`,
//!   `0x142_81d4`) are applied at startup when active.
//! - Feeds NGX Ray Reconstruction only the opaque 6-MRT G-buffer guides
//!   (`DiffuseAlbedo`, `SpecularAlbedo`, `Normals + packed Roughness`) plus
//!   camera matrices, leaving `DLSSD.SpecularHitDistance = NULL` and
//!   `GBuffer.SpecularMvec = NULL`.
//!
//! Activation requires ALL of:
//! - `XIAOHU_DLSS_RR_SHADOWS=1` (or `VICTORY_DLSS_RR_SHADOWS=1`; default OFF),
//! - a discrete NVIDIA RTX GPU with NGX initialized,
//! - DLSS Super Resolution selected as the active upscaler,
//! - hardware ray tracing enabled (`hwrt_policy::decision().enabled`),
//! - NGX reporting `SuperSamplingDenoising.Available == 1` (and no driver update
//!   required), and
//! - card VRAM budget headroom at least `rr_need + 512 MiB` at turn-on.
//!
//! During play, if card VRAM headroom drops below `256 MiB`, Ray Reconstruction
//! latches itself off, frees its NGX feature and guide textures, logs one line,
//! and falls back cleanly to standard DLSS Super Resolution.
//!
//! When off, every hook is a single relaxed atomic check and the frame path is
//! byte-identical to standard DLSS Super Resolution.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::dlssfg::CameraMatrices;
use crate::host::{HostList, transition};
use crate::object::This;
use crate::resource::{self, Held};

/// File name of NVIDIA's Ray Reconstruction model DLL (downloaded via `Get-NVIDIA-DLSS.cmd`).
pub(crate) const DLSSD_MODEL_DLL: &str = "nvngx_dlssd.dll";

/// Default NGX Ray Reconstruction preset (`0` = `auto`, resolving to preset F on
/// current 580+ drivers; avoids dark moving-vehicle trails seen on preset E).
pub(crate) const RR_DEFAULT_PRESET: u32 = 0;

/// Resting D3D12 state of our converted guide textures (`NON_PIXEL_SHADER_RESOURCE | PIXEL_SHADER_RESOURCE`).
const GUIDE_REST_STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(0xC0);

/// Number of frames an observed G-buffer binding remains eligible across parallel
/// recording threads.
const FRESH_FRAMES: u64 = 12;

/// Maximum consecutive RR creation/evaluation failures before standing down to DLSS SR for the run.
const GIVE_UP_AFTER: u64 = 30;

/// Fallback N·V when camera axes are unavailable.
const FALLBACK_NOV: f32 = 0.5;

/// Shared shader-visible CBV/SRV/UAV descriptor ring capacity for guide conversion passes.
const DESCRIPTOR_RING_CAPACITY: u32 = 2048;

/// Required extra VRAM budget headroom above RR's own estimated footprint before turning RR on.
pub(crate) const VRAM_TURN_ON_MARGIN_BYTES: u64 = 512 << 20;

/// Minimum VRAM budget headroom during play; dropping below this immediately turns RR off.
pub(crate) const VRAM_PLAY_OFF_FLOOR_BYTES: u64 = 256 << 20;

/// Conservative baseline VRAM for NGX DLSS-RR neural weights and fixed working buffers (~200 MiB).
const NGX_RR_BASE_BYTES: u64 = 200 << 20;

/// Output-resolution scaling factor for NGX DLSS-RR working buffers (~24 bytes/output pixel:
/// ~47.5 MiB at 1080p, ~84 MiB at 1440p, ~190 MiB at 4K).
const NGX_RR_OUTPUT_BYTES_PER_PIXEL: u64 = 24;

/// Guide texture footprint: `3 x RGBA16F` = `24` bytes per render pixel (~12 MiB at 960x544).
const GUIDE_BYTES_PER_RENDER_PIXEL: u64 = 24;

/// Conservative startup RR VRAM floor used during `probe_ngx` before the title's render/output
/// extents are known (matches `960x544 -> 1920x1080` ~260 MiB).
const STARTUP_MIN_RR_NEED_BYTES: u64 = estimate_rr_vram_bytes([960, 544], [1920, 1080], None);

// ---------------------------------------------------------------------------
// Single switch parsing (`XIAOHU_DLSS_RR_SHADOWS`, default OFF)
// ---------------------------------------------------------------------------

/// Parses `XIAOHU_DLSS_RR_SHADOWS` / `VICTORY_DLSS_RR_SHADOWS` via the shared switch
/// reader (`XIAOHU_` wins over `VICTORY_`; default OFF).
pub(crate) fn parse_rr_shadows_switch_in(xiaohu: Option<&OsStr>, victory: Option<&OsStr>) -> bool {
    xiaohu_core::switch::asked_either_in(
        "XIAOHU_DLSS_RR_SHADOWS",
        xiaohu,
        "VICTORY_DLSS_RR_SHADOWS",
        victory,
    )
    .unwrap_or(false)
}

/// Whether the user asked for shadows-only DLSS Ray Reconstruction at startup
/// (`XIAOHU_DLSS_RR_SHADOWS=1`, default OFF).
pub fn switch_requested() -> bool {
    static REQUESTED: OnceLock<bool> = OnceLock::new();
    *REQUESTED.get_or_init(|| {
        parse_rr_shadows_switch_in(
            std::env::var_os("XIAOHU_DLSS_RR_SHADOWS").as_deref(),
            std::env::var_os("VICTORY_DLSS_RR_SHADOWS").as_deref(),
        )
    })
}

/// Active Ray Reconstruction render preset (`auto` = preset F on current drivers).
pub(crate) const fn active_rr_preset() -> u32 {
    RR_DEFAULT_PRESET
}

/// Human-readable label for a Ray Reconstruction render preset hint.
pub(crate) fn rr_preset_label(preset: u32) -> String {
    match preset {
        0 => "auto (F on current drivers)".to_owned(),
        1..=15 => char::from(b'A' + (preset - 1) as u8).to_string(),
        n => n.to_string(),
    }
}

/// Pure policy deciding whether the two shadow-mask denoiser bypass patches are active.
pub fn resolve_bypass_activation(
    rr_ready: bool,
    patches_applied: usize,
    patches_total: usize,
) -> bool {
    rr_ready && patches_total > 0 && patches_applied == patches_total
}

static BYPASS_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Records whether both verified shadow-mask denoiser bypass patches were applied at startup.
pub fn set_bypass_active(active: bool) {
    BYPASS_ACTIVE.store(active, Ordering::Release);
}

/// Whether the shadow-mask denoiser bypass patches are active.
#[inline(always)]
pub fn bypass_active() -> bool {
    BYPASS_ACTIVE.load(Ordering::Acquire) && hooks_active()
}

// ---------------------------------------------------------------------------
// Hard video-memory guard (turn-on: RR need + 512 MiB; in-play floor: 256 MiB)
// ---------------------------------------------------------------------------

/// Estimates total local VRAM needed by shadows-only RR:
/// `3 x RGBA16F` guide textures at `render` plus the larger of NGX's reported scratch
/// size (if queried) and our conservative DLSSD model + output-scaled estimate.
pub(crate) const fn estimate_rr_vram_bytes(
    render: [u32; 2],
    output: [u32; 2],
    ngx_reported_bytes: Option<u64>,
) -> u64 {
    let guide_bytes = (render[0] as u64)
        .saturating_mul(render[1] as u64)
        .saturating_mul(GUIDE_BYTES_PER_RENDER_PIXEL);
    let output_bytes = (output[0] as u64)
        .saturating_mul(output[1] as u64)
        .saturating_mul(NGX_RR_OUTPUT_BYTES_PER_PIXEL);
    let model_estimate = NGX_RR_BASE_BYTES.saturating_add(output_bytes);
    let ngx_bytes = match ngx_reported_bytes {
        Some(reported) if reported > model_estimate => reported,
        _ => model_estimate,
    };
    guide_bytes.saturating_add(ngx_bytes)
}

/// Snapshot of local card VRAM budget and current usage in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VramSample {
    pub(crate) budget: u64,
    pub(crate) used: u64,
}

impl VramSample {
    pub(crate) const fn headroom(self) -> u64 {
        self.budget.saturating_sub(self.used)
    }
}

/// Verdict of the hard VRAM guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VramGuardVerdict {
    Allow,
    /// Card budget headroom is below `rr_need + 512 MiB`; refuse to turn RR on.
    RefuseTurnOn {
        headroom: u64,
        required: u64,
        rr_need: u64,
        margin: u64,
        budget: u64,
        used: u64,
    },
    /// Card budget headroom dropped below `256 MiB` during play; turn RR off.
    TurnOffInPlay {
        headroom: u64,
        floor: u64,
        budget: u64,
        used: u64,
    },
    /// Guard already tripped earlier in this session; stay off silently.
    AlreadyTripped,
}

/// Pure one-way hard VRAM guard state machine for shadows-only RR.
/// Never oscillates back on after refusing or turning off.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VramGuard {
    tripped: bool,
}

impl VramGuard {
    pub(crate) const fn new() -> Self {
        Self { tripped: false }
    }

    #[cfg(test)]
    pub(crate) const fn is_tripped(&self) -> bool {
        self.tripped
    }

    /// Checks whether RR is allowed to turn on (or allocate a feature) given `sample`
    /// and RR's own VRAM requirement `rr_need_bytes`. Refuses if
    /// `headroom < rr_need_bytes + 512 MiB`.
    pub(crate) fn check_turn_on(
        &mut self,
        sample: Option<VramSample>,
        rr_need_bytes: u64,
    ) -> VramGuardVerdict {
        if self.tripped {
            return VramGuardVerdict::AlreadyTripped;
        }
        let Some(s) = sample else {
            return VramGuardVerdict::Allow;
        };
        if s.budget == 0 {
            return VramGuardVerdict::Allow;
        }
        let headroom = s.headroom();
        let required = rr_need_bytes.saturating_add(VRAM_TURN_ON_MARGIN_BYTES);
        if headroom < required {
            self.tripped = true;
            return VramGuardVerdict::RefuseTurnOn {
                headroom,
                required,
                rr_need: rr_need_bytes,
                margin: VRAM_TURN_ON_MARGIN_BYTES,
                budget: s.budget,
                used: s.used,
            };
        }
        VramGuardVerdict::Allow
    }

    /// Checks whether RR may stay active during play given `sample`. Turns RR off
    /// immediately if `headroom < 256 MiB`.
    pub(crate) fn check_during_play(&mut self, sample: Option<VramSample>) -> VramGuardVerdict {
        if self.tripped {
            return VramGuardVerdict::AlreadyTripped;
        }
        let Some(s) = sample else {
            return VramGuardVerdict::Allow;
        };
        if s.budget == 0 {
            return VramGuardVerdict::Allow;
        }
        let headroom = s.headroom();
        if headroom < VRAM_PLAY_OFF_FLOOR_BYTES {
            self.tripped = true;
            return VramGuardVerdict::TurnOffInPlay {
                headroom,
                floor: VRAM_PLAY_OFF_FLOOR_BYTES,
                budget: s.budget,
                used: s.used,
            };
        }
        VramGuardVerdict::Allow
    }
}

static VRAM_GUARD: Mutex<VramGuard> = Mutex::new(VramGuard::new());

fn current_vram_sample() -> Option<VramSample> {
    crate::cardmem::figures().map(|f| VramSample {
        budget: f.budget,
        used: f.used,
    })
}

/// Checks the hard turn-on VRAM guard (`headroom >= rr_need + 512 MiB`) right before
/// allocating the NGX RR feature and guide textures. Returns `true` if allowed; on
/// refusal logs once, latches RR off, releases guide targets, and returns `false`.
pub(crate) fn check_turn_on_vram(
    render: [u32; 2],
    output: [u32; 2],
    ngx_reported_bytes: Option<u64>,
) -> bool {
    let rr_need = estimate_rr_vram_bytes(render, output, ngx_reported_bytes);
    let sample = current_vram_sample();
    let verdict = {
        let mut guard = VRAM_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        guard.check_turn_on(sample, rr_need)
    };
    match verdict {
        VramGuardVerdict::Allow => true,
        VramGuardVerdict::RefuseTurnOn {
            headroom,
            required,
            rr_need,
            margin,
            budget,
            used,
        } => {
            GIVEN_UP.store(true, Ordering::Release);
            release_guide_targets();
            tracing::warn!(
                headroom_mb = headroom >> 20,
                required_mb = required >> 20,
                rr_need_mb = rr_need >> 20,
                margin_mb = margin >> 20,
                vram_used_mb = used >> 20,
                vram_budget_mb = budget >> 20,
                render = format_args!("{}x{}", render[0], render[1]),
                output = format_args!("{}x{}", output[0], output[1]),
                "DLSS Ray Reconstruction (shadows): refusing to turn on — card budget headroom {} MB is below required {} MB ({} MB RR need + {} MB safety margin; used {}/{} MB); staying on DLSS Super Resolution",
                headroom >> 20,
                required >> 20,
                rr_need >> 20,
                margin >> 20,
                used >> 20,
                budget >> 20,
            );
            false
        }
        VramGuardVerdict::AlreadyTripped | VramGuardVerdict::TurnOffInPlay { .. } => {
            GIVEN_UP.store(true, Ordering::Release);
            release_guide_targets();
            false
        }
    }
}

/// Checks the hard in-play VRAM guard (`headroom >= 256 MiB`) before each RR
/// evaluation. Returns `true` if allowed; if headroom dropped below `256 MiB`, logs
/// once, latches RR off, releases guide targets, and returns `false` so the caller
/// drops the NGX RR feature and falls back to DLSS SR.
pub(crate) fn check_play_vram() -> bool {
    let sample = current_vram_sample();
    let verdict = {
        let mut guard = VRAM_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        guard.check_during_play(sample)
    };
    match verdict {
        VramGuardVerdict::Allow => true,
        VramGuardVerdict::TurnOffInPlay {
            headroom,
            floor,
            budget,
            used,
        } => {
            GIVEN_UP.store(true, Ordering::Release);
            release_guide_targets();
            tracing::warn!(
                headroom_mb = headroom >> 20,
                floor_mb = floor >> 20,
                vram_used_mb = used >> 20,
                vram_budget_mb = budget >> 20,
                "DLSS Ray Reconstruction (shadows): turning off during play — card budget headroom {} MB dropped under {} MB floor (used {}/{} MB); releasing RR resources and falling back to DLSS Super Resolution",
                headroom >> 20,
                floor >> 20,
                used >> 20,
                budget >> 20,
            );
            false
        }
        VramGuardVerdict::AlreadyTripped | VramGuardVerdict::RefuseTurnOn { .. } => {
            GIVEN_UP.store(true, Ordering::Release);
            release_guide_targets();
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Per-second GPU evaluate timing ring (zero GPU stalls, 4-frame lag)
// ---------------------------------------------------------------------------

const TIMER_SLOTS: usize = 8;
const TIMER_LAG_FRAMES: u64 = 4;
const QUERIES_PER_SLOT: usize = 3; // t0 = guide start, t1 = eval start, t2 = eval end

/// Summary of one >= 1 s GPU timing window for shadows-only RR.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CostSummary {
    pub(crate) samples: u32,
    pub(crate) eval_avg_ms: f64,
    pub(crate) eval_max_ms: f64,
    pub(crate) guide_avg_ms: f64,
    pub(crate) total_avg_ms: f64,
}

/// Pure 1-second rolling window aggregator for GPU RR evaluate & guide timings.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CostWindow {
    window_start: Option<Instant>,
    samples: u32,
    eval_sum_ms: f64,
    eval_max_ms: f64,
    guide_sum_ms: f64,
    total_sum_ms: f64,
}

impl CostWindow {
    pub(crate) const fn new() -> Self {
        Self {
            window_start: None,
            samples: 0,
            eval_sum_ms: 0.0,
            eval_max_ms: 0.0,
            guide_sum_ms: 0.0,
            total_sum_ms: 0.0,
        }
    }

    /// Records one completed frame's GPU timings (`guide_ms`, `eval_ms`).
    /// Returns `Some(CostSummary)` once at least 1 second has elapsed since the
    /// start of the current window.
    pub(crate) fn record(
        &mut self,
        now: Instant,
        guide_ms: f64,
        eval_ms: f64,
    ) -> Option<CostSummary> {
        if !guide_ms.is_finite()
            || !eval_ms.is_finite()
            || guide_ms < 0.0
            || eval_ms < 0.0
            || guide_ms >= 500.0
            || eval_ms >= 500.0
        {
            return None;
        }
        let start = *self.window_start.get_or_insert(now);
        self.samples = self.samples.saturating_add(1);
        self.eval_sum_ms += eval_ms;
        if eval_ms > self.eval_max_ms {
            self.eval_max_ms = eval_ms;
        }
        self.guide_sum_ms += guide_ms;
        self.total_sum_ms += guide_ms + eval_ms;

        if now.saturating_duration_since(start) >= Duration::from_secs(1) && self.samples > 0 {
            let n = f64::from(self.samples);
            let out = CostSummary {
                samples: self.samples,
                eval_avg_ms: self.eval_sum_ms / n,
                eval_max_ms: self.eval_max_ms,
                guide_avg_ms: self.guide_sum_ms / n,
                total_avg_ms: self.total_sum_ms / n,
            };
            self.window_start = Some(now);
            self.samples = 0;
            self.eval_sum_ms = 0.0;
            self.eval_max_ms = 0.0;
            self.guide_sum_ms = 0.0;
            self.total_sum_ms = 0.0;
            return Some(out);
        }
        None
    }
}

struct GpuTimerRing {
    heap: ID3D12QueryHeap,
    readback: ID3D12Resource,
    mapped: *const u64,
    freq_hz: f64,
}

// SAFETY: immutable D3D12 query heap and persistently mapped readback buffer accessed under lock.
unsafe impl Send for GpuTimerRing {}
unsafe impl Sync for GpuTimerRing {}

struct TimerState {
    seq: u64,
    /// Tracks whether each slot completed an actual NGX RR evaluate call.
    slot_evaluated: [bool; TIMER_SLOTS],
    window: CostWindow,
}

static TIMER_STATE: Mutex<TimerState> = Mutex::new(TimerState {
    seq: 0,
    slot_evaluated: [false; TIMER_SLOTS],
    window: CostWindow::new(),
});

fn gpu_timer_ring() -> Option<&'static GpuTimerRing> {
    static RING: OnceLock<Option<GpuTimerRing>> = OnceLock::new();
    RING.get_or_init(|| {
        let host = crate::host::host()?;
        let freq_hz = host.queue_clock(crate::queues::GRAPHICS)?.1 as f64;
        if !(freq_hz > 0.0) {
            return None;
        }
        // SAFETY: standard timestamp query heap + persistently mapped 192-byte readback buffer.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            host.device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: (TIMER_SLOTS * QUERIES_PER_SLOT) as u32,
                        NodeMask: 0,
                    },
                    &mut heap,
                )
                .ok()?;
            let heap = heap?;
            let mut readback: Option<ID3D12Resource> = None;
            let props = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: (TIMER_SLOTS * QUERIES_PER_SLOT * size_of::<u64>()) as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            host.device
                .CreateCommittedResource(
                    &props,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .ok()?;
            let readback = readback?;
            let mut ptr = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut ptr)).ok()?;
            Some(GpuTimerRing {
                heap,
                readback,
                mapped: ptr.cast::<u64>(),
                freq_hz,
            })
        }
    })
    .as_ref()
}

/// Allocates a timestamp slot and stamps `t0` right before guide conversion.
fn begin_guide_timing(list: &HostList) -> Option<u32> {
    if !hooks_active() {
        return None;
    }
    let ring = gpu_timer_ring()?;
    let slot = {
        let mut st = TIMER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let s = st.seq;
        st.seq = s.wrapping_add(1);
        let idx = (s % TIMER_SLOTS as u64) as usize;
        st.slot_evaluated[idx] = false;
        idx as u32
    };
    let q0 = slot * QUERIES_PER_SLOT as u32;
    // SAFETY: valid query index in persistently allocated heap on open graphics command list.
    unsafe {
        list.list
            .EndQuery(&ring.heap, D3D12_QUERY_TYPE_TIMESTAMP, q0);
    }
    Some(slot)
}

/// Stamps `t1` right before NGX RR `EvaluateFeature` so guide conversion and RR
/// evaluation times on the card are measured separately.
pub(crate) fn mark_eval_start(list: &HostList, slot: Option<u32>) {
    let (Some(ring), Some(slot)) = (gpu_timer_ring(), slot) else {
        return;
    };
    let q1 = slot * QUERIES_PER_SLOT as u32 + 1;
    // SAFETY: valid query index in persistently allocated heap on open graphics command list.
    unsafe {
        list.list
            .EndQuery(&ring.heap, D3D12_QUERY_TYPE_TIMESTAMP, q1);
    }
}

/// Stamps `t2` right after NGX RR `EvaluateFeature`, resolves all 3 queries to the
/// mapped readback ring, reads a retired slot (4 frames back, zero GPU stalls), and
/// logs one `INFO` summary line per second with exact RR evaluate time on the card.
pub(crate) fn end_eval_timing(list: &HostList, slot: Option<u32>) {
    let (Some(ring), Some(slot)) = (gpu_timer_ring(), slot) else {
        return;
    };
    let q0 = slot * QUERIES_PER_SLOT as u32;
    let q2 = q0 + 2;
    let byte_offset = u64::from(q0) * size_of::<u64>() as u64;
    // SAFETY: valid query indices and persistently mapped readback buffer.
    unsafe {
        list.list
            .EndQuery(&ring.heap, D3D12_QUERY_TYPE_TIMESTAMP, q2);
        list.list.ResolveQueryData(
            &ring.heap,
            D3D12_QUERY_TYPE_TIMESTAMP,
            q0,
            QUERIES_PER_SLOT as u32,
            &ring.readback,
            byte_offset,
        );
    }
    let summary = {
        let mut st = TIMER_STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.slot_evaluated[slot as usize] = true;
        if st.seq > TIMER_LAG_FRAMES {
            let retired = ((st.seq - 1 - TIMER_LAG_FRAMES) % TIMER_SLOTS as u64) as usize;
            if st.slot_evaluated[retired] {
                let base = retired * QUERIES_PER_SLOT;
                // SAFETY: slot retired 4 frames ago; aligned reads of 3 u64 timestamps.
                let (t0, t1, t2) = unsafe {
                    (
                        std::ptr::read_volatile(ring.mapped.add(base)),
                        std::ptr::read_volatile(ring.mapped.add(base + 1)),
                        std::ptr::read_volatile(ring.mapped.add(base + 2)),
                    )
                };
                if t2 >= t1 && t1 >= t0 && t2 > t0 {
                    let scale = 1000.0 / ring.freq_hz;
                    let guide_ms = (t1 - t0) as f64 * scale;
                    let eval_ms = (t2 - t1) as f64 * scale;
                    st.window.record(Instant::now(), guide_ms, eval_ms)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };
    if let Some(s) = summary {
        let (headroom_mb, used_mb, budget_mb) = match current_vram_sample() {
            Some(v) => (v.headroom() >> 20, v.used >> 20, v.budget >> 20),
            None => (0, 0, 0),
        };
        tracing::info!(
            eval_ms = format_args!("{:.3}", s.eval_avg_ms),
            eval_max_ms = format_args!("{:.3}", s.eval_max_ms),
            guide_ms = format_args!("{:.3}", s.guide_avg_ms),
            total_ms = format_args!("{:.3}", s.total_avg_ms),
            samples = s.samples,
            vram_headroom_mb = headroom_mb,
            vram_used_mb = used_mb,
            vram_budget_mb = budget_mb,
            "DLSS Ray Reconstruction (shadows): GPU evaluate cost (1s)"
        );
    }
}

// ---------------------------------------------------------------------------
// Activation policy, NGX probe, and status tracking
// ---------------------------------------------------------------------------

/// Inputs to the pure shadows-only DLSS-RR activation policy ([`resolve_activation`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActivationInput {
    pub(crate) switch_on: bool,
    pub(crate) nvidia_rtx: bool,
    pub(crate) dlss_active: bool,
    pub(crate) hw_rt_on: bool,
    pub(crate) ngx_available: Option<i32>,
    pub(crate) ngx_needs_driver: Option<i32>,
}

/// Result of evaluating whether shadows-only DLSS Ray Reconstruction may activate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivationStatus {
    Active,
    Disabled(&'static str),
}

#[cfg(test)]
impl ActivationStatus {
    pub(crate) const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// Pure, device-free activation decision for shadows-only DLSS Ray Reconstruction.
pub(crate) fn resolve_activation(input: ActivationInput) -> ActivationStatus {
    if !input.switch_on {
        return ActivationStatus::Disabled("XIAOHU_DLSS_RR_SHADOWS is off (default)");
    }
    if !input.nvidia_rtx {
        return ActivationStatus::Disabled("host adapter is not a discrete NVIDIA RTX GPU");
    }
    if !input.dlss_active {
        return ActivationStatus::Disabled("DLSS Super Resolution is not the active upscaler");
    }
    if !input.hw_rt_on {
        return ActivationStatus::Disabled("hardware ray tracing is off");
    }
    if input.ngx_needs_driver.is_some_and(|v| v != 0) {
        return ActivationStatus::Disabled(
            "NVIDIA driver update required for SuperSamplingDenoising",
        );
    }
    if input.ngx_available != Some(1) {
        return ActivationStatus::Disabled(
            "NGX SuperSamplingDenoising / nvngx_dlssd.dll unavailable",
        );
    }
    ActivationStatus::Active
}

/// Finds `nvngx_dlssd.dll` in the discovered NGX model folders (first existing match).
pub(crate) fn find_model_dll(model_dirs: &[PathBuf]) -> Option<PathBuf> {
    model_dirs
        .iter()
        .map(|d| d.join(DLSSD_MODEL_DLL))
        .find(|p| p.is_file())
}

/// Describes `nvngx_dlssd.dll` location and version for startup / feature logs.
pub(crate) fn describe_model_dll(model_dirs: &[PathBuf]) -> Option<(PathBuf, String)> {
    let path = find_model_dll(model_dirs)?;
    let ver = std::fs::read(&path)
        .ok()
        .and_then(|bytes| crate::dlssfg::file_version(&bytes))
        .map_or_else(
            || "unknown".to_owned(),
            |v| format!("{}.{}.{}.{}", v[0], v[1], v[2], v[3]),
        );
    Some((path, ver))
}

/// NGX confirmed `SuperSamplingDenoising.Available == 1` and RT + switch + startup VRAM checks passed.
static AVAILABLE: AtomicBool = AtomicBool::new(false);
/// Given up for this run after [`GIVE_UP_AFTER`] consecutive failures or a hard VRAM guard trip.
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static CONSECUTIVE_FAILURES: AtomicU64 = AtomicU64::new(0);
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
/// Which path ran the previous upscaler dispatch: 0 = none, 1 = DLSS SR, 2 = DLSS RR.
static LAST_PATH: AtomicU8 = AtomicU8::new(0);
/// Cached description of the discovered `nvngx_dlssd.dll` (or `"driver copy"`).
static MODEL_INFO: OnceLock<String> = OnceLock::new();

/// Fast-path gate for render-target G-buffer observation (single relaxed load).
#[inline(always)]
pub(crate) fn hooks_active() -> bool {
    AVAILABLE.load(Ordering::Relaxed) && !GIVEN_UP.load(Ordering::Relaxed)
}

/// Whether shadows-only DLSS Ray Reconstruction is active for the current dispatch.
pub fn ready() -> bool {
    switch_requested()
        && crate::hwrt_policy::decision().enabled
        && AVAILABLE.load(Ordering::Acquire)
        && !GIVEN_UP.load(Ordering::Acquire)
}

/// Ensures a startup refusal when `XIAOHU_DLSS_RR_SHADOWS=1` is logged strictly once at INFO level.
static REFUSAL_LOGGED: AtomicBool = AtomicBool::new(false);

fn log_refused_once(reason: &str) {
    if !switch_requested() {
        return;
    }
    if !REFUSAL_LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            reason,
            "DLSS Ray Reconstruction (shadows): staying off ({reason}); keeping standard upscaler"
        );
    }
}

/// Logs once if `XIAOHU_DLSS_RR_SHADOWS=1` was requested on a non-NVIDIA adapter.
pub(crate) fn note_non_nvidia_skip(adapter: &str) {
    if !switch_requested() {
        return;
    }
    if !REFUSAL_LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            adapter,
            "DLSS Ray Reconstruction (shadows): staying off (host adapter is not a discrete NVIDIA RTX GPU)"
        );
    }
}

/// Logs once at INFO if `XIAOHU_DLSS_RR_SHADOWS=1` was requested but NGX could not initialize.
pub(crate) fn note_unavailable(reason: &str) {
    log_refused_once(reason);
}

/// Probes NGX capability parameters for `SuperSamplingDenoising.*` during `dlss::prepare()`.
/// Returns `None` immediately when `XIAOHU_DLSS_RR_SHADOWS` is off.
pub(crate) fn probe_ngx(map: crate::dlss::Map, model_dirs: &[PathBuf]) -> Option<String> {
    if !switch_requested() {
        return None;
    }
    let hw_rt_on = crate::hwrt_policy::decision().enabled;
    let available = map.get_i32(c"SuperSamplingDenoising.Available");
    let needs_driver = map.get_i32(c"SuperSamplingDenoising.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"SuperSamplingDenoising.FeatureInitResult");

    let status = resolve_activation(ActivationInput {
        switch_on: true,
        nvidia_rtx: crate::device::is_discrete_nvidia(),
        dlss_active: crate::dlss::wanted(),
        hw_rt_on,
        ngx_available: available,
        ngx_needs_driver: needs_driver,
    });

    match status {
        ActivationStatus::Disabled(reason) => {
            if !REFUSAL_LOGGED.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    reason,
                    hw_rt_on,
                    ngx_available = ?available,
                    ngx_needs_driver = ?needs_driver,
                    init_result = %crate::dlss::init_result_text(init_result),
                    "DLSS Ray Reconstruction (shadows): staying off ({reason}); keeping standard DLSS Super Resolution"
                );
            }
            Some(format!("Ray Reconstruction (shadows) off ({reason})"))
        }
        ActivationStatus::Active => {
            // Hard startup VRAM guard: if the card already lacks RR need + 512 MiB
            // headroom before the title even runs, refuse cleanly BEFORE title shadow
            // denoiser patches are applied.
            let sample = current_vram_sample();
            let vram_verdict = {
                let mut guard = VRAM_GUARD.lock().unwrap_or_else(|e| e.into_inner());
                guard.check_turn_on(sample, STARTUP_MIN_RR_NEED_BYTES)
            };
            if let VramGuardVerdict::RefuseTurnOn {
                headroom,
                required,
                rr_need,
                margin,
                budget,
                used,
            } = vram_verdict
            {
                if !REFUSAL_LOGGED.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        headroom_mb = headroom >> 20,
                        required_mb = required >> 20,
                        rr_need_mb = rr_need >> 20,
                        margin_mb = margin >> 20,
                        vram_used_mb = used >> 20,
                        vram_budget_mb = budget >> 20,
                        "DLSS Ray Reconstruction (shadows): refusing to turn on at startup — card budget headroom {} MB is below required {} MB ({} MB RR need + {} MB safety margin; used {}/{} MB); keeping standard DLSS Super Resolution",
                        headroom >> 20,
                        required >> 20,
                        rr_need >> 20,
                        margin >> 20,
                        used >> 20,
                        budget >> 20,
                    );
                }
                return Some(format!(
                    "Ray Reconstruction (shadows) refused (VRAM headroom {} MB < {} MB required)",
                    headroom >> 20,
                    required >> 20
                ));
            }

            let model_desc = match describe_model_dll(model_dirs) {
                Some((path, ver)) => {
                    let s = format!("{} (v{ver})", path.display());
                    tracing::info!(
                        dll = %path.display(),
                        version = %ver,
                        preset = %rr_preset_label(active_rr_preset()),
                        "DLSS Ray Reconstruction (shadows): ready (nvngx_dlssd.dll loaded from model folder)"
                    );
                    s
                }
                None => {
                    tracing::info!(
                        preset = %rr_preset_label(active_rr_preset()),
                        "DLSS Ray Reconstruction (shadows): ready, using driver copy of nvngx_dlssd.dll (run Get-NVIDIA-DLSS.cmd to fetch the Streamline model into nvidia-sdk)"
                    );
                    "driver copy (run Get-NVIDIA-DLSS.cmd for current nvngx_dlssd.dll)".to_owned()
                }
            };
            let _ = MODEL_INFO.set(model_desc.clone());
            AVAILABLE.store(true, Ordering::Release);
            start_prewarm();
            Some(format!(
                "Ray Reconstruction (shadows) ready (preset {}, model {model_desc})",
                rr_preset_label(active_rr_preset())
            ))
        }
    }
}

/// Pre-compiles the single shadows-only guide conversion HLSL compute shader and
/// initializes the descriptor ring and GPU timestamp query ring on a background
/// thread during startup so the first in-world frame never stalls.
/// Never called when `XIAOHU_DLSS_RR_SHADOWS` is off.
fn start_prewarm() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("xiaohu-dlss-rr-prewarm".to_owned())
        .spawn(move || {
            let t0 = Instant::now();
            let Some(host) = crate::host::host() else {
                return;
            };
            let _ = alloc_descriptors(&host.device, 0);
            let _ = guide_pipeline(&host.device);
            let _ = gpu_timer_ring();
            tracing::info!(
                ms = t0.elapsed().as_millis() as u64,
                "DLSS Ray Reconstruction (shadows): prewarmed guide pipeline off frame path"
            );
        });
}

/// Logs once if `XIAOHU_DLSS_RR_SHADOWS=1` is requested while another upscaler is active.
pub fn note_non_dlss_upscaler(upscaler_name: &str) {
    if !switch_requested() {
        return;
    }
    if !REFUSAL_LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            upscaler = upscaler_name,
            "DLSS Ray Reconstruction (shadows): staying off (requires DLSS Super Resolution as the active upscaler, currently {upscaler_name})"
        );
    }
}

/// Model description string cached during [`probe_ngx`].
pub(crate) fn model_summary() -> &'static str {
    MODEL_INFO.get().map_or("driver copy", String::as_str)
}

/// Whether switching between DLSS SR and DLSS RR requires a temporal history reset.
pub(crate) fn is_switching_path(to_rr: bool) -> bool {
    let want = if to_rr { 2 } else { 1 };
    let last = LAST_PATH.load(Ordering::Relaxed);
    last != 0 && last != want
}

/// Records which upscaler path executed this frame and resets failure streak on RR success.
pub(crate) fn record_path_taken(by_rr: bool) {
    LAST_PATH.store(if by_rr { 2 } else { 1 }, Ordering::Relaxed);
    if by_rr {
        CONSECUTIVE_FAILURES.store(0, Ordering::Relaxed);
        EVALUATED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Records an RR creation or evaluation failure; stands down to DLSS SR for the rest of
/// the run after [`GIVE_UP_AFTER`] consecutive failures.
pub(crate) fn record_failure(why: &str) {
    FALLBACKS.fetch_add(1, Ordering::Relaxed);
    let streak = CONSECUTIVE_FAILURES.fetch_add(1, Ordering::Relaxed) + 1;
    if streak == 1 {
        tracing::warn!(
            reason = why,
            "DLSS Ray Reconstruction (shadows): failed ({why}); falling back to DLSS Super Resolution"
        );
    }
    if streak >= GIVE_UP_AFTER && !GIVEN_UP.swap(true, Ordering::Release) {
        release_guide_targets();
        tracing::error!(
            failures = streak,
            reason = why,
            "DLSS Ray Reconstruction (shadows): disabled for the rest of this run after {streak} consecutive failures; staying on DLSS Super Resolution"
        );
    }
}

/// Records a soft guide fallback (e.g. G-buffer or camera unavailable on a transition frame).
fn record_guide_fallback(why: &str) {
    FALLBACKS.fetch_add(1, Ordering::Relaxed);
    static LAST_WHY: Mutex<String> = Mutex::new(String::new());
    let mut last = LAST_WHY.lock().unwrap_or_else(|e| e.into_inner());
    if *last != why {
        *last = why.to_owned();
        tracing::warn!(
            reason = why,
            "DLSS Ray Reconstruction (shadows): guides unavailable ({why}); using DLSS Super Resolution for this frame"
        );
    }
}

// ---------------------------------------------------------------------------
// G-buffer layout matching & observation (opaque 6-MRT G-buffer only)
// ---------------------------------------------------------------------------

/// DXGI typeless format codes that require an explicit typed SRV format.
pub(crate) fn is_typeless_format(format: u32) -> bool {
    matches!(
        format,
        1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97
    )
}

/// Describes one render-target or depth slot observed at `OMSetRenderTargets`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GbufferSlot {
    pub(crate) resource: usize,
    pub(crate) serial: u64,
    pub(crate) view_format: u32,
    pub(crate) width: u64,
    pub(crate) height: u32,
}

/// Title G-buffer pass layout for Ray Reconstruction guide extraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GbufferLayout {
    /// Expected render-target view DXGI formats in slot order (`0` = null slot).
    pub(crate) formats: &'static [u32],
    /// Slot holding sRGB diffuse albedo (`DXGI_FORMAT_R8G8B8A8_UNORM_SRGB = 29`).
    pub(crate) diffuse_slot: usize,
    /// Slot holding `R = gloss`, `GBA = oct24 world normal` (`DXGI_FORMAT_R8G8B8A8_UNORM = 28`).
    pub(crate) normals_gloss_slot: usize,
    /// Slot holding `F0Squared` specular (`DXGI_FORMAT_R8G8B8A8_UNORM = 28`).
    pub(crate) specular_slot: usize,
}

/// Title's primary 6-MRT G-buffer layout (`pass:29/28/28/28/28/28`).
pub(crate) const TITLE_GBUFFER: GbufferLayout = GbufferLayout {
    formats: &[29, 28, 28, 28, 28, 28],
    diffuse_slot: 0,
    normals_gloss_slot: 1,
    specular_slot: 2,
};

/// Pure guide-buffer matching predicate: returns `Some([width, height])` when `slots`
/// and `depth` match `layout`'s exact slot count, per-slot view formats, uniform
/// non-zero dimensions, and optional expected render size.
pub(crate) fn match_gbuffer_pass(
    layout: &GbufferLayout,
    slots: &[GbufferSlot],
    depth: Option<GbufferSlot>,
    expected_size: Option<[u32; 2]>,
) -> Option<[u32; 2]> {
    if slots.len() != layout.formats.len() {
        return None;
    }
    if !layout
        .formats
        .iter()
        .zip(slots)
        .all(|(&expected_fmt, slot)| slot.view_format == expected_fmt)
    {
        return None;
    }
    let d = depth?;
    if d.serial == 0 || d.width == 0 || d.height == 0 {
        return None;
    }
    let width = u32::try_from(d.width).ok()?;
    let height = d.height;
    if let Some(want) = expected_size
        && [width, height] != want
    {
        return None;
    }
    for &idx in &[
        layout.diffuse_slot,
        layout.normals_gloss_slot,
        layout.specular_slot,
    ] {
        let s = slots.get(idx)?;
        if s.serial == 0 || s.width != d.width || s.height != d.height {
            return None;
        }
    }
    if !slots
        .iter()
        .filter(|s| s.view_format != 0)
        .all(|s| s.width == d.width && s.height == d.height)
    {
        return None;
    }
    Some([width, height])
}

/// Checks whether a G-buffer observation captured at `binding_frame` is fresh relative
/// to `current_frame` (tolerating parallel recording threads slightly ahead or behind).
pub(crate) fn is_binding_fresh(binding_frame: u64, current_frame: u64) -> bool {
    let min_frame = current_frame.saturating_sub(FRESH_FRAMES);
    let max_frame = current_frame.saturating_add(4);
    (min_frame..=max_frame).contains(&binding_frame)
}

#[derive(Clone, Debug)]
struct ObservedGbuffer {
    frame: u64,
    size: [u32; 2],
    diffuse: GbufferSlot,
    normals_gloss: GbufferSlot,
    specular: GbufferSlot,
}

static LATEST_GBUFFER: Mutex<BTreeMap<u64, ObservedGbuffer>> = Mutex::new(BTreeMap::new());

fn slot_from_rtv_record(rec: Option<crate::descriptor::RtvRecord>) -> GbufferSlot {
    let Some(r) = rec else {
        return GbufferSlot {
            resource: 0,
            serial: 0,
            view_format: 0,
            width: 0,
            height: 0,
        };
    };
    let view_fmt = r.desc().map_or(0, |d| d.Format.0 as u32);
    describe_slot(r.resource, view_fmt)
}

fn slot_from_dsv_record(rec: Option<crate::descriptor::RtvRecord>) -> Option<GbufferSlot> {
    let r = rec?;
    let view_fmt = r.depth_desc().map_or(0, |d| d.Format.0 as u32);
    Some(describe_slot(r.resource, view_fmt))
}

fn describe_slot(res: This, view_fmt: u32) -> GbufferSlot {
    match resource::host_copy(res) {
        Some(tex) => {
            // SAFETY: live host D3D12 resource kept alive by `Arc<HostTexture>`.
            let d = unsafe { tex.texture.GetDesc() };
            let raw_fmt = d.Format.0 as u32;
            GbufferSlot {
                resource: res as usize,
                serial: tex.serial,
                view_format: if view_fmt == 0 { raw_fmt } else { view_fmt },
                width: d.Width,
                height: d.Height,
            }
        }
        None => GbufferSlot {
            resource: res as usize,
            serial: 0,
            view_format: 0,
            width: 0,
            height: 0,
        },
    }
}

/// Called from `draw::State::set_targets` and `set_targets_resolved` to capture the
/// title's 6-MRT G-buffer binding keyed by its depth host-texture serial.
/// Returns immediately on a single relaxed atomic when `XIAOHU_DLSS_RR_SHADOWS` is off.
pub(crate) fn note_render_targets(
    views: &[crate::descriptor::RtvRecord],
    depth: Option<crate::descriptor::RtvRecord>,
) {
    if !hooks_active() || views.len() != TITLE_GBUFFER.formats.len() {
        return;
    }
    let slots: Vec<GbufferSlot> = views
        .iter()
        .map(|&r| slot_from_rtv_record(Some(r)))
        .collect();
    let depth_slot = slot_from_dsv_record(depth);
    let Some(size) = match_gbuffer_pass(&TITLE_GBUFFER, &slots, depth_slot, None) else {
        return;
    };
    let depth_serial = depth_slot.unwrap().serial;
    let frame = crate::queue::presented().saturating_add(1);
    let mut map = LATEST_GBUFFER.lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, obs| frame.saturating_sub(obs.frame) <= FRESH_FRAMES);
    if map.get(&depth_serial).is_none_or(|obs| obs.frame <= frame) {
        map.insert(
            depth_serial,
            ObservedGbuffer {
                frame,
                size,
                diffuse: slots[TITLE_GBUFFER.diffuse_slot],
                normals_gloss: slots[TITLE_GBUFFER.normals_gloss_slot],
                specular: slots[TITLE_GBUFFER.specular_slot],
            },
        );
    }
}

// ---------------------------------------------------------------------------
// Descriptor ring & shadows-only opaque G-buffer guide conversion (`cs_5_1`)
// ---------------------------------------------------------------------------

struct DescriptorSlice {
    heap: &'static ID3D12DescriptorHeap,
    cpu_start: usize,
    gpu_start: u64,
    stride: usize,
}

impl DescriptorSlice {
    fn cpu(&self, index: usize) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu_start + index * self.stride,
        }
    }

    fn gpu(&self) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu_start,
        }
    }
}

struct DescriptorRing {
    heap: ID3D12DescriptorHeap,
    cpu_start: usize,
    gpu_start: u64,
    stride: usize,
    cursor: Mutex<u32>,
}

// SAFETY: immutable shader-visible heap; cursor mutex allocates disjoint slices across frames.
unsafe impl Send for DescriptorRing {}
unsafe impl Sync for DescriptorRing {}

fn alloc_descriptors(device: &ID3D12Device, count: u32) -> Result<DescriptorSlice, String> {
    static RING: OnceLock<Result<DescriptorRing, String>> = OnceLock::new();
    let ring = RING
        .get_or_init(|| {
            let ty = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
            // SAFETY: standard shader-visible CBV/SRV/UAV descriptor heap creation.
            unsafe {
                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: ty,
                        NumDescriptors: DESCRIPTOR_RING_CAPACITY,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        ..Default::default()
                    })
                    .map_err(|e| format!("RR descriptor ring creation failed: {e}"))?;
                let cpu_start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
                let gpu_start = heap.GetGPUDescriptorHandleForHeapStart().ptr;
                let stride = device.GetDescriptorHandleIncrementSize(ty) as usize;
                Ok(DescriptorRing {
                    heap,
                    cpu_start,
                    gpu_start,
                    stride,
                    cursor: Mutex::new(0),
                })
            }
        })
        .as_ref()
        .map_err(Clone::clone)?;
    if count > DESCRIPTOR_RING_CAPACITY {
        return Err(format!("requested {count} descriptors > ring capacity"));
    }
    let mut cursor = ring.cursor.lock().unwrap_or_else(|e| e.into_inner());
    let base = if *cursor + count <= DESCRIPTOR_RING_CAPACITY {
        let start = *cursor;
        *cursor = start + count;
        start
    } else {
        *cursor = count;
        0
    } as usize;
    Ok(DescriptorSlice {
        heap: &ring.heap,
        cpu_start: ring.cpu_start + base * ring.stride,
        gpu_start: ring.gpu_start + (base * ring.stride) as u64,
        stride: ring.stride,
    })
}

/// HLSL compute pass (`cs_5_1`) converting ONLY the title's opaque G-buffer
/// (sRGB diffuse albedo, gloss + oct24 world normal, F0-squared specular) into
/// the three NGX Ray Reconstruction linear guide textures (`DiffuseAlbedo`,
/// `SpecularAlbedo`, `Normals + packed Roughness`). Zero reflection or glass stores.
const GUIDE_CONVERT_HLSL: &str = r#"
#define RR_RS "RootConstants(num32BitConstants=15, b0), DescriptorTable(SRV(t0, numDescriptors=3), UAV(u0, numDescriptors=3))"
cbuffer GuideConstants : register(b0) {
    uint width;
    uint height;
    float fallback_nov;
    uint has_camera;
    float3 cam_right;
    float proj_scale_x;
    float3 cam_up;
    float proj_scale_y;
    float3 cam_back;
};

Texture2D<float4> gbuf_diffuse  : register(t0);
Texture2D<float4> gbuf_normals  : register(t1);
Texture2D<float4> gbuf_specular : register(t2);

RWTexture2D<float4> out_diffuse  : register(u0);
RWTexture2D<float4> out_specular : register(u1);
RWTexture2D<float4> out_normals  : register(u2);

float3 decode_oct24(float3 gba) {
    uint3 bytes = (uint3)round(saturate(gba) * 255.0);
    uint packed = bytes.x | (bytes.y << 8) | (bytes.z << 16);
    float2 oct = float2((float)((packed >> 12) & 0xfffu), (float)(packed & 0xfffu)) / 2047.5 - 1.0;
    float3 n = float3(oct, 1.0 - abs(oct.x) - abs(oct.y));
    float fold = saturate(-n.z);
    n.x -= (n.x >= 0.0) ? fold : -fold;
    n.y -= (n.y >= 0.0) ? fold : -fold;
    return n;
}

// Polynomial Environment BRDF approximation (Ray Tracing Gems ch. 32 / NVIDIA DLSS-RR guide).
float3 env_brdf_approx(float3 f0, float alpha, float nov) {
    nov = abs(nov);
    float4 x = float4(1.0, nov, nov * nov, nov * nov * nov);
    float4 y = float4(1.0, alpha, alpha * alpha, alpha * alpha * alpha);
    float2x2 m1 = float2x2(0.99044, -1.28514, 1.29678, -0.755907);
    float3x3 m2 = float3x3(1.0, 2.92338, 59.4188, 20.3225, -27.0302, 222.592, 121.563, 626.13, 316.627);
    float2x2 m3 = float2x2(0.0365463, 3.32707, 9.0632, -9.04756);
    float3x3 m4 = float3x3(1.0, 3.59685, -1.36772, 9.04401, -16.3174, 9.22949, 5.56589, 19.7886, -20.2123);
    float bias = dot(mul(m1, x.xy), y.xy) * rcp(dot(mul(m2, x.xyw), y.xyw));
    float scale = dot(mul(m3, x.xy), y.xy) * rcp(dot(mul(m4, x.xzw), y.xyw));
    bias *= saturate(f0.g * 50.0);
    return mad(f0, max(0.0, scale), max(0.0, bias));
}

[RootSignature(RR_RS)]
[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= width || tid.y >= height) {
        return;
    }
    float4 norm_raw = gbuf_normals[tid.xy];
    float3 diff_raw = gbuf_diffuse[tid.xy].rgb;
    float3 spec_raw = gbuf_specular[tid.xy].rgb;

    // Sky / unwritten G-buffer texels: match NVIDIA DLSS-RR sky conventions.
    if (!any(norm_raw.rgb) && !any(diff_raw) && !any(spec_raw)) {
        out_diffuse[tid.xy] = float4(0.5, 0.5, 0.5, 1.0);
        out_specular[tid.xy] = float4(0.0, 0.0, 0.0, 1.0);
        out_normals[tid.xy] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    float3 n = decode_oct24(norm_raw.gba);
    float n_len2 = dot(n, n);
    n = (n_len2 > 1e-12) ? (n * rsqrt(n_len2)) : float3(0.0, 0.0, 1.0);

    float nov = fallback_nov;
    if (has_camera != 0) {
        float2 ndc = float2(
            ((float)tid.x + 0.5) / (float)width * 2.0 - 1.0,
            1.0 - ((float)tid.y + 0.5) / (float)height * 2.0
        );
        float3 view_ray = normalize((ndc.x / proj_scale_x) * cam_right + (ndc.y / proj_scale_y) * cam_up - cam_back);
        nov = saturate(dot(n, -view_ray));
    }

    float roughness = saturate(1.0 - saturate(norm_raw.r));
    float3 x2 = spec_raw * spec_raw;
    float3 f0 = x2 * (2.0 - x2);
    float3 spec_albedo = env_brdf_approx(f0, roughness * roughness, nov);

    out_diffuse[tid.xy] = float4(diff_raw, 1.0);
    out_specular[tid.xy] = float4(spec_albedo, 1.0);
    out_normals[tid.xy] = float4(n, roughness);
}
"#;

struct GuidePipeline {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: immutable root signature and PSO created once and read during recording.
unsafe impl Send for GuidePipeline {}
unsafe impl Sync for GuidePipeline {}

fn guide_pipeline(device: &ID3D12Device) -> Result<&'static GuidePipeline, String> {
    static PIPELINE: OnceLock<Result<GuidePipeline, String>> = OnceLock::new();
    PIPELINE
        .get_or_init(|| {
            let bytecode = crate::host::compile(
                GUIDE_CONVERT_HLSL,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
            )
            .map_err(|e| format!("guide conversion shader compile failed: {e}"))?;
            let root =
                crate::root_sig_fallback::create_root_signature_or_text(device, &bytecode, GUIDE_CONVERT_HLSL)
                    .map_err(|e| format!("guide root signature failed: {e}"))?;
            // SAFETY: `root` and `bytecode` live through the call.
            unsafe {
                let pso: ID3D12PipelineState = device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: bytecode.as_ptr().cast(),
                            BytecodeLength: bytecode.len(),
                        },
                        ..Default::default()
                    })
                    .map_err(|e| format!("guide PSO failed: {e}"))?;
                crate::host::name(&pso, || "layer: DLSS-RR guide conversion".to_owned());
                tracing::info!(
                    "DLSS Ray Reconstruction (shadows): guide conversion compute pipeline ready"
                );
                Ok(GuidePipeline { root, pso })
            }
        })
        .as_ref()
        .map_err(Clone::clone)
}

struct GuideTargets {
    size: [u32; 2],
    textures: [ID3D12Resource; 3],
}

// SAFETY: D3D12 resources are thread-safe to clone and bind.
unsafe impl Send for GuideTargets {}

static GUIDE_TARGETS: Mutex<Option<GuideTargets>> = Mutex::new(None);

/// Releases cached guide textures (called when the VRAM guard turns RR off or after
/// repeated failures so their VRAM returns to the card once in-flight lists finish).
pub(crate) fn release_guide_targets() {
    let mut slot = GUIDE_TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    let _ = slot.take();
}

fn create_guide_texture(
    device: &ID3D12Device,
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> windows::core::Result<ID3D12Resource> {
    let mut tex: Option<ID3D12Resource> = None;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    // SAFETY: plain default-heap UAV 2D texture in GUIDE_REST_STATE.
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            GUIDE_REST_STATE,
            None,
            &mut tex,
        )?;
    }
    tex.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
}

fn guide_targets(device: &ID3D12Device, size: [u32; 2]) -> Result<[ID3D12Resource; 3], String> {
    let mut slot = GUIDE_TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = slot.as_ref()
        && existing.size == size
    {
        return Ok(existing.textures.clone());
    }
    let made = (|| {
        Ok::<_, windows::core::Error>([
            create_guide_texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT)?,
            create_guide_texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT)?,
            create_guide_texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT)?,
        ])
    })()
    .map_err(|e| format!("failed creating {}x{} guide textures: {e}", size[0], size[1]))?;
    tracing::info!(
        size = format_args!("{}x{}", size[0], size[1]),
        "DLSS Ray Reconstruction (shadows): allocated guide textures (3 x RGBA16F)"
    );
    *slot = Some(GuideTargets {
        size,
        textures: made.clone(),
    });
    Ok(made)
}

fn effective_srv_format(tex: &ID3D12Resource, view_format: u32) -> DXGI_FORMAT {
    // SAFETY: live D3D12 resource.
    let raw = unsafe { tex.GetDesc() }.Format;
    if is_typeless_format(raw.0 as u32) && view_format != 0 {
        DXGI_FORMAT(view_format as i32)
    } else if view_format == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB.0 as u32
        && raw == DXGI_FORMAT_R8G8B8A8_TYPELESS
    {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
    } else {
        raw
    }
}

/// Prepared opaque G-buffer guide textures and camera matrices for one shadows-only
/// NGX Ray Reconstruction evaluation.
pub(crate) struct PreparedGuides {
    pub(crate) diffuse_albedo: ID3D12Resource,
    pub(crate) specular_albedo: ID3D12Resource,
    pub(crate) normals_roughness: ID3D12Resource,
    pub(crate) world_to_view: [[f32; 4]; 4],
    pub(crate) view_to_clip: [[f32; 4]; 4],
    pub(crate) roughness_packed: bool,
    pub(crate) timing_slot: Option<u32>,
    pub(crate) _held: Vec<Held>,
}

/// Builds the 15 root constants for `GUIDE_CONVERT_HLSL`.
fn build_guide_constants(render: [u32; 2], cam: &CameraMatrices) -> [u32; 15] {
    let valid_cam = cam.proj_scale[0] > 0.0 && cam.proj_scale[1] > 0.0;
    let mut c = [0u32; 15];
    c[0] = render[0];
    c[1] = render[1];
    c[2] = FALLBACK_NOV.to_bits();
    c[3] = u32::from(valid_cam);
    if valid_cam {
        c[4] = cam.basis[0][0].to_bits();
        c[5] = cam.basis[0][1].to_bits();
        c[6] = cam.basis[0][2].to_bits();
        c[7] = cam.proj_scale[0].to_bits();
        c[8] = cam.basis[1][0].to_bits();
        c[9] = cam.basis[1][1].to_bits();
        c[10] = cam.basis[1][2].to_bits();
        c[11] = cam.proj_scale[1].to_bits();
        c[12] = cam.basis[2][0].to_bits();
        c[13] = cam.basis[2][1].to_bits();
        c[14] = cam.basis[2][2].to_bits();
    }
    c
}

/// Gathers the opaque 6-MRT G-buffer and camera matrices and records the single
/// guide-conversion compute pass onto `list` right before NGX RR evaluation.
pub(crate) fn prepare_guides(
    list: &HostList,
    depth_title: This,
    render: [u32; 2],
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
) -> Option<PreparedGuides> {
    let _zone = xiaohu_tracy::zone!("dlss_rr: prepare guides (shadows)");
    let host = crate::host::host()?;
    let cam = match crate::dlssfg::current_camera_view(planes, fov, depth_inverted) {
        Some(c) => c,
        None => {
            record_guide_fallback("title camera unavailable for dispatch");
            return None;
        }
    };
    let depth_copy = match resource::host_copy_made(depth_title) {
        Some(d) => d,
        None => {
            record_guide_fallback("dispatch depth has no host copy");
            return None;
        }
    };
    let frame = crate::queue::presented().saturating_add(1);
    let obs = {
        let map = LATEST_GBUFFER.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&depth_copy.serial).cloned()
    };
    let Some(obs) = obs else {
        record_guide_fallback("no matching 6-MRT G-buffer observed for dispatch depth");
        return None;
    };
    if !is_binding_fresh(obs.frame, frame) {
        record_guide_fallback("observed G-buffer binding is stale");
        return None;
    }
    if obs.size[0] < render[0] || obs.size[1] < render[1] {
        record_guide_fallback("observed G-buffer smaller than render dimensions");
        return None;
    }

    let mut held = Vec::with_capacity(3);
    let pin_gbuf = |slot: GbufferSlot, name: &str, held: &mut Vec<Held>| -> Option<(ID3D12Resource, u32)> {
        let pinned = resource::held_texture(slot.resource)?;
        let raw = pinned.get();
        let copy = resource::host_copy_made(raw)?;
        if copy.serial != slot.serial {
            record_guide_fallback(name);
            return None;
        }
        let tex = crate::dlss::input_resource(list, raw)?.clone();
        held.push(pinned);
        Some((tex, slot.view_format))
    };
    let (diff_tex, diff_fmt) = pin_gbuf(obs.diffuse, "diffuse G-buffer recycled", &mut held)?;
    let (norm_tex, norm_fmt) = pin_gbuf(obs.normals_gloss, "normals G-buffer recycled", &mut held)?;
    let (spec_tex, spec_fmt) = pin_gbuf(obs.specular, "specular G-buffer recycled", &mut held)?;

    let pipe = match guide_pipeline(&host.device) {
        Ok(p) => p,
        Err(why) => {
            record_guide_fallback(&why);
            return None;
        }
    };
    let outputs = match guide_targets(&host.device, render) {
        Ok(t) => t,
        Err(why) => {
            record_guide_fallback(&why);
            return None;
        }
    };
    let slice = match alloc_descriptors(&host.device, 6) {
        Ok(s) => s,
        Err(why) => {
            record_guide_fallback(&why);
            return None;
        }
    };

    let srv2d = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    };
    // SAFETY: live textures pinned by `held` / `outputs`; disjoint slice in shared descriptor ring.
    unsafe {
        host.device.CreateShaderResourceView(
            &diff_tex,
            Some(&srv2d(effective_srv_format(&diff_tex, diff_fmt))),
            slice.cpu(0),
        );
        host.device.CreateShaderResourceView(
            &norm_tex,
            Some(&srv2d(effective_srv_format(&norm_tex, norm_fmt))),
            slice.cpu(1),
        );
        host.device.CreateShaderResourceView(
            &spec_tex,
            Some(&srv2d(effective_srv_format(&spec_tex, spec_fmt))),
            slice.cpu(2),
        );
        let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV::default(),
            },
        };
        for (i, out_tex) in outputs.iter().enumerate() {
            host.device
                .CreateUnorderedAccessView(out_tex, None, Some(&uav_desc), slice.cpu(3 + i));
        }
    }

    let constants = build_guide_constants(render, &cam);
    let to_uav = [
        transition(&outputs[0], GUIDE_REST_STATE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        transition(&outputs[1], GUIDE_REST_STATE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        transition(&outputs[2], GUIDE_REST_STATE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
    ];
    let to_read = [
        transition(&outputs[0], D3D12_RESOURCE_STATE_UNORDERED_ACCESS, GUIDE_REST_STATE),
        transition(&outputs[1], D3D12_RESOURCE_STATE_UNORDERED_ACCESS, GUIDE_REST_STATE),
        transition(&outputs[2], D3D12_RESOURCE_STATE_UNORDERED_ACCESS, GUIDE_REST_STATE),
    ];

    let timing_slot = begin_guide_timing(list);
    crate::cardzones::own(list, "layer: DLSS-RR guide conversion");
    crate::indirect_coalesce::flush(list);
    crate::barriers::drop_covered::opaque(list);
    crate::barriers::dirty_stages::mark_all(list);
    // SAFETY: open command list; resources, pipeline, and descriptor heap are live and kept.
    unsafe {
        list.list.ResourceBarrier(&to_uav);
        list.list.SetDescriptorHeaps(&[Some(slice.heap.clone())]);
        list.list.SetComputeRootSignature(&pipe.root);
        list.list.SetPipelineState(&pipe.pso);
        list.list
            .SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, slice.gpu());
        list.list
            .Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
        list.list.ResourceBarrier(&to_read);
    }
    list.keep(&outputs[0]);
    list.keep(&outputs[1]);
    list.keep(&outputs[2]);

    Some(PreparedGuides {
        diffuse_albedo: outputs[0].clone(),
        specular_albedo: outputs[1].clone(),
        normals_roughness: outputs[2].clone(),
        world_to_view: cam.world_to_view,
        view_to_clip: cam.view_to_clip,
        roughness_packed: true,
        timing_slot,
        _held: held,
    })
}

/// Logs once on the first successful shadows-only DLSS Ray Reconstruction evaluation.
pub(crate) fn log_first_evaluation(preset: u32, render: [u32; 2], output: [u32; 2]) {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        tracing::info!(
            render = format_args!("{}x{}", render[0], render[1]),
            output = format_args!("{}x{}", output[0], output[1]),
            preset = %rr_preset_label(preset),
            shadow_denoiser_bypass = bypass_active(),
            model = %model_summary(),
            guides = "Color, Depth, MotionVectors, DLSS.Input.DiffuseAlbedo (RGBA16F), \
                      DLSS.Input.SpecularAlbedo (RGBA16F EnvBRDFApprox), \
                      GBuffer.Normals (RGBA16F oct24 + packed roughness), \
                      SpecularTracking=none (shadows only; reflections/glass untouched), \
                      WorldToViewMatrix, ViewToClipMatrix",
            "DLSS Ray Reconstruction (shadows): active on first evaluation"
        );
    });
}

/// Diagnostics summary of shadows-only DLSS-RR evaluations and SR fallbacks since the last report.
#[cfg(feature = "diagnostics")]
pub(crate) fn report_summary(frames: f64) -> String {
    let eval = EVALUATED.swap(0, Ordering::Relaxed) as f64 / frames;
    let fall = FALLBACKS.swap(0, Ordering::Relaxed) as f64 / frames;
    format!("RR-shadows {eval:.2} evaluated, {fall:.2} fallback")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rr_shadows_switch_defaults_off_and_prefers_xiaohu_over_victory() {
        let sw = |x: Option<&str>, v: Option<&str>| {
            parse_rr_shadows_switch_in(x.map(OsStr::new), v.map(OsStr::new))
        };
        assert!(!sw(None, None));
        for off in ["", " ", "0", "\"0\"", "off", "OFF", "false", "no", "2", "auto", "shadows"] {
            assert!(!sw(Some(off), None), "{off:?}");
            assert!(!sw(None, Some(off)), "alias {off:?}");
        }
        for on in ["1", " 1 ", "\"1\"", "on", "ON", "true", "True", "yes"] {
            assert!(sw(Some(on), None), "{on:?}");
            assert!(sw(None, Some(on)), "alias {on:?}");
        }
        // XIAOHU_DLSS_RR_SHADOWS wins over VICTORY_DLSS_RR_SHADOWS when non-blank.
        assert!(!sw(Some("0"), Some("1")));
        assert!(sw(Some("1"), Some("0")));
        // Blank primary falls back to alias.
        assert!(sw(Some("  "), Some("1")));
    }

    #[test]
    fn off_path_stays_completely_inactive_by_default() {
        if std::env::var_os("XIAOHU_DLSS_RR_SHADOWS").is_none()
            && std::env::var_os("VICTORY_DLSS_RR_SHADOWS").is_none()
        {
            assert!(!switch_requested());
            assert!(!hooks_active());
            assert!(!ready());
            assert!(!bypass_active());
            assert!(!is_switching_path(true));
            assert!(!is_switching_path(false));
            // Calling note_render_targets with hooks off is a pure no-op.
            note_render_targets(&[], None);
            assert!(
                LATEST_GBUFFER
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty()
            );
        }
    }

    #[test]
    fn hard_vram_guard_refuses_turn_on_below_rr_need_plus_512mb() {
        let rr_need = estimate_rr_vram_bytes([960, 544], [1920, 1080], None);
        // 12 MiB guides + 200 MiB base + ~47.5 MiB output working set ≈ 260 MiB.
        assert!(rr_need >= (250 << 20) && rr_need <= (275 << 20), "rr_need={rr_need}");

        // Higher NGX reported scratch size overrides the conservative model floor.
        let big_ngx = estimate_rr_vram_bytes([960, 544], [1920, 1080], Some(400 << 20));
        let guide_bytes = 960u64 * 544 * 24;
        assert_eq!(big_ngx, (400 << 20) + guide_bytes);

        let budget = 10_000 << 20;
        let required = rr_need + VRAM_TURN_ON_MARGIN_BYTES;

        // Exact required headroom -> allowed.
        let mut g_ok = VramGuard::new();
        assert_eq!(
            g_ok.check_turn_on(
                Some(VramSample {
                    budget,
                    used: budget - required,
                }),
                rr_need,
            ),
            VramGuardVerdict::Allow
        );
        assert!(!g_ok.is_tripped());

        // 1 byte below required headroom -> refused and latched off forever.
        let mut g_refuse = VramGuard::new();
        let used_tight = budget - (required - 1);
        assert_eq!(
            g_refuse.check_turn_on(
                Some(VramSample {
                    budget,
                    used: used_tight,
                }),
                rr_need,
            ),
            VramGuardVerdict::RefuseTurnOn {
                headroom: required - 1,
                required,
                rr_need,
                margin: VRAM_TURN_ON_MARGIN_BYTES,
                budget,
                used: used_tight,
            }
        );
        assert!(g_refuse.is_tripped());
        // Even if VRAM later frees up, guard stays latched off (never flaps).
        assert_eq!(
            g_refuse.check_turn_on(Some(VramSample { budget, used: 0 }), rr_need),
            VramGuardVerdict::AlreadyTripped
        );
    }

    #[test]
    fn hard_vram_guard_turns_off_in_play_below_256mb_and_latches() {
        let budget = 10_000 << 20;
        let mut g = VramGuard::new();

        // Missing or zero budget never falsely trips.
        assert_eq!(g.check_during_play(None), VramGuardVerdict::Allow);
        assert_eq!(
            g.check_during_play(Some(VramSample { budget: 0, used: 0 })),
            VramGuardVerdict::Allow
        );

        // Exactly 256 MiB headroom stays on.
        assert_eq!(
            g.check_during_play(Some(VramSample {
                budget,
                used: budget - VRAM_PLAY_OFF_FLOOR_BYTES,
            })),
            VramGuardVerdict::Allow
        );
        assert!(!g.is_tripped());

        // Dropping 1 byte under 256 MiB immediately turns RR off.
        let used_low = budget - (VRAM_PLAY_OFF_FLOOR_BYTES - 1);
        assert_eq!(
            g.check_during_play(Some(VramSample {
                budget,
                used: used_low,
            })),
            VramGuardVerdict::TurnOffInPlay {
                headroom: VRAM_PLAY_OFF_FLOOR_BYTES - 1,
                floor: VRAM_PLAY_OFF_FLOOR_BYTES,
                budget,
                used: used_low,
            }
        );
        assert!(g.is_tripped());

        // Over-budget usage (`used > budget`, headroom = 0) also turns off cleanly.
        let mut g_over = VramGuard::new();
        assert_eq!(
            g_over.check_during_play(Some(VramSample {
                budget,
                used: budget + (100 << 20),
            })),
            VramGuardVerdict::TurnOffInPlay {
                headroom: 0,
                floor: VRAM_PLAY_OFF_FLOOR_BYTES,
                budget,
                used: budget + (100 << 20),
            }
        );

        // Stays latched off on subsequent checks even if VRAM recovers.
        assert_eq!(
            g.check_during_play(Some(VramSample { budget, used: 0 })),
            VramGuardVerdict::AlreadyTripped
        );
    }

    #[test]
    fn rr_activation_requires_all_five_prerequisites() {
        let base = ActivationInput {
            switch_on: true,
            nvidia_rtx: true,
            dlss_active: true,
            hw_rt_on: true,
            ngx_available: Some(1),
            ngx_needs_driver: Some(0),
        };
        assert_eq!(resolve_activation(base), ActivationStatus::Active);
        assert!(resolve_activation(base).is_active());

        let cases = [
            ActivationInput { switch_on: false, ..base },
            ActivationInput { nvidia_rtx: false, ..base },
            ActivationInput { dlss_active: false, ..base },
            ActivationInput { hw_rt_on: false, ..base },
            ActivationInput { ngx_needs_driver: Some(1), ..base },
            ActivationInput { ngx_available: Some(0), ..base },
            ActivationInput { ngx_available: None, ..base },
        ];
        for input in cases {
            let st = resolve_activation(input);
            assert!(!st.is_active(), "{input:?} should disable RR");
            match st {
                ActivationStatus::Disabled(why) => assert!(!why.is_empty()),
                ActivationStatus::Active => unreachable!(),
            }
        }
    }

    #[test]
    fn default_preset_is_auto_f_and_bypass_requires_both_shadow_patches() {
        assert_eq!(active_rr_preset(), 0);
        assert_eq!(rr_preset_label(active_rr_preset()), "auto (F on current drivers)");
        assert_eq!(rr_preset_label(6), "F");

        assert!(resolve_bypass_activation(true, 2, 2));
        assert!(!resolve_bypass_activation(false, 2, 2));
        assert!(!resolve_bypass_activation(true, 1, 2));
        assert!(!resolve_bypass_activation(true, 0, 0));
    }

    #[test]
    fn cost_window_emits_once_per_second_and_filters_bad_samples() {
        let mut w = CostWindow::new();
        let t0 = Instant::now();
        // Invalid samples are ignored.
        assert_eq!(w.record(t0, f64::NAN, 2.0), None);
        assert_eq!(w.record(t0, 0.2, -1.0), None);
        assert_eq!(w.record(t0, 0.2, 600.0), None);

        // Samples inside the first second accumulate without emitting.
        assert_eq!(w.record(t0, 0.20, 2.00), None);
        assert_eq!(w.record(t0 + Duration::from_millis(400), 0.30, 3.00), None);
        assert_eq!(w.record(t0 + Duration::from_millis(800), 0.10, 2.50), None);

        // Crossing 1.0 s flushes exact averages and max.
        let s = w
            .record(t0 + Duration::from_millis(1050), 0.20, 2.50)
            .expect("1s window summary");
        assert_eq!(s.samples, 4);
        assert!((s.eval_avg_ms - 2.50).abs() < 1e-6);
        assert!((s.eval_max_ms - 3.00).abs() < 1e-6);
        assert!((s.guide_avg_ms - 0.20).abs() < 1e-6);
        assert!((s.total_avg_ms - 2.70).abs() < 1e-6);

        // Next sample < 1 s after flush starts a fresh window.
        assert_eq!(w.record(t0 + Duration::from_millis(1500), 0.15, 1.80), None);
    }

    #[test]
    fn gbuffer_selection_matches_6mrt_title_pass_and_rejects_offscreen_views() {
        let mk = |res: usize, fmt: u32, w: u64, h: u32| GbufferSlot {
            resource: res,
            serial: res as u64,
            view_format: fmt,
            width: w,
            height: h,
        };
        let render = [960u32, 544u32];
        let good_rtvs = [
            mk(1, 29, 960, 544),
            mk(2, 28, 960, 544),
            mk(3, 28, 960, 544),
            mk(4, 28, 960, 544),
            mk(5, 28, 960, 544),
            mk(6, 28, 960, 544),
        ];
        let good_dsv = Some(mk(7, 19, 960, 544));
        assert_eq!(
            match_gbuffer_pass(&TITLE_GBUFFER, &good_rtvs, good_dsv, Some(render)),
            Some(render)
        );
        assert_eq!(
            match_gbuffer_pass(&TITLE_GBUFFER, &good_rtvs[..5], good_dsv, Some(render)),
            None
        );
        let mut bad_fmt = good_rtvs;
        bad_fmt[0].view_format = 28;
        assert_eq!(
            match_gbuffer_pass(&TITLE_GBUFFER, &bad_fmt, good_dsv, Some(render)),
            None
        );
        assert_eq!(match_gbuffer_pass(&TITLE_GBUFFER, &good_rtvs, None, None), None);
        let mut dead_slot = good_rtvs;
        dead_slot[1].serial = 0;
        assert_eq!(
            match_gbuffer_pass(&TITLE_GBUFFER, &dead_slot, good_dsv, Some(render)),
            None
        );
    }

    #[test]
    fn freshness_window_tolerates_parallel_recording_threads() {
        assert!(is_binding_fresh(100, 100));
        assert!(is_binding_fresh(88, 100));
        assert!(!is_binding_fresh(87, 100));
        assert!(is_binding_fresh(104, 100));
        assert!(!is_binding_fresh(105, 100));
    }

    #[test]
    fn guide_constants_pack_valid_camera_and_dimensions() {
        let cam = crate::dlssfg::Camera {
            matrix: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [10.0, 20.0, 30.0, 1.0],
            ],
            near: 0.15,
            far: 10000.0,
            fov_degrees: 60.0,
            aspect: 16.0 / 9.0,
        };
        let mats = crate::dlssfg::camera_matrices_of(&cam, [10000.0, 0.15], 60.0f32.to_radians(), true)
            .expect("valid camera matrices");
        let words = build_guide_constants([960, 544], &mats);
        assert_eq!(words[0], 960);
        assert_eq!(words[1], 544);
        assert_eq!(words[3], 1);
    }

    #[test]
    fn shadows_only_guide_convert_hlsl_compiles_with_d3dcompile() {
        let bc = crate::host::compile(
            GUIDE_CONVERT_HLSL,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        )
        .expect("guide_convert HLSL must compile");
        assert!(!bc.is_empty());
        crate::root_sig_fallback::assert_as_compiled(&bc, GUIDE_CONVERT_HLSL);
    }
}
