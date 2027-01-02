//! Two-level hierarchical light gather (`ESTIMATE_HIER`; `docs/PC_RENDER.md`, "Without rays").
//!
//! Built on [`super::estimate_quick`]: `coarse` merges each 4x4 block of fine cells into 16x9 coarse blocks right behind `mean` (splitting
//! mixed-depth blocks into near and far strata so a foreground surface never mixes with the sky behind it). Each point sums all 144 coarse blocks
//! (loaded once into groupshared) plus a C1-blended 3x3 fine window around itself (`shaders/estimate_hier.hlsl`). `place_hier` coalesces both
//! depth loads and `cells[DEPTHS]` stores (75 threads per cell), and `others_at_lean` removes the 126-register local array spill of `others_at`.
//!
//! The programs stand in this crate (no shader pack has them). Their `.dxil` files are empty until compiled with `compile-hier.ps1`.
use std::sync::OnceLock;

use super::estimate::{barrier, compute_pso};
use super::*;
use crate::engine::parts::ESTIMATE_HIER;

const CODE: [&[u8]; 5] = [
    include_bytes!("../../shaders/estimate_coarse.dxil"),
    include_bytes!("../../shaders/estimate_place_hier.dxil"),
    include_bytes!("../../shaders/estimate_gather_hier.dxil"),
    include_bytes!("../../shaders/estimate_gather_hier_half.dxil"),
    include_bytes!("../../shaders/estimate_gather_hier_more.dxil"),
];
/// What each is called where the card's time goes by names.
const NAMES: [&str; 5] = [
    "light estimate: coarse",
    "light estimate: place, hier",
    "light estimate: gather, hier",
    "light estimate: gather half, hier",
    "light estimate: gather more, hier",
];
const COARSE: usize = 0;
const PLACE: usize = 1;
const GATHER: usize = 2;
const HALF: usize = 3;
const MORE: usize = 4;
/// Where in the cells' buffer the slow mean lies, with the places of the cells behind it (`CELLS` in the shaders, 16 bytes each). Constants begin at 256 bytes.
const PLACES_AT: u64 = 64 * 36 * 16;

/// Passes behind `Role::Resolves`, in order, with group counts.
fn passes(half: bool) -> [(usize, [u32; 3]); 3] {
    [(PLACE, [64, 36, 1]), if half { (HALF, [5, 45, 1]) } else { (GATHER, [5, 90, 1]) }, (MORE, [450, 1, 3])]
}

/// Whether this is there: only without rays, and only with its programs.
fn gathers(rays: bool) -> bool {
    if rays || !ESTIMATE_HIER.wanted() {
        return false;
    }
    if !has_hier() {
        ESTIMATE_HIER.is_not("shaders/estimate_coarse.dxil and the four that go with it were never compiled");
        return false;
    }
    ESTIMATE_HIER.is_there("our own light around is gathered from 16x9 coarse cells and a smooth 3x3 fine window");
    true
}

pub(super) fn has_hier() -> bool {
    CODE.iter().all(|code| !code.is_empty())
}

struct Made {
    signature: ID3D12RootSignature,
    programs: Vec<ID3D12PipelineState>,
}

impl Made {
    fn new(device: &ID3D12Device) -> Result<Made, String> {
        // SAFETY: plain creation; a program of ours, whose root signature stands in each of them.
        let signature: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, CODE[0]) }.map_err(err("the hierarchical estimate's root signature"))?;
        let programs = CODE.iter().map(|code| compute_pso(device, &signature, code)).collect::<Result<Vec<_>, _>>()?;
        Ok(Made { signature, programs })
    }
}

/// What the renderer keeps for it.
pub(super) struct Hier {
    pub(super) on: AtomicBool,
    /// Since which frame the coarse cells have been made behind `mean` in every frame that keeps light (0: they are not, as where the part is held off). The
    /// points of that very frame may not go by them yet: it gathers before it keeps, whoever records the two first.
    since: AtomicU64,
    made: OnceLock<Option<Made>>,
}

impl Hier {
    pub(super) fn new(rays: bool) -> Hier {
        Hier { on: AtomicBool::new(gathers(rays)), since: AtomicU64::new(0), made: OnceLock::new() }
    }
}

impl Recorder {
    /// Builds the 16x9 coarse cells behind `mean` in `Role::Keeps`. If the part is held off (e.g. during turns), marks coarse cells stale so
    /// `gather_hier` falls back cleanly on the first frame of the next on-turn.
    ///
    /// # Safety
    /// Behind `Keep` and `Mean` of `Role::Keeps` (with their UAV barrier already emitted).
    pub(super) unsafe fn make_coarse(&mut self, list: &ID3D12GraphicsCommandList7, image: u32, size: [u32; 2]) {
        let r = self.shared();
        let since = &r.estimate.hier.since;
        if !r.estimate.hier.on.load(Relaxed) || !ESTIMATE_HIER.works() {
            return since.store(0, Release);
        }
        let make = || Made::new(&r.device).inspect_err(|e| tracing::warn!("light estimate: not hierarchical: {e}")).ok();
        let (Some(made), Some(estimate)) = (r.estimate.hier.made.get_or_init(make).as_ref(), self.passes()) else {
            return since.store(0, Release);
        };
        let set = [0, 0, size[0], size[1], 0, 0];
        let [cells, points] = estimate.kept();
        // SAFETY: `cells` is a live buffer of ours; asking for its address changes nothing.
        let at = unsafe { cells.GetGPUVirtualAddress() };
        // SAFETY: an open list with the views' heap; `Keep` and `Mean` have finished behind their barrier.
        unsafe {
            list.SetComputeRootSignature(&made.signature);
            list.SetComputeRoot32BitConstants(0, set.len() as u32, set.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, r.views.card(image));
            list.SetComputeRootDescriptorTable(2, r.views.card(image));
            list.SetComputeRootUnorderedAccessView(3, at);
            list.SetComputeRootUnorderedAccessView(4, points.GetGPUVirtualAddress());
            list.SetComputeRootConstantBufferView(5, at);
            list.SetComputeRootConstantBufferView(6, at + PLACES_AT);
            self.timed(1 << 61 | 1 << 10 | COARSE as u64, || format!("our own: {}", NAMES[COARSE]));
            list.SetPipelineState(&made.programs[COARSE]);
            list.Dispatch(2, 2, 1);
            barrier(list, false);
        }
        // (Only the first of a row is noted.)
        let _ = since.compare_exchange(0, r.space.frames().max(1), Release, Relaxed);
        self.forget_state(1);
        self.waits_for_ours();
    }

    /// Gathers the points hierarchically from `depth` (`size`); returns `true` if recorded (leaving a global barrier behind `gather_hier_more`).
    ///
    /// # Safety
    /// As [`Recorder::gather_quickly`].
    pub(super) unsafe fn gather_hier(&mut self, list: &ID3D12GraphicsCommandList7, depth: u32, image: u32, size: [u32; 2], half: Option<u32>) -> bool {
        let r = self.shared();
        let since = r.estimate.hier.since.load(Acquire);
        if !r.estimate.hier.on.load(Relaxed) || !ESTIMATE_HIER.works() || since == 0 || r.space.frames() <= since {
            return false;
        }
        let make = || Made::new(&r.device).inspect_err(|e| tracing::warn!("light estimate: not hierarchical: {e}")).ok();
        let (Some(made), Some(estimate)) = (r.estimate.hier.made.get_or_init(make).as_ref(), self.passes()) else { return false };
        let set = [0, 0, size[0], size[1], half.unwrap_or(0), 0];
        let [cells, points] = estimate.kept();
        // SAFETY: `cells` is a live buffer of ours; asking for its address changes nothing.
        let at = unsafe { cells.GetGPUVirtualAddress() };
        // SAFETY: an open list with the views' heap; depth and image are in place; buffers and programs live as long as the renderer.
        unsafe {
            barrier(list, true);
            list.SetComputeRootSignature(&made.signature);
            list.SetComputeRoot32BitConstants(0, set.len() as u32, set.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, r.views.card(depth));
            list.SetComputeRootDescriptorTable(2, r.views.card(image));
            list.SetComputeRootUnorderedAccessView(3, at);
            list.SetComputeRootUnorderedAccessView(4, points.GetGPUVirtualAddress());
            list.SetComputeRootConstantBufferView(5, at);
            list.SetComputeRootConstantBufferView(6, at + PLACES_AT);
            for (n, [x, y, z]) in passes(half.is_some()) {
                self.timed(1 << 61 | 1 << 10 | n as u64, || format!("our own: {}", NAMES[n]));
                list.SetPipelineState(&made.programs[n]);
                list.Dispatch(x, y, z);
                // `place_hier` writes `cells[DEPTHS]` (same buffer as CBVs `b1`/`b2`), and `gather_hier*` writes `points` read by the next pass.
                barrier(list, n == PLACE);
            }
        }
        self.forget_state(1);
        self.waits_for_ours();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coarse_layout_and_groups_fit() {
        let text = include_str!("../../shaders/estimate_hier.hlsl");
        let quick = include_str!("../../shaders/estimate_quick.hlsl");
        let number = |src: &str, name: &str| src.split(&format!("#define {name} ")).nth(1).unwrap().split_whitespace().next().unwrap().parse::<u32>().unwrap();
        let (ccx, ccy) = (number(text, "CCX"), number(text, "CCY"));
        let (wave, slices) = (number(quick, "WAVE"), number(quick, "SLICES"));
        assert_eq!((ccx, ccy, 64 / ccx, 36 / ccy), (16, 9, 4, 4));
        assert_eq!((ccx * ccy) % slices, 0);
        // Groupshared budget: found (8 KiB) + coarse 2 strata (9 KiB) + tile_zs (32 * 37 * 4 B = 4,736 B) <= 32 KiB.
        assert!(wave * slices * 4 * 16 + ccx * ccy * 4 * 16 + wave * 37 * 4 <= 32 << 10);
        for half in [false, true] {
            let [(place, cells), (gather, points), (more, list)] = passes(half);
            assert_eq!((place, gather, more), (PLACE, if half { HALF } else { GATHER }, MORE));
            assert_eq!(cells, [64, 36, 1]);
            assert_eq!([points[0] * wave, points[1] * if half { 2 } else { 1 }], [160, 90]);
            assert_eq!(list[0] * wave * list[2], 3 * 160 * 90);
        }
        assert_eq!((PLACES_AT % 256, PLACES_AT + 16 <= 64 << 10), (0, true));
        // `cells` buffer holds all 4 coarse arrays behind WHOLE + 1 + CELLS.
        assert_eq!(super::super::estimate::CELL_BYTES, (79 * 64 * 36 + 2 + 4 * u64::from(ccx * ccy)) * 16);
        assert!(text.contains("#define COARSE_NEAR_L (WHOLE + 1 + CELLS)"));
        assert!(text.contains("#define COARSE_FAR_P  (COARSE_FAR_L + COARSE)"));
    }
}
