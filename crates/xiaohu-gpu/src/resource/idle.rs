//! Opt-in WDDM residency priority demotion for idle committed read-only textures
//! (`XIAOHU_RESIDENCY_IDLE_LOW`, alias `VICTORY_RESIDENCY_IDLE_LOW`, default OFF).
//!
//! When enabled, committed read-only textures (>= 64 KiB) that have not been
//! drawn or transitioned for [`IDLE_FRAMES`] frames are demoted in bounded
//! batches to `D3D12_RESIDENCY_PRIORITY_LOW` via `ID3D12Device1::SetResidencyPriority`,
//! and promoted back to `D3D12_RESIDENCY_PRIORITY_NORMAL` on their next use.
//! When off, zero tracking entries are recorded and zero D3D12 calls are made.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESIDENCY_PRIORITY, D3D12_RESIDENCY_PRIORITY_LOW, D3D12_RESIDENCY_PRIORITY_NORMAL,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ID3D12Device1, ID3D12Pageable, ID3D12Resource,
};
use windows::core::Interface;

use super::HostTexture;

const MIN_BYTES: u64 = 64 << 10;
const IDLE_FRAMES: u64 = 120;
const SWEEP_CADENCE: u64 = 30;
const MAX_BATCH: usize = 64;

const WRITABLE_FLAGS: u32 = (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0
    | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0
    | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0) as u32;

static ENABLED: OnceLock<bool> = OnceLock::new();
static CURRENT_FRAME: AtomicU64 = AtomicU64::new(0);
static LOWERED: AtomicU64 = AtomicU64::new(0);
static RAISED: AtomicU64 = AtomicU64::new(0);
static PROOF_LOGGED: AtomicBool = AtomicBool::new(false);
static TRACKED: Mutex<Vec<Weak<HostTexture>>> = Mutex::new(Vec::new());

pub(super) fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        let on = xiaohu_core::switch::on_either(
            "XIAOHU_RESIDENCY_IDLE_LOW",
            "VICTORY_RESIDENCY_IDLE_LOW",
        );
        if on {
            tracing::info!(
                idle_frames = IDLE_FRAMES,
                min_kb = MIN_BYTES >> 10,
                "residency: lowering WDDM priority for idle read-only textures enabled (XIAOHU_RESIDENCY_IDLE_LOW=1)"
            );
        }
        on
    })
}

pub(super) fn current_frame() -> u64 {
    CURRENT_FRAME.load(Ordering::Relaxed)
}

pub(super) fn eligible(pooled: bool, has_pool_span: bool, flags: u32, allocation_bytes: u64) -> bool {
    !pooled && !has_pool_span && (flags & WRITABLE_FLAGS == 0) && allocation_bytes >= MIN_BYTES
}

pub(super) fn should_demote(frame: u64, last_drawn: u64, already_low: bool) -> bool {
    !already_low && frame.saturating_sub(last_drawn) >= IDLE_FRAMES
}

pub(super) fn register(tex: &Arc<HostTexture>) {
    if !enabled() {
        return;
    }
    if !eligible(tex.pooled, tex.pool_span.is_some(), tex.flags, tex.allocation_bytes) {
        return;
    }
    tex.last_drawn
        .store(CURRENT_FRAME.load(Ordering::Relaxed), Ordering::Relaxed);
    let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
    tracked.push(Arc::downgrade(tex));
}

pub(super) fn note_drawn(tex: &HostTexture) {
    if !enabled() {
        return;
    }
    tex.last_drawn
        .store(CURRENT_FRAME.load(Ordering::Relaxed), Ordering::Relaxed);
    if tex.residency_low.swap(false, Ordering::AcqRel) {
        if set_priority(std::slice::from_ref(&tex.texture), D3D12_RESIDENCY_PRIORITY_NORMAL) {
            RAISED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(crate) fn tick(frame: u64) {
    if !enabled() {
        return;
    }
    CURRENT_FRAME.store(frame, Ordering::Relaxed);
    if !frame.is_multiple_of(SWEEP_CADENCE) {
        return;
    }
    let candidates: Vec<Arc<HostTexture>> = {
        let mut tracked = TRACKED.lock().unwrap_or_else(|e| e.into_inner());
        let mut batch = Vec::new();
        tracked.retain(|weak| {
            let Some(tex) = weak.upgrade() else {
                return false;
            };
            if batch.len() < MAX_BATCH
                && should_demote(
                    frame,
                    tex.last_drawn.load(Ordering::Relaxed),
                    tex.residency_low.load(Ordering::Acquire),
                )
            {
                batch.push(tex);
            }
            true
        });
        batch
    };
    if candidates.is_empty() {
        return;
    }
    let mut to_lower: Vec<Arc<HostTexture>> = Vec::with_capacity(candidates.len());
    for tex in candidates {
        if !tex.residency_low.swap(true, Ordering::AcqRel) {
            to_lower.push(tex);
        }
    }
    if to_lower.is_empty() {
        return;
    }
    let resources: Vec<ID3D12Resource> = to_lower.iter().map(|t| t.texture.clone()).collect();
    if set_priority(&resources, D3D12_RESIDENCY_PRIORITY_LOW) {
        let lowered = LOWERED.fetch_add(to_lower.len() as u64, Ordering::Relaxed) + to_lower.len() as u64;
        if !PROOF_LOGGED.swap(true, Ordering::Relaxed) {
            tracing::info!(
                lowered,
                raised = RAISED.load(Ordering::Relaxed),
                frame,
                "residency: demoted idle read-only textures to D3D12_RESIDENCY_PRIORITY_LOW"
            );
        }
    } else {
        for tex in to_lower {
            tex.residency_low.store(false, Ordering::Release);
        }
    }
}

fn set_priority(resources: &[ID3D12Resource], priority: D3D12_RESIDENCY_PRIORITY) -> bool {
    let Some(host) = crate::host::host() else {
        return false;
    };
    let Ok(device1) = host.device.cast::<ID3D12Device1>() else {
        return false;
    };
    let mut pageables: Vec<Option<ID3D12Pageable>> = Vec::with_capacity(resources.len());
    for res in resources {
        let Ok(pageable) = res.cast::<ID3D12Pageable>() else {
            return false;
        };
        pageables.push(Some(pageable));
    }
    let priorities = vec![priority; pageables.len()];
    // SAFETY: `pageables` and `priorities` have equal length and live COM objects on `device1`.
    unsafe {
        device1.SetResidencyPriority(
            pageables.len() as u32,
            pageables.as_ptr(),
            priorities.as_ptr(),
        )
    }
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eligibility_only_accepts_committed_readonly_textures_above_threshold() {
        assert!(eligible(false, false, 0, MIN_BYTES));
        assert!(!eligible(true, false, 0, MIN_BYTES));
        assert!(!eligible(false, true, 0, MIN_BYTES));
        assert!(!eligible(false, false, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 as u32, MIN_BYTES));
        assert!(!eligible(false, false, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 as u32, MIN_BYTES));
        assert!(!eligible(false, false, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 as u32, MIN_BYTES));
        assert!(!eligible(false, false, 0, MIN_BYTES - 1));
    }

    #[test]
    fn demote_predicate_respects_idle_window_and_existing_state() {
        assert!(!should_demote(100, 10, false));
        assert!(should_demote(130, 10, false));
        assert!(!should_demote(130, 10, true));
        assert!(!should_demote(10, 50, false));
    }
}
