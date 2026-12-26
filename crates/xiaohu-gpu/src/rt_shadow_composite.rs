//! Opt-in local-light RT shadow unpack and product-mode composite pass
//! (`XIAOHU_RT_SHADOW_PRODUCT=1`, alias `VICTORY_RT_SHADOW_PRODUCT`, default OFF).
//!
//! When the title runs with `rt_local_shadows != low` (`g_CRtShadows_Enabled != 0`),
//! its local-light shadow denoiser writes `BankedFormat3ETargets[idx]` (`R8_UINT`)
//! in a packed 6-bit-sqrt + 2-bit-penumbra layout for next frame's temporal history,
//! while lighting pixel shaders sample `t232` as linear `byte / 255` and read only
//! the primary tile map (`t231`), omitting the secondary (hair / non-BVH) layer.
//!
//! This module records native D3D12 compute passes into the title's open command
//! list right after `CShadowMask_Denoise`:
//! 1. **Product-mode composite** (when the secondary layer is active):
//!    - `scan` scans the primary (`BankedFormat2ATargets[idx]`) and secondary
//!      (`DenoiseFormat2ATarget`) `R32_UINT` tile maps, treating out-of-bounds
//!      secondary tiles as shadowed (`0`) to prevent light leaks, combining
//!      uniform tiles multiplicatively `(p * s + 127) / 255`, and queueing
//!      per-texel tiles into a GPU work buffer.
//!    - `resolve` walks the queued 8x8 tiles grid-stride, unpacking the primary
//!      6-bit sqrt shadow directly against the 8-bit linear secondary texel in
//!      exact integer math `(raw * raw * s_val + 1984) / 3969`, writing the
//!      linear 8-bit result into `TraceResolveFormat3ETarget` (`t232`).
//! 2. **Unpack-only fallback** (if secondary targets are absent):
//!    - Unpacks `BankedFormat3ETargets[idx]` into `TraceResolveFormat3ETarget`
//!      via `(raw * raw * 255 + 1984) / 3969`.
//!
//! Zero pipelines, buffers, or descriptor heaps are allocated unless
//! `XIAOHU_RT_SHADOW_PRODUCT=1` is enabled and RT local shadows actually run.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, s};

use crate::barriers::{
    LAYOUT_COMMON, LAYOUT_COPY_DEST, LAYOUT_COPY_SOURCE, LAYOUT_COMPUTE_COMMON,
    LAYOUT_COMPUTE_COPY_DEST, LAYOUT_COMPUTE_COPY_SOURCE, LAYOUT_COMPUTE_GENERIC_READ,
    LAYOUT_COMPUTE_SHADER_RESOURCE, LAYOUT_COMPUTE_UNORDERED_ACCESS, LAYOUT_DIRECT_COMMON,
    LAYOUT_DIRECT_COPY_DEST, LAYOUT_DIRECT_COPY_SOURCE, LAYOUT_DIRECT_GENERIC_READ,
    LAYOUT_DIRECT_SHADER_RESOURCE, LAYOUT_DIRECT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ,
    LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS,
};
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;

const TILE_DIM: u32 = 8;
const SCAN_GROUP: u32 = 16;
const UNPACK_GROUP: u32 = 16;
const RESOLVE_GROUPS: u32 = 1024;
const MAX_WORK_ITEMS: u32 = 65_536;
const DESCRIPTOR_RING_SLOTS: u32 = 256;

/// Secondary layer resource pointers (`ID3D12Resource*` as `usize`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecondaryArgs {
    pub primary_map: usize,
    pub secondary_map: usize,
    pub secondary_atlas: usize,
}

/// Request from the title epilogue hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassArgs {
    pub list: usize,
    pub packed_atlas: usize,
    pub target_atlas: usize,
    pub secondary: Option<SecondaryArgs>,
}

/// Outcome returned to the title hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassOutcome {
    Skipped,
    Unpacked,
    Composited,
}

/// Exact integer unpack of a 6-bit sqrt shadow texel: `round(((packed & 63) / 63)^2 * 255)`.
pub const fn unpack_6bit_linear(packed: u32) -> u32 {
    let raw = packed & 63;
    (raw * raw * 255 + 1984) / 3969
}

/// Exact integer multiplicative combine of two 8-bit linear shadow values: `round(p * s / 255)`.
pub const fn combine_product(p: u32, s: u32) -> u32 {
    (p * s + 127) / 255
}

/// Exact integer multiplicative resolve of a packed 6-bit sqrt primary texel with an
/// 8-bit linear secondary texel: `round(((packed & 63) / 63)^2 * s_val)`.
pub const fn resolve_packed_product(packed: u32, s_val: u32) -> u32 {
    let raw = packed & 63;
    (raw * raw * s_val + 1984) / 3969
}

const UNPACK_HLSL: &str = r#"
#define UNPACK_RS \
    "RootFlags(0)," \
    "RootConstants(num32BitConstants=2, b0)," \
    "DescriptorTable(SRV(t0, numDescriptors=1), UAV(u0, numDescriptors=1))"

cbuffer Params : register(b0) {
    uint width;
    uint height;
};
Texture2D<uint> src_atlas : register(t0);
RWTexture2D<uint> dst_atlas : register(u0);

[RootSignature(UNPACK_RS)]
[numthreads(16, 16, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= width || tid.y >= height) {
        return;
    }
    uint raw = src_atlas[tid.xy] & 63u;
    dst_atlas[tid.xy] = (raw * raw * 255u + 1984u) / 3969u;
}
"#;

const SCAN_HLSL: &str = r#"
#define SCAN_RS \
    "RootFlags(0)," \
    "RootConstants(num32BitConstants=5, b0)," \
    "DescriptorTable(SRV(t0, numDescriptors=1), UAV(u0, numDescriptors=3))"

cbuffer Params : register(b0) {
    uint tile_w;
    uint tile_h;
    uint max_slots;
    uint prim_slots;
    uint sec_slots;
};
Texture2D<uint> prim_map : register(t0);
RWTexture2D<uint> sec_map : register(u0);
RWStructuredBuffer<uint> counters : register(u1);
RWStructuredBuffer<uint2> work_items : register(u2);

[RootSignature(SCAN_RS)]
[numthreads(16, 16, 1)]
void main(uint3 gid : SV_DispatchThreadID) {
    if (gid.x >= tile_w || gid.y >= tile_h) {
        return;
    }
    uint2 at = gid.xy;
    uint p = prim_map[at];
    if (p >= 256u + prim_slots) {
        sec_map[at] = 0xffffffffu;
        return;
    }
    uint s = sec_map[at];
    if (s >= 256u + sec_slots) {
        // Product mode: out-of-bounds secondary tiles resolve shadowed (0) to stop light leaks.
        s = 0u;
    }

    uint out_val;
    if (p == 0u || s == 0u) {
        out_val = 0u;
    } else if (p < 256u && s < 256u) {
        out_val = (p * s + 127u) / 255u;
    } else {
        uint wi;
        InterlockedAdd(counters[0], 1u, wi);
        if (wi < max_slots) {
            out_val = 256u + wi;
            work_items[wi] = uint2(p, s);
        } else {
            out_val = (min(p, 255u) * min(s, 255u) + 127u) / 255u;
        }
    }
    sec_map[at] = out_val;
}
"#;

const RESOLVE_HLSL: &str = r#"
#define RESOLVE_RS \
    "RootFlags(0)," \
    "RootConstants(num32BitConstants=7, b0)," \
    "DescriptorTable(SRV(t0, numDescriptors=4), UAV(u0, numDescriptors=1))"

cbuffer Params : register(b0) {
    uint prim_pitch;
    uint sec_pitch;
    uint dst_pitch;
    uint dst_w;
    uint dst_h;
    uint max_slots;
    uint num_groups;
};
Texture2D<uint> prim_atlas : register(t0);
Texture2D<uint> sec_atlas : register(t1);
StructuredBuffer<uint2> work_items : register(t2);
StructuredBuffer<uint> counters : register(t3);
RWTexture2D<uint> dst_atlas : register(u0);

uint2 slot_origin(uint slot, uint pitch) {
    uint row = slot / pitch;
    return uint2((slot - row * pitch) * 8u, row * 8u);
}

[RootSignature(RESOLVE_RS)]
[numthreads(8, 8, 1)]
void main(uint3 group_id : SV_GroupID, uint3 lid : SV_GroupThreadID) {
    uint n = min(counters[0], max_slots);
    for (uint wi = group_id.x; wi < n; wi += num_groups) {
        uint2 item = work_items[wi];
        uint s_val = (item.y >= 256u)
            ? sec_atlas[slot_origin(item.y - 256u, sec_pitch) + lid.xy]
            : item.y;
        uint value;
        if (item.x >= 256u) {
            uint raw = prim_atlas[slot_origin(item.x - 256u, prim_pitch) + lid.xy] & 63u;
            value = (raw * raw * s_val + 1984u) / 3969u;
        } else {
            value = (item.x * s_val + 127u) / 255u;
        }
        uint2 dst = slot_origin(wi, dst_pitch) + lid.xy;
        if (dst.x < dst_w && dst.y < dst_h) {
            dst_atlas[dst] = value;
        }
    }
}
"#;

struct ComputePipe {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

struct CompositeState {
    unpack: ComputePipe,
    scan: ComputePipe,
    resolve: ComputePipe,
    counters: ID3D12Resource,
    zero_upload: ID3D12Resource,
    work: ID3D12Resource,
    heap: ID3D12DescriptorHeap,
    cpu_base: usize,
    gpu_base: u64,
    step: usize,
    cursor: Mutex<u32>,
}

// SAFETY: immutable D3D12 objects + Mutex-guarded ring cursor.
unsafe impl Send for CompositeState {}
unsafe impl Sync for CompositeState {}

static STATE: OnceLock<Result<CompositeState, String>> = OnceLock::new();
static COMPOSITED_COUNT: AtomicU64 = AtomicU64::new(0);
static UNPACKED_COUNT: AtomicU64 = AtomicU64::new(0);
static SKIPPED_COUNT: AtomicU64 = AtomicU64::new(0);
static LOGGED_ACTIVE: AtomicBool = AtomicBool::new(false);
static LOGGED_SKIP_WHY: AtomicBool = AtomicBool::new(false);
static LAYOUT_OVERRIDES: LayoutOverrides = LayoutOverrides::new();

/// Tracks host textures (`HostTexture::serial`) whose host layout was moved to
/// `LAYOUT_COMMON` by our pass so subsequent `t231`/`t232` SRV binds are legal
/// even when the title left them in a non-SRV layout (such as UAV or COPY_DEST).
///
/// On the next title texture barrier naming that `serial`, `reconcile` rewrites
/// its `LayoutBefore` to the actual host layout (`LAYOUT_COMMON`) unless the
/// title already transitions from `LAYOUT_UNDEFINED` or `LAYOUT_COMMON`, then
/// removes the entry so host and title layout tracking stay in lockstep.
struct LayoutOverrides {
    count: AtomicU32,
    entries: Mutex<Vec<(u64, u32)>>,
}

impl LayoutOverrides {
    const fn new() -> Self {
        Self {
            count: AtomicU32::new(0),
            entries: Mutex::new(Vec::new()),
        }
    }

    fn record(&self, serial: u64, host_layout: u32) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = entries.iter_mut().find(|(s, _)| *s == serial) {
            existing.1 = host_layout;
        } else {
            if entries.len() >= 16 {
                entries.remove(0);
            }
            entries.push((serial, host_layout));
            self.count.store(entries.len() as u32, Ordering::Release);
        }
    }

    fn reconcile_by_serial(
        &self,
        serials: impl IntoIterator<Item = u64>,
        textures: &mut [crate::barriers::Texture],
    ) -> usize {
        if self.count.load(Ordering::Acquire) == 0 {
            return 0;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.is_empty() {
            return 0;
        }
        let mut fixed = 0;
        for (serial, tex) in serials.into_iter().zip(textures.iter_mut()) {
            if let Some(pos) = entries.iter().position(|&(s, _)| s == serial) {
                let (_, host_layout) = entries.swap_remove(pos);
                self.count.store(entries.len() as u32, Ordering::Release);
                if tex.layout[0] != LAYOUT_UNDEFINED && tex.layout[0] != host_layout {
                    let (sync_before, access_before) = crate::barriers::layout_sync_access(host_layout);
                    tex.layout[0] = host_layout;
                    tex.access[0] = access_before;
                    tex.sync[0] = sync_before;
                    fixed += 1;
                }
            }
        }
        fixed
    }
}

/// Reconciles title-emitted texture barriers with any output textures whose
/// host layout was left in `LAYOUT_COMMON` for `t231`/`t232` SRV binding.
/// Only called by `barriers::title_groups` when `XIAOHU_RT_SHADOW_PRODUCT=1`.
pub(crate) fn reconcile_title_barriers(
    copies: &[Arc<HostTexture>],
    says: &[(usize, bool, bool)],
    textures: &mut [crate::barriers::Texture],
) {
    LAYOUT_OVERRIDES.reconcile_by_serial(says.iter().map(|&(at, _, _)| copies[at].serial), textures);
}

fn build_pipe(device: &ID3D12Device, hlsl: &str, label: &str) -> Result<ComputePipe, String> {
    let bytecode = crate::host::compile(hlsl, s!("main"), s!("cs_5_1"))
        .map_err(|e| format!("{label}: compile failed: {e}"))?;
    let root = crate::root_sig_fallback::create_root_signature_or_text(device, &bytecode, hlsl)
        .map_err(|e| format!("{label}: CreateRootSignature failed: {e}"))?;
    // (Intel: not beside the pipeline workers' own calls into its compiler)
    let _igc = crate::intelgen::igc_lock();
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
            .map_err(|e| format!("{label}: CreateComputePipelineState failed: {e}"))?;
        crate::host::name(&pso, || format!("layer: ray-traced shadows, {label}"));
        Ok(ComputePipe { root, pso })
    }
}

fn create_buffer(
    device: &ID3D12Device,
    heap_type: D3D12_HEAP_TYPE,
    bytes: u64,
    flags: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: valid D3D12 committed buffer parameters.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                initial_state,
                None,
                &mut res,
            )
            .map_err(|e| format!("CreateCommittedResource({bytes} B) failed: {e}"))?;
    }
    res.ok_or_else(|| "CreateCommittedResource returned null".to_owned())
}

fn init_state(device: &ID3D12Device) -> Result<CompositeState, String> {
    let unpack = build_pipe(device, UNPACK_HLSL, "rt_shadow_unpack")?;
    let scan = build_pipe(device, SCAN_HLSL, "rt_shadow_scan")?;
    let resolve = build_pipe(device, RESOLVE_HLSL, "rt_shadow_resolve")?;
    let counters = create_buffer(
        device,
        D3D12_HEAP_TYPE_DEFAULT,
        16,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON,
    )?;
    let zero_upload = create_buffer(
        device,
        D3D12_HEAP_TYPE_UPLOAD,
        16,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    )?;
    // SAFETY: 16-byte upload buffer mapped to write zeros once.
    unsafe {
        let mut ptr = std::ptr::null_mut();
        zero_upload
            .Map(0, None, Some(&mut ptr))
            .map_err(|e| format!("Map(zero_upload) failed: {e}"))?;
        std::ptr::write_bytes(ptr.cast::<u8>(), 0, 16);
        zero_upload.Unmap(0, None);
    }
    let work = create_buffer(
        device,
        D3D12_HEAP_TYPE_DEFAULT,
        u64::from(MAX_WORK_ITEMS) * 8,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON,
    )?;
    // SAFETY: shader-visible CBV/SRV/UAV descriptor heap creation.
    let (heap, cpu_base, gpu_base, step) = unsafe {
        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: DESCRIPTOR_RING_SLOTS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })
            .map_err(|e| format!("CreateDescriptorHeap failed: {e}"))?;
        let cpu = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let gpu = heap.GetGPUDescriptorHandleForHeapStart().ptr;
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        (heap, cpu, gpu, step)
    };
    Ok(CompositeState {
        unpack,
        scan,
        resolve,
        counters,
        zero_upload,
        work,
        heap,
        cpu_base,
        gpu_base,
        step,
        cursor: Mutex::new(0),
    })
}

impl CompositeState {
    fn alloc_ring(&self, count: u32) -> (usize, u64) {
        let mut c = self.cursor.lock().unwrap_or_else(|e| e.into_inner());
        let start = if *c + count > DESCRIPTOR_RING_SLOTS {
            0
        } else {
            *c
        };
        *c = start + count;
        let off = start as usize * self.step;
        (self.cpu_base + off, self.gpu_base + off as u64)
    }

    #[inline]
    fn cpu_at(&self, base: usize, index: usize) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + index * self.step }
    }

    #[inline]
    fn gpu_at(&self, base: u64, index: usize) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: base + (index * self.step) as u64 }
    }
}

fn access_for_layout(layout: u32) -> Option<D3D12_BARRIER_ACCESS> {
    Some(match layout {
        LAYOUT_UNDEFINED => D3D12_BARRIER_ACCESS_NO_ACCESS,
        LAYOUT_COMMON
        | LAYOUT_DIRECT_COMMON
        | LAYOUT_COMPUTE_COMMON
        | LAYOUT_GENERIC_READ
        | LAYOUT_DIRECT_GENERIC_READ
        | LAYOUT_COMPUTE_GENERIC_READ => D3D12_BARRIER_ACCESS_COMMON,
        LAYOUT_SHADER_RESOURCE
        | LAYOUT_DIRECT_SHADER_RESOURCE
        | LAYOUT_COMPUTE_SHADER_RESOURCE => D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        LAYOUT_UNORDERED_ACCESS
        | LAYOUT_DIRECT_UNORDERED_ACCESS
        | LAYOUT_COMPUTE_UNORDERED_ACCESS => D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        LAYOUT_COPY_SOURCE | LAYOUT_DIRECT_COPY_SOURCE | LAYOUT_COMPUTE_COPY_SOURCE => {
            D3D12_BARRIER_ACCESS_COPY_SOURCE
        }
        LAYOUT_COPY_DEST | LAYOUT_DIRECT_COPY_DEST | LAYOUT_COMPUTE_COPY_DEST => {
            D3D12_BARRIER_ACCESS_COPY_DEST
        }
        _ => return None,
    })
}

fn layout_allows_srv(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_COMMON
            | LAYOUT_DIRECT_COMMON
            | LAYOUT_COMPUTE_COMMON
            | LAYOUT_GENERIC_READ
            | LAYOUT_DIRECT_GENERIC_READ
            | LAYOUT_COMPUTE_GENERIC_READ
            | LAYOUT_SHADER_RESOURCE
            | LAYOUT_DIRECT_SHADER_RESOURCE
            | LAYOUT_COMPUTE_SHADER_RESOURCE
    )
}

/// Whether `layout` is legal for a Direct-queue pixel shader (`TL_PS_*`) SRV
/// read on `t231`/`t232`. Excludes `LAYOUT_COMPUTE_*` as well as UAV, copy,
/// attachment, and `LAYOUT_UNDEFINED`.
fn layout_allows_ps_srv(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_COMMON
            | LAYOUT_DIRECT_COMMON
            | LAYOUT_GENERIC_READ
            | LAYOUT_DIRECT_GENERIC_READ
            | LAYOUT_SHADER_RESOURCE
            | LAYOUT_DIRECT_SHADER_RESOURCE
    )
}

/// Picks the post-pass layout for a written output texture that `bind_stub`
/// will bind to `t231`/`t232` for `TL_PS_*` SRV reads.
///
/// Returns `(after_layout, needs_title_barrier_override)`:
/// - If `cur` is already PS-SRV-readable, restore `cur` exactly (no divergence
///   from the title's barrier tracker).
/// - Otherwise (e.g., `LAYOUT_UNORDERED_ACCESS`, `LAYOUT_COPY_DEST`,
///   `LAYOUT_COPY_SOURCE`, `LAYOUT_COMPUTE_*`, `LAYOUT_UNDEFINED`), leave the
///   texture in `LAYOUT_COMMON` so `t231`/`t232` SRV sampling is legal, and
///   arm a one-shot title-barrier layout override so the title's next barrier
///   uses `LayoutBefore = LAYOUT_COMMON`.
fn output_restore_layout(cur: u32) -> (u32, bool) {
    if layout_allows_ps_srv(cur) {
        (cur, false)
    } else {
        (LAYOUT_COMMON, true)
    }
}

/// Whether `layout` allows unordered access on an ordinary texture without a
/// layout transition (`LAYOUT_COMMON` does NOT allow UAV on non-simultaneous
/// textures under D3D12 Enhanced Barriers).
fn layout_allows_uav(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_DIRECT_COMMON
            | LAYOUT_COMPUTE_COMMON
            | LAYOUT_UNORDERED_ACCESS
            | LAYOUT_DIRECT_UNORDERED_ACCESS
            | LAYOUT_COMPUTE_UNORDERED_ACCESS
    )
}

fn is_r8_uint_compat(fmt: DXGI_FORMAT) -> bool {
    fmt == DXGI_FORMAT_R8_UINT || fmt == DXGI_FORMAT_R8_TYPELESS
}

fn is_r32_uint_compat(fmt: DXGI_FORMAT) -> bool {
    fmt == DXGI_FORMAT_R32_UINT || fmt == DXGI_FORMAT_R32_TYPELESS
}

fn tex_barrier(
    res: &ID3D12Resource,
    sync_before: D3D12_BARRIER_SYNC,
    sync_after: D3D12_BARRIER_SYNC,
    access_before: D3D12_BARRIER_ACCESS,
    access_after: D3D12_BARRIER_ACCESS,
    layout_before: u32,
    layout_after: u32,
) -> D3D12_TEXTURE_BARRIER {
    D3D12_TEXTURE_BARRIER {
        SyncBefore: sync_before,
        SyncAfter: sync_after,
        AccessBefore: access_before,
        AccessAfter: access_after,
        LayoutBefore: D3D12_BARRIER_LAYOUT(layout_before as i32),
        LayoutAfter: D3D12_BARRIER_LAYOUT(layout_after as i32),
        // SAFETY: borrowed for the duration of the immediate Barrier() call.
        pResource: unsafe { std::mem::transmute_copy(res) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE {
            IndexOrFirstMipLevel: u32::MAX,
            ..Default::default()
        },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

fn buf_barrier_raw(
    resource: *mut core::ffi::c_void,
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
        // SAFETY: borrowed for the duration of the immediate Barrier() call.
        pResource: unsafe { std::mem::transmute_copy(&resource) },
        Offset: 0,
        Size: u64::MAX,
    }
}

fn buf_barrier(
    res: &ID3D12Resource,
    sync_before: D3D12_BARRIER_SYNC,
    sync_after: D3D12_BARRIER_SYNC,
    access_before: D3D12_BARRIER_ACCESS,
    access_after: D3D12_BARRIER_ACCESS,
) -> D3D12_BUFFER_BARRIER {
    buf_barrier_raw(res.as_raw(), sync_before, sync_after, access_before, access_after)
}

/// Cross-frame WAR buffer barriers emitted before `CopyBufferRegion(counters)`
/// and `scan`:
/// 1. `counters`: previous frame's `resolve` SRV read -> `COPY_DEST` zero fill.
/// 2. `work`: previous frame's `resolve` SRV read -> `scan` UAV write.
fn build_pre_buf_barriers(
    counters: *mut core::ffi::c_void,
    work: *mut core::ffi::c_void,
) -> [D3D12_BUFFER_BARRIER; 2] {
    [
        buf_barrier_raw(
            counters,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_COPY,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            D3D12_BARRIER_ACCESS_COPY_DEST,
        ),
        buf_barrier_raw(
            work,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        ),
    ]
}

fn emit_barriers(
    list7: &ID3D12GraphicsCommandList7,
    buffers: &[D3D12_BUFFER_BARRIER],
    textures: &[D3D12_TEXTURE_BARRIER],
) {
    let mut groups: Vec<D3D12_BARRIER_GROUP> = Vec::with_capacity(2);
    if !buffers.is_empty() {
        groups.push(D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: buffers.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: buffers.as_ptr() },
        });
    }
    if !textures.is_empty() {
        groups.push(D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr() },
        });
    }
    if !groups.is_empty() {
        // SAFETY: open enhanced-barrier command list; descriptors live through the call.
        unsafe { list7.Barrier(&groups) };
    }
}

fn srv_tex2d(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
        },
    }
}

fn uav_tex2d(format: DXGI_FORMAT) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV::default(),
        },
    }
}

fn srv_struct(num_elements: u32, stride: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                NumElements: num_elements,
                StructureByteStride: stride,
                ..Default::default()
            },
        },
    }
}

fn uav_struct(num_elements: u32, stride: u32) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                NumElements: num_elements,
                StructureByteStride: stride,
                ..Default::default()
            },
        },
    }
}

fn note_skip_once(reason: &str) {
    SKIPPED_COUNT.fetch_add(1, Ordering::Relaxed);
    if !LOGGED_SKIP_WHY.swap(true, Ordering::AcqRel) {
        tracing::warn!(
            reason,
            "rt_shadow_composite: skipped pass (XIAOHU_RT_SHADOW_PRODUCT=1; said once)"
        );
    }
}

fn resolve_tex(
    ptr: usize,
) -> Option<(std::sync::Arc<crate::resource::HostTexture>, D3D12_RESOURCE_DESC)> {
    let made = crate::resource::host_side_ref(ptr as This)?;
    let copy = made.0.clone();
    if copy.shape() != [1, 1, 1] {
        return None;
    }
    // SAFETY: live D3D12 texture resource.
    let desc = unsafe { copy.texture.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
        return None;
    }
    Some((copy, desc))
}

fn record_on_host(list: &HostList, args: &PassArgs) -> PassOutcome {
    let Some(host) = crate::host::host() else {
        note_skip_once("no host D3D12 device");
        return PassOutcome::Skipped;
    };
    let state = match STATE.get_or_init(|| init_state(&host.device)) {
        Ok(s) => s,
        Err(why) => {
            note_skip_once(why);
            return PassOutcome::Skipped;
        }
    };
    let Some((packed_copy, packed_desc)) = resolve_tex(args.packed_atlas) else {
        note_skip_once("packed primary atlas has no single-subresource host texture");
        return PassOutcome::Skipped;
    };
    let Some((target_copy, target_desc)) = resolve_tex(args.target_atlas) else {
        note_skip_once("TraceResolve target has no single-subresource host texture");
        return PassOutcome::Skipped;
    };
    if Arc::ptr_eq(&packed_copy, &target_copy) {
        note_skip_once("packed primary atlas aliases TraceResolve target");
        return PassOutcome::Skipped;
    }
    if !is_r8_uint_compat(packed_desc.Format)
        || !is_r8_uint_compat(target_desc.Format)
        || !target_desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
    {
        note_skip_once("atlas format or UAV flag mismatch");
        return PassOutcome::Skipped;
    }
    let Some(packed_cur) = list.layout_now(&packed_copy) else {
        note_skip_once("packed primary atlas layout unavailable");
        return PassOutcome::Skipped;
    };
    let Some(target_cur) = list.layout_now(&target_copy) else {
        note_skip_once("TraceResolve target layout unavailable");
        return PassOutcome::Skipped;
    };
    if packed_cur == LAYOUT_UNDEFINED {
        note_skip_once("packed primary atlas is UNDEFINED");
        return PassOutcome::Skipped;
    }
    if target_cur == LAYOUT_UNDEFINED && target_copy.pooled() {
        note_skip_once("pooled TraceResolve target is UNDEFINED");
        return PassOutcome::Skipped;
    }
    let Some(packed_before_acc) = access_for_layout(packed_cur) else {
        note_skip_once("packed primary atlas in unsupported layout");
        return PassOutcome::Skipped;
    };
    let Some(target_before_acc) = access_for_layout(target_cur) else {
        note_skip_once("TraceResolve target in unsupported layout");
        return PassOutcome::Skipped;
    };

    let pw = packed_desc.Width as u32;
    let ph = packed_desc.Height;
    let dw = target_desc.Width as u32;
    let dh = target_desc.Height;
    if pw < TILE_DIM || ph < TILE_DIM || dw < TILE_DIM || dh < TILE_DIM {
        note_skip_once("atlas dimensions smaller than 8x8 tile");
        return PassOutcome::Skipped;
    }

    let packed_work = if layout_allows_srv(packed_cur) { packed_cur } else { LAYOUT_SHADER_RESOURCE };
    let target_work = if layout_allows_uav(target_cur) { target_cur } else { LAYOUT_UNORDERED_ACCESS };
    let (target_after, target_override) = output_restore_layout(target_cur);
    let target_after_acc = access_for_layout(target_after).unwrap_or(D3D12_BARRIER_ACCESS_COMMON);

    if let Some(sec) = args.secondary {
        let Some((pmap_copy, pmap_desc)) = resolve_tex(sec.primary_map) else {
            note_skip_once("primary tile map unavailable");
            return PassOutcome::Skipped;
        };
        let Some((smap_copy, smap_desc)) = resolve_tex(sec.secondary_map) else {
            note_skip_once("secondary tile map unavailable");
            return PassOutcome::Skipped;
        };
        let Some((satlas_copy, satlas_desc)) = resolve_tex(sec.secondary_atlas) else {
            note_skip_once("secondary shadow atlas unavailable");
            return PassOutcome::Skipped;
        };
        if Arc::ptr_eq(&pmap_copy, &smap_copy)
            || Arc::ptr_eq(&satlas_copy, &target_copy)
            || Arc::ptr_eq(&smap_copy, &target_copy)
        {
            note_skip_once("secondary target aliases another composite resource");
            return PassOutcome::Skipped;
        }
        if !is_r32_uint_compat(pmap_desc.Format)
            || !is_r32_uint_compat(smap_desc.Format)
            || !is_r8_uint_compat(satlas_desc.Format)
            || !smap_desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        {
            note_skip_once("secondary format or UAV flag mismatch");
            return PassOutcome::Skipped;
        }
        let tw = pmap_desc.Width as u32;
        let th = pmap_desc.Height;
        let aw = satlas_desc.Width as u32;
        let ah = satlas_desc.Height;
        if tw == 0
            || th == 0
            || tw != smap_desc.Width as u32
            || th != smap_desc.Height
            || aw < TILE_DIM
            || ah < TILE_DIM
        {
            note_skip_once("secondary tile map or atlas dimension mismatch");
            return PassOutcome::Skipped;
        }
        let (Some(pmap_cur), Some(smap_cur), Some(satlas_cur)) = (
            list.layout_now(&pmap_copy),
            list.layout_now(&smap_copy),
            list.layout_now(&satlas_copy),
        ) else {
            note_skip_once("secondary texture layout unavailable");
            return PassOutcome::Skipped;
        };
        if pmap_cur == LAYOUT_UNDEFINED
            || smap_cur == LAYOUT_UNDEFINED
            || satlas_cur == LAYOUT_UNDEFINED
        {
            note_skip_once("secondary texture is UNDEFINED");
            return PassOutcome::Skipped;
        }
        let (Some(pmap_before_acc), Some(smap_before_acc), Some(satlas_before_acc)) = (
            access_for_layout(pmap_cur),
            access_for_layout(smap_cur),
            access_for_layout(satlas_cur),
        ) else {
            note_skip_once("secondary texture in unsupported layout");
            return PassOutcome::Skipped;
        };

        let pmap_work = if layout_allows_srv(pmap_cur) { pmap_cur } else { LAYOUT_SHADER_RESOURCE };
        let smap_work = if layout_allows_uav(smap_cur) { smap_cur } else { LAYOUT_UNORDERED_ACCESS };
        let (smap_after, smap_override) = output_restore_layout(smap_cur);
        let smap_after_acc = access_for_layout(smap_after).unwrap_or(D3D12_BARRIER_ACCESS_COMMON);
        let satlas_work = if layout_allows_srv(satlas_cur) { satlas_cur } else { LAYOUT_SHADER_RESOURCE };

        let prim_pitch = pw / TILE_DIM;
        let sec_pitch = aw / TILE_DIM;
        let dst_pitch = dw / TILE_DIM;
        let max_slots = (dst_pitch * (dh / TILE_DIM)).min(MAX_WORK_ITEMS);
        if max_slots == 0 {
            note_skip_once("zero destination atlas tile slots");
            return PassOutcome::Skipped;
        }

        let (cpu_base, gpu_base) = state.alloc_ring(9);
        let dev = &host.device;
        // SAFETY: live textures/buffers held on `list`; valid descriptor ring slots.
        unsafe {
            // Scan table: [0]=prim_map SRV, [1]=sec_map UAV, [2]=counters UAV, [3]=work UAV
            dev.CreateShaderResourceView(
                &pmap_copy.texture,
                Some(&srv_tex2d(DXGI_FORMAT_R32_UINT)),
                state.cpu_at(cpu_base, 0),
            );
            dev.CreateUnorderedAccessView(
                &smap_copy.texture,
                None,
                Some(&uav_tex2d(DXGI_FORMAT_R32_UINT)),
                state.cpu_at(cpu_base, 1),
            );
            dev.CreateUnorderedAccessView(
                &state.counters,
                None,
                Some(&uav_struct(4, 4)),
                state.cpu_at(cpu_base, 2),
            );
            dev.CreateUnorderedAccessView(
                &state.work,
                None,
                Some(&uav_struct(MAX_WORK_ITEMS, 8)),
                state.cpu_at(cpu_base, 3),
            );
            // Resolve table: [4]=prim_atlas SRV, [5]=sec_atlas SRV, [6]=work SRV, [7]=counters SRV, [8]=dst_atlas UAV
            dev.CreateShaderResourceView(
                &packed_copy.texture,
                Some(&srv_tex2d(DXGI_FORMAT_R8_UINT)),
                state.cpu_at(cpu_base, 4),
            );
            dev.CreateShaderResourceView(
                &satlas_copy.texture,
                Some(&srv_tex2d(DXGI_FORMAT_R8_UINT)),
                state.cpu_at(cpu_base, 5),
            );
            dev.CreateShaderResourceView(
                &state.work,
                Some(&srv_struct(MAX_WORK_ITEMS, 8)),
                state.cpu_at(cpu_base, 6),
            );
            dev.CreateShaderResourceView(
                &state.counters,
                Some(&srv_struct(4, 4)),
                state.cpu_at(cpu_base, 7),
            );
            dev.CreateUnorderedAccessView(
                &target_copy.texture,
                None,
                Some(&uav_tex2d(DXGI_FORMAT_R8_UINT)),
                state.cpu_at(cpu_base, 8),
            );
        }

        // Pre-barriers: textures into compute SRV/UAV, counters ready for zero copy.
        let pre_tex = [
            tex_barrier(
                &pmap_copy.texture,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                pmap_before_acc,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                pmap_cur,
                pmap_work,
            ),
            tex_barrier(
                &smap_copy.texture,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                smap_before_acc,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                smap_cur,
                smap_work,
            ),
            tex_barrier(
                &packed_copy.texture,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                packed_before_acc,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                packed_cur,
                packed_work,
            ),
            tex_barrier(
                &satlas_copy.texture,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                satlas_before_acc,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                satlas_cur,
                satlas_work,
            ),
            tex_barrier(
                &target_copy.texture,
                if target_cur == LAYOUT_UNDEFINED {
                    D3D12_BARRIER_SYNC_NONE
                } else {
                    D3D12_BARRIER_SYNC_ALL
                },
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                target_before_acc,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                target_cur,
                target_work,
            ),
        ];
        let pre_buf = build_pre_buf_barriers(state.counters.as_raw(), state.work.as_raw());
        emit_barriers(&list.list7, &pre_buf, &pre_tex);

        // Zero counters via CopyBufferRegion, then order copy -> scan compute UAV.
        // SAFETY: open command list; buffers live and kept.
        unsafe {
            list.list.CopyBufferRegion(&state.counters, 0, &state.zero_upload, 0, 16);
        }
        let after_zero = [buf_barrier(
            &state.counters,
            D3D12_BARRIER_SYNC_COPY,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_COPY_DEST,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        )];
        emit_barriers(&list.list7, &after_zero, &[]);

        let scan_params = [tw, th, max_slots, prim_pitch * (ph / TILE_DIM), sec_pitch * (ah / TILE_DIM)];
        let resolve_groups = RESOLVE_GROUPS.min(max_slots);
        let resolve_params = [prim_pitch, sec_pitch, dst_pitch, dw, dh, max_slots, resolve_groups];

        // SAFETY: open direct command list; pipelines, descriptor heap, and resources live.
        unsafe {
            let l = &list.list;
            l.SetDescriptorHeaps(&[Some(state.heap.clone())]);
            l.SetComputeRootSignature(&state.scan.root);
            l.SetPipelineState(&state.scan.pso);
            l.SetComputeRoot32BitConstants(0, scan_params.len() as u32, scan_params.as_ptr().cast(), 0);
            l.SetComputeRootDescriptorTable(1, state.gpu_at(gpu_base, 0));
            l.Dispatch(tw.div_ceil(SCAN_GROUP), th.div_ceil(SCAN_GROUP), 1);
        }

        // Order scan UAV writes -> resolve SRV reads on counters and work buffers.
        let mid_buf = [
            buf_barrier(
                &state.counters,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            ),
            buf_barrier(
                &state.work,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            ),
        ];
        emit_barriers(&list.list7, &mid_buf, &[]);

        // SAFETY: open direct command list; resolve pipeline and descriptor slice live.
        unsafe {
            let l = &list.list;
            l.SetComputeRootSignature(&state.resolve.root);
            l.SetPipelineState(&state.resolve.pso);
            l.SetComputeRoot32BitConstants(0, resolve_params.len() as u32, resolve_params.as_ptr().cast(), 0);
            l.SetComputeRootDescriptorTable(1, state.gpu_at(gpu_base, 4));
            l.Dispatch(resolve_groups, 1, 1);
        }

        // Leave written outputs (`secondary_map` and `target`) in PS-SRV-readable
        // layouts (`cur` when already PS-SRV-readable, else `LAYOUT_COMMON`) and
        // flush compute UAV writes to all later reads.
        let mut post_tex = Vec::with_capacity(5);
        post_tex.push(tex_barrier(
            &smap_copy.texture,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            smap_after_acc,
            smap_work,
            smap_after,
        ));
        post_tex.push(tex_barrier(
            &target_copy.texture,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            target_after_acc,
            target_work,
            target_after,
        ));
        if pmap_work != pmap_cur {
            post_tex.push(tex_barrier(
                &pmap_copy.texture,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                pmap_before_acc,
                pmap_work,
                pmap_cur,
            ));
        }
        if packed_work != packed_cur {
            post_tex.push(tex_barrier(
                &packed_copy.texture,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                packed_before_acc,
                packed_work,
                packed_cur,
            ));
        }
        if satlas_work != satlas_cur {
            post_tex.push(tex_barrier(
                &satlas_copy.texture,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                satlas_before_acc,
                satlas_work,
                satlas_cur,
            ));
        }
        emit_barriers(&list.list7, &[], &post_tex);

        // Always record host writes + final layouts on `list.named` and `list.entries`
        // so cross-queue ordering (`Touch::of`/`meet`), alias epochs, and layout
        // tracking stay accurate for both written outputs.
        let smap_stated = crate::barriers::Texture::stated_written(
            smap_copy.texture.as_raw(),
            false,
            smap_cur,
            smap_after,
        );
        list.stated(&smap_copy, &smap_stated, true, false);
        let target_stated = crate::barriers::Texture::stated_written(
            target_copy.texture.as_raw(),
            target_cur == LAYOUT_UNDEFINED,
            target_cur,
            target_after,
        );
        list.stated(&target_copy, &target_stated, true, false);
        if smap_override {
            LAYOUT_OVERRIDES.record(smap_copy.serial, smap_after);
        }
        if target_override {
            LAYOUT_OVERRIDES.record(target_copy.serial, target_after);
        }
        if pmap_work != pmap_cur {
            list.note_bracket(&pmap_copy);
        } else {
            list.note_texture_read(&pmap_copy);
        }
        if packed_work != packed_cur {
            list.note_bracket(&packed_copy);
        } else {
            list.note_texture_read(&packed_copy);
        }
        if satlas_work != satlas_cur {
            list.note_bracket(&satlas_copy);
        } else {
            list.note_texture_read(&satlas_copy);
        }

        list.keep(&packed_copy.texture);
        list.keep(&target_copy.texture);
        list.keep(&pmap_copy.texture);
        list.keep(&smap_copy.texture);
        list.keep(&satlas_copy.texture);
        list.keep(&state.counters);
        list.keep(&state.zero_upload);
        list.keep(&state.work);
        list.keep(&state.heap);
        list.noted_barrier();
        crate::barriers::drop_covered::opaque(list);
        crate::barriers::dirty_stages::mark_copy(list);
        crate::barriers::dirty_stages::mark_compute(list);

        let composited = COMPOSITED_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        if !LOGGED_ACTIVE.swap(true, Ordering::AcqRel) {
            tracing::info!(
                mode = "product",
                composited,
                unpacked = UNPACKED_COUNT.load(Ordering::Relaxed),
                skipped = SKIPPED_COUNT.load(Ordering::Relaxed),
                tile_w = tw,
                tile_h = th,
                dst_w = dw,
                dst_h = dh,
                max_slots,
                smap_cur,
                smap_after,
                target_cur,
                target_after,
                "rt_shadow_composite: local-light RT shadow product-mode composite active (XIAOHU_RT_SHADOW_PRODUCT=1; said once)"
            );
        }
        PassOutcome::Composited
    } else {
        // Unpack-only fallback when secondary layer is inactive.
        let w = pw.min(dw);
        let h = ph.min(dh);
        let (cpu_base, gpu_base) = state.alloc_ring(2);
        let dev = &host.device;
        // SAFETY: live textures; disjoint descriptor ring slice.
        unsafe {
            dev.CreateShaderResourceView(
                &packed_copy.texture,
                Some(&srv_tex2d(DXGI_FORMAT_R8_UINT)),
                state.cpu_at(cpu_base, 0),
            );
            dev.CreateUnorderedAccessView(
                &target_copy.texture,
                None,
                Some(&uav_tex2d(DXGI_FORMAT_R8_UINT)),
                state.cpu_at(cpu_base, 1),
            );
        }
        let pre_tex = [
            tex_barrier(
                &packed_copy.texture,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                packed_before_acc,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                packed_cur,
                packed_work,
            ),
            tex_barrier(
                &target_copy.texture,
                if target_cur == LAYOUT_UNDEFINED {
                    D3D12_BARRIER_SYNC_NONE
                } else {
                    D3D12_BARRIER_SYNC_ALL
                },
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                target_before_acc,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                target_cur,
                target_work,
            ),
        ];
        emit_barriers(&list.list7, &[], &pre_tex);
        let params = [w, h];
        // SAFETY: open command list; unpack pipeline and descriptor slice live.
        unsafe {
            let l = &list.list;
            l.SetDescriptorHeaps(&[Some(state.heap.clone())]);
            l.SetComputeRootSignature(&state.unpack.root);
            l.SetPipelineState(&state.unpack.pso);
            l.SetComputeRoot32BitConstants(0, 2, params.as_ptr().cast(), 0);
            l.SetComputeRootDescriptorTable(1, state.gpu_at(gpu_base, 0));
            l.Dispatch(w.div_ceil(UNPACK_GROUP), h.div_ceil(UNPACK_GROUP), 1);
        }
        let mut post_tex = Vec::with_capacity(2);
        post_tex.push(tex_barrier(
            &target_copy.texture,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            target_after_acc,
            target_work,
            target_after,
        ));
        if packed_work != packed_cur {
            post_tex.push(tex_barrier(
                &packed_copy.texture,
                D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                packed_before_acc,
                packed_work,
                packed_cur,
            ));
        }
        emit_barriers(&list.list7, &[], &post_tex);
        let target_stated = crate::barriers::Texture::stated_written(
            target_copy.texture.as_raw(),
            target_cur == LAYOUT_UNDEFINED,
            target_cur,
            target_after,
        );
        list.stated(&target_copy, &target_stated, true, false);
        if target_override {
            LAYOUT_OVERRIDES.record(target_copy.serial, target_after);
        }
        if packed_work != packed_cur {
            list.note_bracket(&packed_copy);
        } else {
            list.note_texture_read(&packed_copy);
        }

        list.keep(&packed_copy.texture);
        list.keep(&target_copy.texture);
        list.keep(&state.heap);
        list.noted_barrier();
        crate::barriers::drop_covered::opaque(list);
        crate::barriers::dirty_stages::mark_compute(list);

        let unpacked = UNPACKED_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        if !LOGGED_ACTIVE.swap(true, Ordering::AcqRel) {
            tracing::info!(
                mode = "unpack",
                composited = COMPOSITED_COUNT.load(Ordering::Relaxed),
                unpacked,
                skipped = SKIPPED_COUNT.load(Ordering::Relaxed),
                width = w,
                height = h,
                target_cur,
                target_after,
                "rt_shadow_composite: local-light RT shadow unpack active (XIAOHU_RT_SHADOW_PRODUCT=1; said once)"
            );
        }
        PassOutcome::Unpacked
    }
}

/// Entry point invoked from the title's `CShadowMask_Denoise` epilogue hook when
/// `XIAOHU_RT_SHADOW_PRODUCT=1` is active.
pub fn record_product(args: &PassArgs) -> PassOutcome {
    if !crate::perf_flags::rt_shadow_product() || args.list == 0 {
        return PassOutcome::Skipped;
    }
    let mut outcome = PassOutcome::Skipped;
    let recorded = crate::list::with_foreign_recording(args.list as This, |host_list| {
        outcome = record_on_host(host_list, args);
        outcome != PassOutcome::Skipped
    });
    if recorded.is_none() {
        note_skip_once("title command list pointer not recognized");
        return PassOutcome::Skipped;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_integer_unpack_matches_f64_rounding_for_all_packed_bytes() {
        for packed in 0..=255u32 {
            let s = (packed & 63) as f64;
            let expected = ((s / 63.0).powi(2) * 255.0).round() as u32;
            assert_eq!(unpack_6bit_linear(packed), expected, "packed={packed}");
            assert_eq!(resolve_packed_product(packed, 255), expected, "packed={packed}");
        }
        assert_eq!(unpack_6bit_linear(0), 0);
        assert_eq!(unpack_6bit_linear(63), 255);
        assert_eq!(unpack_6bit_linear(0xc0 | 63), 255);
        assert_eq!(unpack_6bit_linear(0xc0), 0);
    }

    #[test]
    fn product_mode_attenuates_overlapping_penumbras_below_min() {
        // Half-lit primary (raw=45 -> ~0.51) and half-lit secondary (128 -> 0.50):
        // min would keep ~128 (too bright); product gives ~65 (true transmittance p * s).
        let p_lin = unpack_6bit_linear(45);
        let prod = resolve_packed_product(45, 128);
        assert!(p_lin >= 125 && p_lin <= 135, "p_lin={p_lin}");
        assert!(prod >= 62 && prod <= 68, "prod={prod}");
        assert!(prod < p_lin.min(128));
        assert_eq!(resolve_packed_product(63, 0), 0);
        assert_eq!(resolve_packed_product(0, 255), 0);
        assert_eq!(combine_product(255, 255), 255);
        assert_eq!(combine_product(128, 128), 64);
        assert_eq!(combine_product(255, 0), 0);
    }

    #[test]
    fn all_three_hlsl_compute_shaders_compile_with_d3dcompile() {
        for (name, src) in [
            ("unpack", UNPACK_HLSL),
            ("scan", SCAN_HLSL),
            ("resolve", RESOLVE_HLSL),
        ] {
            let bc = crate::host::compile(src, s!("main"), s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("{name} HLSL failed to compile: {e}"));
            assert!(!bc.is_empty(), "{name} bytecode empty");
            crate::root_sig_fallback::assert_as_compiled(&bc, src);
        }
    }

    #[test]
    fn layout_access_helpers_accept_known_and_reject_attachments() {
        assert_eq!(access_for_layout(LAYOUT_COMMON), Some(D3D12_BARRIER_ACCESS_COMMON));
        assert_eq!(
            access_for_layout(LAYOUT_DIRECT_GENERIC_READ),
            Some(D3D12_BARRIER_ACCESS_COMMON)
        );
        assert_eq!(
            access_for_layout(LAYOUT_DIRECT_SHADER_RESOURCE),
            Some(D3D12_BARRIER_ACCESS_SHADER_RESOURCE)
        );
        assert_eq!(
            access_for_layout(LAYOUT_UNORDERED_ACCESS),
            Some(D3D12_BARRIER_ACCESS_UNORDERED_ACCESS)
        );
        assert_eq!(access_for_layout(LAYOUT_UNDEFINED), Some(D3D12_BARRIER_ACCESS_NO_ACCESS));
        assert_eq!(access_for_layout(crate::barriers::LAYOUT_RENDER_TARGET), None);
        assert!(layout_allows_srv(LAYOUT_DIRECT_GENERIC_READ));
        assert!(layout_allows_ps_srv(LAYOUT_DIRECT_GENERIC_READ));
        assert!(!layout_allows_ps_srv(LAYOUT_COMPUTE_SHADER_RESOURCE));
        assert!(!layout_allows_srv(LAYOUT_UNORDERED_ACCESS));
        assert!(!layout_allows_uav(LAYOUT_COMMON));
        assert!(layout_allows_uav(LAYOUT_DIRECT_COMMON));
        assert!(layout_allows_uav(LAYOUT_UNORDERED_ACCESS));
        assert!(!layout_allows_uav(LAYOUT_DIRECT_GENERIC_READ));
    }

    #[test]
    fn pre_buf_includes_work_war_and_counters_zero_barriers() {
        let counters_ptr = 0x1000usize as *mut core::ffi::c_void;
        let work_ptr = 0x2000usize as *mut core::ffi::c_void;
        let pre_buf = build_pre_buf_barriers(counters_ptr, work_ptr);
        assert_eq!(pre_buf[0].SyncBefore, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        assert_eq!(pre_buf[0].SyncAfter, D3D12_BARRIER_SYNC_COPY);
        assert_eq!(pre_buf[0].AccessBefore, D3D12_BARRIER_ACCESS_SHADER_RESOURCE);
        assert_eq!(pre_buf[0].AccessAfter, D3D12_BARRIER_ACCESS_COPY_DEST);

        // Cross-frame WAR on `state.work`: frame N resolve SRV -> frame N+1 scan UAV.
        assert_eq!(pre_buf[1].SyncBefore, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        assert_eq!(pre_buf[1].SyncAfter, D3D12_BARRIER_SYNC_COMPUTE_SHADING);
        assert_eq!(pre_buf[1].AccessBefore, D3D12_BARRIER_ACCESS_SHADER_RESOURCE);
        assert_eq!(pre_buf[1].AccessAfter, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS);
    }

    #[test]
    fn output_restore_layout_never_restores_uav_or_copy_before_srv_bind() {
        // Already PS-SRV-readable layouts are preserved verbatim with no override.
        for srv_ok in [
            LAYOUT_COMMON,
            LAYOUT_DIRECT_COMMON,
            LAYOUT_GENERIC_READ,
            LAYOUT_DIRECT_GENERIC_READ,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_DIRECT_SHADER_RESOURCE,
        ] {
            assert_eq!(output_restore_layout(srv_ok), (srv_ok, false), "layout={srv_ok}");
        }
        // Non-PS-SRV layouts (UAV, COPY_DEST/SOURCE, COMPUTE_*, UNDEFINED) must
        // transition to LAYOUT_COMMON and arm a one-shot title-barrier override.
        for non_srv in [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_COMPUTE_UNORDERED_ACCESS,
            LAYOUT_COPY_DEST,
            LAYOUT_DIRECT_COPY_DEST,
            LAYOUT_COPY_SOURCE,
            LAYOUT_COMPUTE_SHADER_RESOURCE,
            LAYOUT_UNDEFINED,
        ] {
            assert_eq!(output_restore_layout(non_srv), (LAYOUT_COMMON, true), "layout={non_srv}");
        }
    }

    #[test]
    fn layout_overrides_reconcile_uav_barrier_once_and_preserve_undefined() {
        let overrides = LayoutOverrides::new();
        overrides.record(42, LAYOUT_COMMON);
        overrides.record(42, LAYOUT_COMMON); // idempotent
        overrides.record(99, LAYOUT_COMMON);

        let mut barriers = [
            // Title thinks serial 42 is still in UAV and transitions UAV -> SRV.
            crate::barriers::Texture::stated_written(
                std::ptr::null_mut(),
                false,
                LAYOUT_UNORDERED_ACCESS,
                LAYOUT_DIRECT_GENERIC_READ,
            ),
            // Second barrier on serial 42 in the same batch must NOT be rewritten.
            crate::barriers::Texture::stated_written(
                std::ptr::null_mut(),
                false,
                LAYOUT_DIRECT_GENERIC_READ,
                LAYOUT_UNORDERED_ACCESS,
            ),
            // Unrelated serial 77 must remain untouched.
            crate::barriers::Texture::stated_written(
                std::ptr::null_mut(),
                false,
                LAYOUT_UNORDERED_ACCESS,
                LAYOUT_DIRECT_GENERIC_READ,
            ),
            // Serial 99 transitions from UNDEFINED: stays UNDEFINED and clears override.
            crate::barriers::Texture::stated_written(
                std::ptr::null_mut(),
                true,
                LAYOUT_UNDEFINED,
                LAYOUT_UNORDERED_ACCESS,
            ),
        ];

        let fixed = overrides.reconcile_by_serial([42, 42, 77, 99], &mut barriers);
        assert_eq!(fixed, 1);
        assert_eq!(barriers[0].layout, [LAYOUT_COMMON, LAYOUT_DIRECT_GENERIC_READ]);
        assert_eq!(barriers[0].sync[0], crate::barriers::SYNC_ALL);
        assert_eq!(barriers[0].access[0], crate::barriers::ACCESS_COMMON);
        assert_eq!(barriers[1].layout, [LAYOUT_DIRECT_GENERIC_READ, LAYOUT_UNORDERED_ACCESS]);
        assert_eq!(barriers[2].layout, [LAYOUT_UNORDERED_ACCESS, LAYOUT_DIRECT_GENERIC_READ]);
        assert_eq!(barriers[3].layout, [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS]);
        assert_eq!(barriers[3].sync[0], crate::barriers::SYNC_NONE);
        assert_eq!(overrides.count.load(Ordering::Acquire), 0);
    }

    #[test]
    fn stated_written_and_read_tracking_populate_hostlist_named_and_layout() {
        let (list, _) = crate::host::pix_test_support::mock_host_list();
        let smap = crate::resource::copyback_tests::host_texture();
        let target = crate::resource::copyback_tests::host_texture();
        let pmap = crate::resource::copyback_tests::host_texture();
        let satlas = crate::resource::copyback_tests::host_texture();

        // Defined output (e.g. smap moving UAV -> COMMON): write=true, none[0]=false, layout=COMMON.
        let smap_stated = crate::barriers::Texture::stated_written(
            smap.texture.as_raw(),
            false,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_COMMON,
        );
        list.stated(&smap, &smap_stated, true, false);
        assert_eq!(list.layout_now(&smap), Some(LAYOUT_COMMON));
        assert_eq!(list.test_named_state(&smap), Some((true, false, 1, [false, false])));

        // Undefined output (e.g. first-use non-pooled target UNDEFINED -> COMMON): none[0]=true.
        let target_stated = crate::barriers::Texture::stated_written(
            target.texture.as_raw(),
            true,
            LAYOUT_UNDEFINED,
            LAYOUT_COMMON,
        );
        list.stated(&target, &target_stated, true, false);
        assert_eq!(list.layout_now(&target), Some(LAYOUT_COMMON));
        assert_eq!(list.test_named_state(&target), Some((true, false, 1, [true, false])));

        // Read-only inputs: note_texture_read tracks cross-queue dependency without write/bracket;
        // note_bracket marks temporary layout transition bracket.
        list.note_texture_read(&pmap);
        assert_eq!(list.test_named_state(&pmap), Some((false, false, 0, [false, false])));
        list.note_bracket(&satlas);
        assert_eq!(list.test_named_state(&satlas), Some((false, true, 0, [false, false])));
    }
}
