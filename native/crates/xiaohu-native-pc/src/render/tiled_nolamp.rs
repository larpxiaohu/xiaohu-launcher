//! Bit-exact 0-lamp form of `PS_PBR_MATERIAL_STANDARD` (`1cd9bc634417a981`, `XIAOHU_NATIVE_PC_TILED_NOLAMP=1`, `tiled_nolamp`
//! among the parts that take turns; on by itself via `SAVINGS` on NVIDIA cards).
//!
//! At 2560x1440 `1cd9bc63` runs for 1.0 to 1.3 ms because its 3,200-line local-lamp cluster loop inflates live registers to
//! 129 to 176 per thread (11 to 13 of 48 warps), even on daytime frames where `tex295` slice 0 has `0xffffffff` in every tile
//! and the loop never executes.
//!
//! Here a tiny compute gate (`shaders/tiled_nolamp_gate.hlsl`) scans slice 0 of `tex295` (`t13 = s1+0x140`, already bound in
//! `1cd9bc63`'s graphics table and in SRV layout behind `CS_ShadowMaskPrune`) and writes two `ExecuteIndirect` count words
//! `[nolamp_count, full_count]`: `[1, 0]` when every visible 8x8 tile has `0xffffffff`, `[0, 1]` as soon as any tile has a
//! local lamp. Both `ExecuteIndirect` calls share the title's own draw-argument buffer — zero CPU-GPU sync, zero false
//! positives, 100 % bit-exact, and strictly NVIDIA-only (Radeon packs use a different binding layout and stay untouched).
//!
//! Our pixel stand-in (`shaders/programs/1cd9bc634417a981.nolamp.pixel.hlsl`) is compiled on a background thread through
//! [`super::stand_in::GraphicsStandIn`] using the stock pipeline's own `Recipe` (same root signature, `VS_TiledLighting`,
//! `rectangles` GS, render targets, depth-stencil, blend, rasterizer, and sample state), so nothing ever stalls while it
//! compiles and stock `1cd9bc63` draws until ready.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::AcqRel};

use super::estimate::compute_pso;
use crate::render::desc::Stage;
use crate::render::stand_in::{GraphicsStandIn, PixelWants, Place};
use super::*;
use crate::engine::parts::TILED_NOLAMP;
use crate::render::rays::own_buffer;

/// `PS_PBR_MATERIAL_STANDARD`.
pub(super) const HASH: u64 = 0x1cd9_bc63_4417_a981;

pub(super) const NOLAMP_PROGRAM: &[u8] = include_bytes!("../../shaders/programs/1cd9bc634417a981.nolamp.dxil");
const GATE_CODE: &[u8] = include_bytes!("../../shaders/tiled_nolamp_gate.dxil");

/// Where `1cd9bc63` binds `tex295` (slice 0: per-tile local-lamp cluster head, `0xffffffff` when empty).
const LAMPS_VIEW: (u8, u32, u8) = (1, 10, 132);

/// Exact bindings of `1cd9bc634417a981` in the NVIDIA tabled `render.pack` (`bind 1320`).
const CONSTANTS: &[Place] = &[(0, 178), (0, 177)];
const RAW: &[Place] = &[(0, 24), (1, 4), (0, 22), (1, 0), (0, 44)];
const READ: &[Place] = &[
    (0, 27), (0, 10), (0, 30), (1, 3), (0, 7), (0, 42), (0, 21), (0, 29),
    (0, 100), (0, 121), (0, 145), (0, 110), (0, 95), (1, 10), (0, 72), (0, 155),
    (0, 84), (0, 93), (0, 153), (0, 54), (0, 55), (0, 57), (0, 61), (0, 67),
    (0, 73), (0, 83), (0, 94), (0, 101), (0, 116), (0, 117), (0, 124), (0, 125),
    (0, 126), (0, 132), (0, 134), (0, 146), (0, 156), (0, 160), (0, 164), (1, 9), (0, 4),
];

static NOLAMP_BY_HAND: GraphicsStandIn = GraphicsStandIn::new(
    "tiled lighting without lamps (1cd9bc63)",
    NOLAMP_PROGRAM,
    PixelWants {
        constants: CONSTANTS,
        raw: RAW,
        read: READ,
        written: &[],
        shifts: 16,
        table_0: Some(8),
        table_1: Some(9),
        zero: Some(15),
        system: true,
        static_samplers: 5,
    },
);

/// Ring buffer slots (16 bytes each: `[nolamp_count, full_count, 0, 0]`). Each draw seeds its own slot to `[1, 0]`
/// via an 8-byte `CopyBufferRegion` and reads back the completed GPU outcome from 32 draws ago without any CPU-GPU stall.
const RUNS: u32 = 64;
const EACH: u32 = 16;

/// Visible 8x8 tile extent `[x, y]` covering `[TopLeftX..TopLeftX+Width, TopLeftY..TopLeftY+Height]`.
/// Returns `[0, 0]` for empty or non-finite viewports so the caller falls back to the stock draw.
fn tile_extent(x: f32, y: f32, w: f32, h: f32) -> [u32; 2] {
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return [0, 0];
    }
    let max_x = (x.max(0.0) + w).ceil() as u32;
    let max_y = (y.max(0.0) + h).ceil() as u32;
    [max_x.div_ceil(8), max_y.div_ceil(8)]
}

/// Completed GPU outcomes (lagged by `RUNS / 2` draws, stall-free) and draws that fell back to stock on CPU.
static NO_LAMP_FRAMES: AtomicU64 = AtomicU64::new(0);
static WITH_LAMP_FRAMES: AtomicU64 = AtomicU64::new(0);
static STOCK_FALLBACK: AtomicU64 = AtomicU64::new(0);

/// Whether the part is enabled on an NVIDIA card with both compiled stand-in shaders present.
#[inline]
pub(super) fn active() -> bool {
    active_with(TILED_NOLAMP.on(), crate::render::card::is_nvidias(), crate::render::card::radeon().is_none(), NOLAMP_BY_HAND.has_program(), !GATE_CODE.is_empty())
}

#[inline]
fn active_with(part_on: bool, nvidia: bool, not_radeon: bool, has_pixel: bool, has_gate: bool) -> bool {
    part_on && nvidia && not_radeon && has_pixel && has_gate
}

/// For the periodic renderer log: how many frames ran without lamps vs with lamps since the last line.
pub(in crate::render) fn line() -> Option<String> {
    said(NO_LAMP_FRAMES.swap(0, Relaxed), WITH_LAMP_FRAMES.swap(0, Relaxed), STOCK_FALLBACK.swap(0, Relaxed))
}

fn said(no_lamp: u64, with_lamp: u64, stock: u64) -> Option<String> {
    (no_lamp + with_lamp + stock > 0).then(|| {
        format!(
            "tiled lighting without lamps: {no_lamp} frames without lamps, {with_lamp} with lamps, {stock} stock \
             (XIAOHU_NATIVE_PC_TILED_NOLAMP=0: always stock)"
        )
    })
}

/// Exact `RawShifts` bit indices hardcoded by `begins_early(k)` in `1cd9bc634417a981.nolamp.pixel.hlsl`:
/// root raw SRVs `t128..t132` carry `0..=4`, and tabled raw SRVs `t4..t7` carry `11, 10, 9, 8`.
const TABLED_RAW_SHIFTS: [(u8, u32, u8); 4] = [(0, 7, 11), (0, 42, 10), (0, 21, 9), (0, 29, 8)];

/// Whether `stage` binds `tex295` (`t13 = s1+0x140`, `Texture3D<uint4>`) and carries the exact `RawShifts` bit indices
/// expected by `1cd9bc634417a981.nolamp.pixel.hlsl`.
fn pixel_stage_ok(stage: &StagePlan) -> bool {
    let has_lamps = stage.srvs.iter().flat_map(|run| &run.views).any(|(_, v)| (v.slot, v.entry, v.shape) == LAMPS_VIEW);
    let root_shifts_ok = stage.raw_srvs.len() == RAW.len() && stage.raw_srvs.iter().enumerate().all(|(i, s)| s.shift_index == i as u8);
    let tabled_shifts_ok = TABLED_RAW_SHIFTS
        .iter()
        .all(|&(slot, entry, shift)| stage.srvs.iter().flat_map(|run| &run.views).any(|(_, v)| (v.slot, v.entry, v.shift_index) == (slot, entry, shift)));
    has_lamps && root_shifts_ok && tabled_shifts_ok
}

/// Whether `plan` has a `Stage::Pixel` stage matching `tex295` and the exact `RawShifts` indices of our 0-lamp shader.
fn binds_lamps(plan: &Plan) -> bool {
    plan.stages.iter().find(|s| s.stage == Stage::Pixel).is_some_and(pixel_stage_ok)
}

/// Narrow buffer barrier on `counts` alone (avoids GPU-wide `D3D12_GLOBAL_BARRIER` flushes inside the lighting pass).
fn counts_barrier(
    counts: &ID3D12Resource,
    sync_before: D3D12_BARRIER_SYNC,
    sync_after: D3D12_BARRIER_SYNC,
    access_before: D3D12_BARRIER_ACCESS,
    access_after: D3D12_BARRIER_ACCESS,
) -> D3D12_BUFFER_BARRIER {
    D3D12_BUFFER_BARRIER {
        SyncBefore: sync_before,
        SyncAfter: sync_after,
        AccessBefore: access_before,
        AccessAfter: access_after,
        // SAFETY: `counts` lives for the process in `GATE`; lent without refcount bump (as `render/passes.rs`).
        pResource: unsafe { std::mem::transmute_copy(counts) },
        Offset: 0,
        Size: u64::MAX,
    }
}

fn host_buffer(device: &ID3D12Device, heap: D3D12_HEAP_TYPE, bytes: u64) -> Result<(ID3D12Resource, *mut u32), String> {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..Default::default()
    };
    let properties = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let device10: ID3D12Device10 = device.cast().map_err(err("the device is no ID3D12Device10"))?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain committed host-visible buffer creation.
    unsafe { device10.CreateCommittedResource3(&properties, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, None, &mut made) }
        .map_err(err("tiled nolamp host buffer"))?;
    let made = made.ok_or("no tiled nolamp host buffer")?;
    let mut ptr = std::ptr::null_mut();
    // SAFETY: persistent map for a single-subresource linear buffer kept alive for process lifetime.
    unsafe { made.Map(0, None, Some(&mut ptr)) }.map_err(err("map tiled nolamp host buffer"))?;
    Ok((made, ptr.cast()))
}

struct Gate {
    signature: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    counts: ID3D12Resource,
    seed: ID3D12Resource,
    readback: ID3D12Resource,
    readback_ptr: *const u32,
    next: AtomicU32,
}

// SAFETY: D3D12 objects are free-threaded; `readback_ptr` points into persistently mapped `readback` owned by `Gate`.
unsafe impl Send for Gate {}
// SAFETY: as above; slot indices are strictly serialized by `next` with `RUNS / 2` frame lag.
unsafe impl Sync for Gate {}

impl Gate {
    fn new(device: &ID3D12Device) -> Result<Gate, String> {
        let bytes = u64::from(RUNS * EACH);
        // SAFETY: plain creation from our shader's embedded root signature.
        let signature: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, GATE_CODE) }.map_err(err("tiled nolamp gate root signature"))?;
        let pipeline = compute_pso(device, &signature, GATE_CODE)?;
        let counts = own_buffer(device, bytes)?;
        // One 16-byte upload slot `[1, 0, 0, 0]` copied per draw into `counts[at]`, making every command list self-contained.
        let (seed, seed_ptr) = host_buffer(device, D3D12_HEAP_TYPE_UPLOAD, u64::from(EACH))?;
        // SAFETY: `seed_ptr` covers 4 u32 words (`EACH` bytes).
        unsafe {
            seed_ptr.write(1);
            seed_ptr.add(1).write(0);
            seed_ptr.add(2).write(0);
            seed_ptr.add(3).write(0);
        }
        let (readback, readback_ptr) = host_buffer(device, D3D12_HEAP_TYPE_READBACK, bytes)?;
        // SAFETY: zero-initialize readback slots so early unread slots are `[0, 0]`.
        unsafe { std::ptr::write_bytes(readback_ptr, 0, (RUNS * 4) as usize) };
        Ok(Gate {
            signature,
            pipeline,
            counts,
            seed,
            readback,
            readback_ptr: readback_ptr.cast_const(),
            next: AtomicU32::new(0),
        })
    }

    /// Seeds `self.counts[at]` to `[1, 0]`, ensures `tex295` compute writes are visible to compute when `needs_tex_sync` is set,
    /// dispatches the lamp check, and returns the byte offset of `[nolamp_count, full_count]` in `self.counts`.
    /// Uses narrow `D3D12_BUFFER_BARRIER`s on `self.counts` so default play emits 0 GPU-wide global barriers.
    ///
    /// # Safety
    /// Open direct command list with the shared descriptor heap bound; `lamps` is in SRV layout.
    unsafe fn record_check(&self, list: &ID3D12GraphicsCommandList7, lamps: D3D12_GPU_DESCRIPTOR_HANDLE, tiles: [u32; 2], needs_tex_sync: bool) -> u64 {
        let seq = self.next.fetch_add(1, AcqRel);
        let run = seq % RUNS;
        let read_slot = (run + RUNS / 2) % RUNS;
        if seq >= RUNS / 2 {
            // SAFETY: `read_slot` was copied at least `RUNS / 2` draws ago (~0.5 s) and has completed on the GPU.
            let (nl, wl) = unsafe {
                let p = self.readback_ptr.add((read_slot * 4) as usize);
                (std::ptr::read_volatile(p), std::ptr::read_volatile(p.add(1)))
            };
            if nl == 1 && wl == 0 {
                NO_LAMP_FRAMES.fetch_add(1, Relaxed);
            } else if nl == 0 && wl == 1 {
                WITH_LAMP_FRAMES.fetch_add(1, Relaxed);
            }
        }
        let at = run * EACH;
        // 1) Order this draw's 8-byte `[1, 0]` seed copy into `self.counts[at]` for compute UAV writes (narrow buffer barrier).
        let seed_to_uav = counts_barrier(
            &self.counts,
            D3D12_BARRIER_SYNC_COPY,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_COPY_DEST,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );
        // 2) Only under `COMPUTE_WAITS` / `EXACT_WAITS`: order preceding `CS_ShadowMaskPrune` UAV writes to `tex295` for compute SRV reads.
        let tex_sync = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        };
        let buf_before = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &seed_to_uav },
        };
        let tex_before = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &tex_sync },
        };
        let words = [tiles[0], tiles[1], at];
        let to_read = counts_barrier(
            &self.counts,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0 | D3D12_BARRIER_SYNC_COPY.0),
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0 | D3D12_BARRIER_ACCESS_COPY_SOURCE.0),
        );
        let after_group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &to_read },
        };
        // SAFETY: live direct list and static process-lifetime D3D12 objects.
        unsafe {
            list.CopyBufferRegion(&self.counts, u64::from(at), &self.seed, 0, 8);
            if needs_tex_sync {
                list.Barrier(&[buf_before, tex_before]);
            } else {
                list.Barrier(&[buf_before]);
            }
            list.SetComputeRootSignature(&self.signature);
            list.SetPipelineState(&self.pipeline);
            list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, lamps);
            list.SetComputeRootUnorderedAccessView(2, self.counts.GetGPUVirtualAddress());
            list.Dispatch(tiles[0].div_ceil(8), tiles[1].div_ceil(8), 1);
            list.Barrier(&[after_group]);
        }
        u64::from(at)
    }

    /// Copies the 8-byte `[nolamp_count, full_count]` result into `self.readback` and orders `self.counts` for its next seed copy
    /// via a narrow buffer WAR barrier (`AccessBefore = NO_ACCESS`).
    ///
    /// # Safety
    /// Follows [`Self::record_check`] and both `ExecuteIndirect` calls on the same open list.
    unsafe fn record_after(&self, list: &ID3D12GraphicsCommandList7, at: u64) {
        let to_copy = counts_barrier(
            &self.counts,
            D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0 | D3D12_BARRIER_SYNC_COPY.0),
            D3D12_BARRIER_SYNC_COPY,
            D3D12_BARRIER_ACCESS_NO_ACCESS,
            D3D12_BARRIER_ACCESS_COPY_DEST,
        );
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &to_copy },
        };
        // SAFETY: `at + 8 <= RUNS * EACH`; both resources live for process lifetime.
        unsafe {
            list.CopyBufferRegion(&self.readback, at, &self.counts, at, 8);
            list.Barrier(&[group]);
        }
    }
}

static GATE: OnceLock<Gate> = OnceLock::new();
static GATE_STARTED: AtomicBool = AtomicBool::new(false);

struct GateDevice(ID3D12Device);
// SAFETY: D3D12 devices are free-threaded.
unsafe impl Send for GateDevice {}

/// Returns the gate compute PSO and ring buffers if compiled; spawns off-thread creation on first sight without stalling the recording thread.
fn gate_ready(device: &ID3D12Device) -> Option<&'static Gate> {
    if let Some(gate) = GATE.get() {
        return Some(gate);
    }
    if !GATE_STARTED.swap(true, AcqRel) {
        let device = GateDevice(device.clone());
        if let Err(e) = std::thread::Builder::new().name("tiled nolamp gate".into()).spawn(move || {
            crate::render::stand_in::background_compile();
            let GateDevice(device) = device;
            match Gate::new(&device) {
                Ok(gate) => {
                    let _ = GATE.set(gate);
                    tracing::info!("tiled lighting without lamps: gate program is there");
                }
                Err(why) => tracing::warn!("tiled lighting without lamps: without gate: {why}"),
            }
        }) {
            tracing::warn!("tiled lighting without lamps: no thread to make gate: {e}");
        }
    }
    None
}

impl Recorder {
    /// Runs the GPU `tex295` lamp check and dispatches two mutually exclusive `ExecuteIndirect` draws (0-lamp stand-in vs
    /// stock `1cd9bc63`) against the title's own indirect argument buffer. Returns `None` (no state touched) to fall back
    /// to the stock indirect draw while the stand-in compiles or if any binding differs.
    ///
    /// # Safety
    /// As [`Recorder::draw`], behind [`Recorder::fixed_state`] and [`Recorder::arguments`] for `made`.
    pub(super) unsafe fn draw_tiled_nolamp(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, address: u64) -> Option<bool> {
        if self.compute_queue || !binds_lamps(&made.plan) {
            STOCK_FALLBACK.fetch_add(1, Relaxed);
            return None;
        }
        let Some(viewport) = self.fixed.viewport else {
            STOCK_FALLBACK.fetch_add(1, Relaxed);
            return None;
        };
        let [x, y, w, h] = [
            f32::from_bits(viewport[0]),
            f32::from_bits(viewport[1]),
            f32::from_bits(viewport[2]),
            f32::from_bits(viewport[3]),
        ];
        let tiles = tile_extent(x, y, w, h);
        if tiles[0] == 0 || tiles[1] == 0 {
            STOCK_FALLBACK.fetch_add(1, Relaxed);
            return None;
        }
        // Pin the stock PSO before emitting the gate so VRAM-pressure eviction can never skip the second `SetPipelineState`.
        let Some(stock_pso) = made.state().cloned() else {
            STOCK_FALLBACK.fetch_add(1, Relaxed);
            return None;
        };
        let device = self.shared().device.clone();
        // Kick off background compilation of both the 0-lamp pixel PSO and the gate compute PSO on first sight without stalling.
        let gate = gate_ready(&device);
        let nolamp = NOLAMP_BY_HAND.ready(&device, made);
        let (Some(nolamp), Some(gate)) = (nolamp, gate) else {
            STOCK_FALLBACK.fetch_add(1, Relaxed);
            return None;
        };
        // SAFETY: graphics tables are up to date behind `Recorder::arguments`.
        let lamps_slot = unsafe {
            let roots = Pipe::Graphics.roots(self.ctx)?;
            let table = roots.table_at(LAMPS_VIEW.0)?;
            self.slot_of(0, table, LAMPS_VIEW.1)
        };
        if !self.had_room() || lamps_slot == NULL {
            STOCK_FALLBACK.fetch_add(1, Relaxed);
            return None;
        }
        let needs_tex_sync = self.exact() || self.compute_waits();
        let r = self.shared();
        let resolved = r.space.title_address(address);
        self.reach("arguments of the card's", resolved, 20);
        let Some((arg_buf, arg_at)) = r.space.place(resolved) else {
            r.why("arguments of the card's outside the space");
            return Some(false);
        };
        if crash::on()
            && let Some(open) = &mut self.open
        {
            // SAFETY: open list being recorded and live argument buffer.
            unsafe { crash::sized(open, 0, arg_buf, arg_at) };
        }
        let lamps_gpu = r.views.card(lamps_slot);
        let cost = crate::render::call_cost::begins();
        // SAFETY: `list` has the shared descriptor heap and graphics root signature/arguments bound. Compute dispatch
        // preserves graphics root state; we explicitly restore both the 0-lamp and stock graphics PSOs right after.
        unsafe {
            let slot_at = gate.record_check(list, lamps_gpu, tiles, needs_tex_sync);
            self.forget_state(1);
            match &self.open {
                Some(open) if self.scribe.is_some() => NOLAMP_BY_HAND.set_ready_first_in(&nolamp, list, || {
                    self.written();
                    &open.list
                }),
                _ => NOLAMP_BY_HAND.set_ready(&nolamp, list),
            }
            list.ExecuteIndirect(&r.signatures[0], 1, arg_buf, arg_at, Some(&gate.counts), slot_at);
            // `stock_pso` was already first-set by `Recorder::arguments` and pinned above.
            list.SetPipelineState(&stock_pso);
            list.ExecuteIndirect(&r.signatures[0], 1, arg_buf, arg_at, Some(&gate.counts), slot_at + 4);
            gate.record_after(list, slot_at);
        }
        self.forget_pipeline();
        crate::render::call_cost::ends(crate::render::call_cost::Call::DrawCounted, cost);
        self.tally.indirect += 1;
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default_and_excluded_on_radeon() {
        assert!(!active_with(false, true, true, true, true));
        assert!(!active_with(true, false, true, true, true), "non-NVIDIA");
        assert!(!active_with(true, true, false, true, true), "Radeon excluded");
        assert!(!active_with(true, true, true, false, true), "empty pixel placeholder");
        assert!(!active_with(true, true, true, true, false), "empty gate placeholder");
        assert!(active_with(true, true, true, true, true));
    }

    #[test]
    fn placeholders_are_empty_or_valid_dxbc() {
        for (name, bytes) in [("1cd9bc634417a981.nolamp.dxil", NOLAMP_PROGRAM), ("tiled_nolamp_gate.dxil", GATE_CODE)] {
            let ok = bytes.is_empty()
                || (bytes.starts_with(b"DXBC") && bytes.len() >= 28 && u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize == bytes.len());
            assert!(ok, "{name} has to be empty or made from its source (`native/tools/tiled-nolamp.ps1`)");
        }
    }

    #[test]
    fn pixel_wants_matches_render_pack_1cd9bc63_bind() {
        assert_eq!(CONSTANTS, &[(0, 178), (0, 177)]);
        assert_eq!(RAW, &[(0, 24), (1, 4), (0, 22), (1, 0), (0, 44)]);
        assert_eq!(READ.len(), 41);
        assert_eq!(READ[4], (0, 7), "t4 = entity buffer s0+0xe0");
        assert_eq!(READ[11], (0, 110), "t11 = depthTex s0+0xdc0");
        assert_eq!(READ[13], (1, 10), "t13 = tex295 lamp clusters s1+0x140");
        assert_eq!(READ[40], (0, 4), "t40 = shadow tile flags s0+0x80");
    }

    #[test]
    fn log_line_counts_frames_without_and_with_lamps() {
        assert_eq!(said(0, 0, 0), None);
        let line = said(420, 18, 2).unwrap();
        assert!(line.contains("420 frames without lamps, 18 with lamps, 2 stock"), "{line}");
        assert!(line.contains("XIAOHU_NATIVE_PC_TILED_NOLAMP=0"), "{line}");
    }

    #[test]
    fn tile_extent_includes_viewport_origin_for_letterboxed_cutscenes() {
        assert_eq!(tile_extent(0.0, 0.0, 2560.0, 1440.0), [320, 180]);
        assert_eq!(tile_extent(0.0, 180.0, 2560.0, 1080.0), [320, 158]);
        assert_eq!(tile_extent(0.0, 0.0, 1707.0, 960.0), [214, 120]);
        assert_eq!(tile_extent(0.0, 0.0, 0.0, 1440.0), [0, 0]);
        assert_eq!(tile_extent(f32::NAN, 0.0, 2560.0, 1440.0), [0, 0]);
    }

    #[test]
    fn pixel_stage_check_validates_tex295_and_all_nine_raw_shift_indices() {
        use crate::render::plan::{TableRawSrv, TableView};
        let make_stage = || StagePlan {
            stage: Stage::Pixel,
            words: None,
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_cbvs: Vec::new(),
            cbvs: Vec::new(),
            raw_srvs: RAW
                .iter()
                .enumerate()
                .map(|(i, &(slot, entry))| TableRawSrv { shift_index: i as u8, slot, entry, max_bytes: 0, param: i as u32 })
                .collect(),
            structures: Vec::new(),
            pool: None,
            srvs: vec![Run {
                param: 0,
                count: 5,
                views: vec![
                    (4, TableView { shift_index: 11, slot: 0, entry: 7, shape: 11 }),
                    (5, TableView { shift_index: 10, slot: 0, entry: 42, shape: 11 }),
                    (6, TableView { shift_index: 9, slot: 0, entry: 21, shape: 11 }),
                    (7, TableView { shift_index: 8, slot: 0, entry: 29, shape: 11 }),
                    (13, TableView { shift_index: 0xff, slot: LAMPS_VIEW.0, entry: LAMPS_VIEW.1, shape: LAMPS_VIEW.2 }),
                ],
                is_half: vec![false; 5],
            }],
            uavs: Vec::new(),
            samplers: Vec::new(),
            halves: Vec::new(),
            half_ranges: Vec::new(),
            halves_index: Default::default(),
        };
        assert!(pixel_stage_ok(&make_stage()));
        let mut wrong_root = make_stage();
        wrong_root.raw_srvs[2].shift_index = 7;
        assert!(!pixel_stage_ok(&wrong_root), "root raw shift mismatch must fail");
        for idx in 0..4 {
            let mut wrong_tab = make_stage();
            wrong_tab.srvs[0].views[idx].1.shift_index = 0;
            assert!(!pixel_stage_ok(&wrong_tab), "tabled raw shift {idx} mismatch must fail");
        }
        let mut wrong_lamps = make_stage();
        wrong_lamps.srvs[0].views[4].1.shape = 130;
        assert!(!pixel_stage_ok(&wrong_lamps), "wrong tex295 shape must fail");
    }
}
