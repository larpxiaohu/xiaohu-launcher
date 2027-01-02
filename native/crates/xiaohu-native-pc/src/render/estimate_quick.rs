//! The light estimate's points gathered in less time, the same light ([`ESTIMATE_QUICK`]; `docs/PC_RENDER.md`, "Without rays").
//!
//! Each of 160x90 points takes the light of all 2,304 cells in one thread, which is the dearest part of [`super::estimate`]. `shaders/estimate_quick.hlsl` shares
//! a point's cells out among four threads and reads them as constants. What it puts where is the same as `place`, `gather`, `gather_half` and `gather_more` of
//! `shaders/estimate.hlsl` do, so whatever runs behind it does not know the difference. Only behind the engine's resolve: where the points are gathered for the
//! setting for reflections it is as before.
//!
//! The programs stand in this one (no shader pack has them). Their files are empty until somebody compiles them.
use std::sync::OnceLock;

use super::estimate::{barrier, compute_pso};
use super::*;
use crate::engine::parts::ESTIMATE_QUICK;

const CODE: [&[u8]; 4] = [
    include_bytes!("../../shaders/estimate_place_quick.dxil"),
    include_bytes!("../../shaders/estimate_gather_quick.dxil"),
    include_bytes!("../../shaders/estimate_gather_quick_half.dxil"),
    include_bytes!("../../shaders/estimate_gather_quick_more.dxil"),
];
/// What each is called where the card's time goes by names.
const NAMES: [&str; 4] = ["light estimate: place, quick", "light estimate: gather, quick", "light estimate: gather half, quick", "light estimate: gather more, quick"];
const PLACE: usize = 0;
const GATHER: usize = 1;
const HALF: usize = 2;
const MORE: usize = 3;
/// Where in the cells' buffer the slow mean lies, with the places of the cells behind it (`CELLS` in the shaders, 16 bytes each). Constants begin at 256 bytes.
const PLACES_AT: u64 = 64 * 36 * 16;

/// What runs, in order, and in how many groups. With `half` every other point, as the forms that were there have it.
fn passes(half: bool) -> [(usize, [u32; 3]); 3] {
    [(PLACE, [8, 9, 1]), if half { (HALF, [5, 45, 1]) } else { (GATHER, [5, 90, 1]) }, (MORE, [450, 1, 3])]
}

/// Whether this is there: only without rays, and only with its programs.
fn gathers(rays: bool) -> bool {
    if rays || !ESTIMATE_QUICK.wanted() {
        return false;
    }
    if !has_quick() {
        ESTIMATE_QUICK.is_not("shaders/estimate_place_quick.dxil and the three that go with it were never compiled");
        return false;
    }
    ESTIMATE_QUICK.is_there("our own light around is gathered by four threads for each point, which read its cells as constants");
    true
}

pub(super) fn has_quick() -> bool {
    CODE.iter().all(|code| !code.is_empty())
}

struct Made {
    signature: ID3D12RootSignature,
    programs: Vec<ID3D12PipelineState>,
}

impl Made {
    fn new(device: &ID3D12Device) -> Result<Made, String> {
        // SAFETY: plain creation; a program of ours, whose root signature stands in it.
        let signature: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, CODE[0]) }.map_err(err("the quick estimate's root signature"))?;
        let programs = CODE.iter().map(|code| compute_pso(device, &signature, code)).collect::<Result<Vec<_>, _>>()?;
        Ok(Made { signature, programs })
    }
}

/// What the renderer keeps for it.
pub(super) struct Quick {
    pub(super) on: AtomicBool,
    made: OnceLock<Option<Made>>,
}

impl Quick {
    pub(super) fn new(rays: bool) -> Quick {
        Quick { on: AtomicBool::new(gathers(rays)), made: OnceLock::new() }
    }
}

impl Recorder {
    /// Gathers the points from the depth at the slot `depth`, of `size`; `image` is the slot of what the engine's program wrote, which nothing here touches.
    /// `half`: every other point alone, with the bit that says which of them. Whether it was done; if not, nothing was recorded.
    ///
    /// # Safety
    /// As for the passes of [`super::estimate`]: an open list with the views' heap, and what the two slots show is in the layouts they need.
    pub(super) unsafe fn gather_quickly(&mut self, list: &ID3D12GraphicsCommandList7, depth: u32, image: u32, size: [u32; 2], half: Option<u32>) -> bool {
        let r = self.shared();
        if !r.estimate.quick.on.load(Relaxed) || !ESTIMATE_QUICK.works() {
            return false;
        }
        let make = || Made::new(&r.device).inspect_err(|e| tracing::warn!("light estimate: not quicker: {e}")).ok();
        let (Some(made), Some(estimate)) = (r.estimate.quick.made.get_or_init(make).as_ref(), self.passes()) else { return false };
        let set = [0, 0, size[0], size[1], half.unwrap_or(0), 0];
        let [cells, points] = estimate.kept();
        // SAFETY: a list with the views' heap; what the slots show is in place, by the caller; buffers and programs that live as long as the renderer.
        unsafe {
            barrier(list, true);
            list.SetComputeRootSignature(&made.signature);
            list.SetComputeRoot32BitConstants(0, set.len() as u32, set.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, r.views.card(depth));
            list.SetComputeRootDescriptorTable(2, r.views.card(image));
            let at = cells.GetGPUVirtualAddress();
            list.SetComputeRootUnorderedAccessView(3, at);
            list.SetComputeRootUnorderedAccessView(4, points.GetGPUVirtualAddress());
            list.SetComputeRootConstantBufferView(5, at);
            list.SetComputeRootConstantBufferView(6, at + PLACES_AT);
            for (n, [x, y, z]) in passes(half.is_some()) {
                // (Beside the numbers of the estimate's own parts, and of the cover's.)
                self.timed(1 << 61 | 1 << 9 | n as u64, || format!("our own: {}", NAMES[n]));
                list.SetPipelineState(&made.programs[n]);
                list.Dispatch(x, y, z);
                // (For everything: the cells are constants to the next one, and the one before wrote to the same buffer, if elsewhere in it.)
                barrier(list, true);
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
    fn every_point_and_every_cell_has_its_threads() {
        let text = include_str!("../../shaders/estimate_quick.hlsl");
        let number = |name: &str| text.split(&format!("#define {name} ")).nth(1).unwrap().split_whitespace().next().unwrap().parse::<u32>().unwrap();
        let (wave, slices) = (number("WAVE"), number("SLICES"));
        assert_eq!(64 * 36 % slices, 0);
        // What the threads of a group hand to each other has room there: 32 KiB.
        assert!(wave * slices * 4 * 16 <= 32 << 10);
        for half in [false, true] {
            let [(place, cells), (gather, points), (more, list)] = passes(half);
            assert_eq!((place, gather, more), (PLACE, if half { HALF } else { GATHER }, MORE));
            assert_eq!([cells[0] * 8, cells[1] * 4], [64, 36]);
            assert_eq!([points[0] * wave, points[1] * if half { 2 } else { 1 }], [160, 90]);
            // No point lists more than three other surfaces.
            assert_eq!(list[0] * wave * list[2], 3 * 160 * 90);
        }
        // The constants begin where constants may, and neither of the two is longer than they may be.
        assert_eq!((PLACES_AT % 256, PLACES_AT + 16 <= 64 << 10), (0, true));
        let whole = include_str!("../../shaders/estimate.hlsl");
        assert!(whole.contains("#define CX 64\n#define CY 36\n") && whole.contains("#define PX 160\n#define PY 90\n"));
    }
}
