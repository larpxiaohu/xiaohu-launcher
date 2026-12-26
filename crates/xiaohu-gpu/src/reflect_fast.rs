//! Zero-FPS-loss runtime reflection UAV (`u31`) fast-clear & clamp helpers when
//! hardware ray tracing is off (`!xiaohu_shader::emit::hw_rt()`).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! Every control accepts both `XIAOHU_*` and `VICTORY_*` names (`XIAOHU_*`
//! takes precedence) and turns off automatically whenever
//! `xiaohu_shader::emit::hw_rt()` is true:
//!
//! - `XIAOHU_REFLECT_FAST_CLEAR` / `VICTORY_REFLECT_FAST_CLEAR` (aliases
//!   `XIAOHU_RAYMISS_CLEAR` / `VICTORY_RAYMISS_CLEAR`; defaults to `off` when
//!   unset so skipped opaque rays keep what screen-space passes found instead of
//!   wiping `u31` to black or flat grey; any explicit value applies as opt-in):
//!   - `0` / `off` / `false`: disabled.
//!   - `1` / `zero` / `clear`: hardware `ClearUnorderedAccessViewFloat([0,0,0,0])`
//!     on half-res `R11G11B10_FLOAT` reflection UAV `u31` in place of skipped
//!     opaque/alpha `CS_RayMiss`, inside the title's already-bound shader-visible
//!     heap (0 `SetDescriptorHeaps`, 0 GPU Wait-For-Idle drains, 0 shaders
//!     compiled).
//!   - `room` / `room:<scale>` (default `0.5`): 1-load room-mean fill
//!     (`cells[CELLS].rgb * scale`), falling back to `0.0` before `Radiance` runs.
//!   - `env` / `env:<scale>` (default `0.85`): 4-tap bilinear upper-hemisphere
//!     radiance fill from `ambient.rs`'s 64x36 `cells[]` grid blended with
//!     `cells[CELLS]` slow room mean and capped to `<= 2.5 * room_luma`.
//! - `XIAOHU_REFLECT_WATER_CLAMP` / `VICTORY_REFLECT_WATER_CLAMP=<cap>`
//!   (unset / `0` = off): optional 1-load room-luminance clamp after `CS_RayMiss`
//!   on non-opaque/alpha layers (`layer >= 2`).

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::s;

use crate::host::{HostList, host};
use crate::object::This;

/// What command-list binding state a [`clear_u31`] or [`clamp_u31`] call changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ClearEffect {
    /// Nothing was recorded.
    None,
    /// Executed in the caller's already-bound shader-visible heap via hardware
    /// `ClearUnorderedAccessViewFloat`: 0 `SetDescriptorHeaps`, 0 root/PSO
    /// changes, 0 GPU WFI drains.
    Preserved,
    /// Executed a compute shader inside the caller's already-bound shader-visible
    /// heap: heaps and graphics state preserved, only compute root/PSO changed.
    ComputeState,
    /// Fallback path switched descriptor heaps to `FastPass::gpu_heap`: caller
    /// must invalidate cached heaps, roots, pipeline, and root args.
    HeapChanged,
    /// Hardware clear switched heaps without replacing the current pipeline.
    HeapOnly,
}

/// How skipped `CS_RayMiss` fills half-res reflection UAV `u31`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum FastClearMode {
    Off,
    /// Pure hardware `ClearUnorderedAccessViewFloat([0.0, 0.0, 0.0, 0.0])`.
    Zero,
    /// Single-load room-mean fill (`cells[CELLS].rgb * scale`).
    Room(f32),
    /// 4-tap bilinear upper-hemisphere radiance fill from `cells[0..64*36]` +
    /// `cells[CELLS]` slow mean, luminance-capped to `<= 2.5 * room_luma`.
    Env(f32),
}

const DEFAULT_ROOM_SCALE: f32 = 0.5;
const DEFAULT_ENV_SCALE: f32 = 0.85;

pub(crate) fn parse_fast_clear(raw: Option<&str>, _indoor_bloom_fix: bool) -> FastClearMode {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => FastClearMode::Off,
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") => {
            FastClearMode::Off
        }
        Some(v) if v == "1" || v.eq_ignore_ascii_case("zero") || v.eq_ignore_ascii_case("clear") => {
            FastClearMode::Zero
        }
        Some(v) if v.eq_ignore_ascii_case("room") => FastClearMode::Room(DEFAULT_ROOM_SCALE),
        Some(v) if v.eq_ignore_ascii_case("env") => FastClearMode::Env(DEFAULT_ENV_SCALE),
        Some(v) => {
            if let Some(rest) = v.strip_prefix("room:").or_else(|| v.strip_prefix("ROOM:"))
                && let Ok(scale) = rest.trim().parse::<f32>()
                && scale.is_finite()
                && scale > 0.0
            {
                return FastClearMode::Room(scale.clamp(0.05, 2.0));
            }
            if let Some(rest) = v.strip_prefix("env:").or_else(|| v.strip_prefix("ENV:"))
                && let Ok(scale) = rest.trim().parse::<f32>()
                && scale.is_finite()
                && scale > 0.0
            {
                return FastClearMode::Env(scale.clamp(0.05, 2.0));
            }
            FastClearMode::Off
        }
    }
}

/// Resolves the fast-clear mode for a given `CS_RayMiss` `layer`.
/// Defaults to [`FastClearMode::Off`] when the env var is unset so left-out
/// rays keep what screen-space passes found (matching Darner) instead of
/// wiping `u31` to black or flat grey. Explicit `zero` / `room` / `env` env
/// values remain supported as opt-in overrides.
pub(crate) fn parse_fast_clear_for_layer(
    raw: Option<&str>,
    indoor_bloom_fix: bool,
    _layer: u32,
) -> FastClearMode {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => FastClearMode::Off,
        Some(_) => parse_fast_clear(raw, indoor_bloom_fix),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct ClearConfig {
    opaque: FastClearMode,
    alpha: FastClearMode,
}

fn clear_config() -> ClearConfig {
    static CFG: OnceLock<ClearConfig> = OnceLock::new();
    *CFG.get_or_init(|| {
        if xiaohu_shader::emit::hw_rt() {
            return ClearConfig {
                opaque: FastClearMode::Off,
                alpha: FastClearMode::Off,
            };
        }
        let raw = std::env::var("XIAOHU_REFLECT_FAST_CLEAR")
            .ok()
            .or_else(|| std::env::var("VICTORY_REFLECT_FAST_CLEAR").ok())
            .or_else(|| std::env::var("XIAOHU_RAYMISS_CLEAR").ok())
            .or_else(|| std::env::var("VICTORY_RAYMISS_CLEAR").ok());
        let fix = crate::ambient::indoor_bloom_fix();
        let cfg = ClearConfig {
            opaque: parse_fast_clear_for_layer(raw.as_deref(), fix, crate::ambient::MISS_OPAQUE),
            alpha: parse_fast_clear_for_layer(raw.as_deref(), fix, crate::ambient::MISS_ALPHA),
        };
        if cfg.opaque != FastClearMode::Off || cfg.alpha != FastClearMode::Off {
            tracing::info!(
                opaque = ?cfg.opaque,
                alpha = ?cfg.alpha,
                "reflection UAV u31 zero-WFI fast clear enabled (XIAOHU_REFLECT_FAST_CLEAR / XIAOHU_INDOOR_BLOOM_FIX)"
            );
        }
        cfg
    })
}

pub(crate) fn fast_clear_mode() -> FastClearMode {
    clear_config().opaque
}

pub(crate) fn fast_clear_mode_for(layer: u32) -> FastClearMode {
    let cfg = clear_config();
    if layer == crate::ambient::MISS_ALPHA {
        cfg.alpha
    } else {
        cfg.opaque
    }
}

/// Optional 1-load room-luminance clamp after `CS_RayMiss` on non-opaque/alpha
/// layers (`layer >= 2`, e.g. water).
pub(crate) fn parse_water_clamp(raw: Option<&str>) -> Option<f32> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") => None,
        Some(v) => v
            .parse::<f32>()
            .ok()
            .filter(|c| c.is_finite() && *c > 0.0)
            .map(|c| c.clamp(0.1, 16.0)),
    }
}

pub(crate) fn water_clamp_cap() -> Option<f32> {
    static CAP: OnceLock<Option<f32>> = OnceLock::new();
    *CAP.get_or_init(|| {
        if xiaohu_shader::emit::hw_rt() {
            return None;
        }
        let raw = std::env::var("XIAOHU_REFLECT_WATER_CLAMP")
            .ok()
            .or_else(|| std::env::var("VICTORY_REFLECT_WATER_CLAMP").ok());
        let cap = parse_water_clamp(raw.as_deref());
        if let Some(c) = cap {
            tracing::info!(
                cap = c,
                "water/extra-layer CS_RayMiss room-luminance clamp enabled (XIAOHU_REFLECT_WATER_CLAMP)"
            );
        }
        cap
    })
}

const SLOTS: u32 = 512;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(UAV(u0)), UAV(u1)"
#define CX 64u
#define CY 36u
#define CELLS (CX * CY)
cbuffer Set : register(b0) {
    float scale;
    uint width;
    uint height;
    uint flags;
};
RWTexture2D<float3> reflected : register(u0);
RWStructuredBuffer<float4> cells : register(u1);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

float3 clean3(float3 c) {
    return (any(isnan(c)) || any(isinf(c))) ? float3(0.0, 0.0, 0.0) : max(c, 0.0);
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void room_clear(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float3 fill = float3(0.0, 0.0, 0.0);
    if (scale > 0.0 && (flags & 1u) != 0u) {
        float4 room = cells[CELLS];
        if (room.a > 0.0) {
            fill = clean3(room.rgb) * scale;
        }
    }
    reflected[at.xy] = fill;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void env_clear(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float3 fill = float3(0.0, 0.0, 0.0);
    if (scale > 0.0 && (flags & 1u) != 0u) {
        float4 room = cells[CELLS];
        if (room.a > 0.0) {
            float3 r = clean3(room.rgb);
            float room_luma = dot(r, LUMA);
            float u = (float(at.x) + 0.5) / float(width);
            float v = ((float(at.y) + 0.5) / float(height)) * 0.55;
            float gx = clamp(u * float(CX) - 0.5, 0.0, float(CX - 1u));
            float gy = clamp(v * float(CY) - 0.5, 0.0, float(CY - 1u));
            uint x0 = uint(floor(gx));
            uint y0 = uint(floor(gy));
            uint x1 = min(x0 + 1u, CX - 1u);
            uint y1 = min(y0 + 1u, CY - 1u);
            float fx = gx - float(x0);
            float fy = gy - float(y0);
            float3 c00 = clean3(cells[y0 * CX + x0].rgb);
            float3 c10 = clean3(cells[y0 * CX + x1].rgb);
            float3 c01 = clean3(cells[y1 * CX + x0].rgb);
            float3 c11 = clean3(cells[y1 * CX + x1].rgb);
            float3 env = lerp(lerp(c00, c10, fx), lerp(c01, c11, fx), fy);
            float max_luma = max(room_luma * 2.5, 0.02);
            float env_luma = dot(env, LUMA);
            if (env_luma > max_luma) {
                env *= max_luma / env_luma;
            }
            fill = lerp(r, env, 0.65) * scale;
        }
    }
    reflected[at.xy] = fill;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void room_clamp(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    float4 room = cells[CELLS];
    if (room.a == 0.0) return;
    float3 r = clean3(room.rgb);
    float cap = max(dot(r, LUMA) * scale, 0.01);
    float3 was = clean3(reflected[at.xy]);
    float has = dot(was, LUMA);
    if (has > cap) {
        reflected[at.xy] = was * (cap / has);
    }
}
"#;

struct ComputePass {
    root: ID3D12RootSignature,
    room_clear: ID3D12PipelineState,
    env_clear: ID3D12PipelineState,
    room_clamp: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for ComputePass {}
unsafe impl Sync for ComputePass {}

struct FastPass {
    /// Lazily compiled only when `room_clear`, `env_clear`, or `room_clamp` is
    /// used; pure hardware `ClearUnorderedAccessViewFloat` compiles ZERO shaders.
    compute: OnceLock<Option<ComputePass>>,
    _cpu_heap: ID3D12DescriptorHeap,
    gpu_heap: ID3D12DescriptorHeap,
    cpu_start: usize,
    gpu_cpu_start: usize,
    gpu_start: u64,
    step: u32,
    next: AtomicU32,
}
// SAFETY: D3D12 objects are free-threaded; slot ring is indexed atomically.
unsafe impl Send for FastPass {}
unsafe impl Sync for FastPass {}

fn make_compute(device: &ID3D12Device) -> windows::core::Result<ComputePass> {
    let clear_bc = crate::host::compile(SOURCE, s!("room_clear"), s!("cs_5_1"))?;
    let env_bc = crate::host::compile(SOURCE, s!("env_clear"), s!("cs_5_1"))?;
    let clamp_bc = crate::host::compile(SOURCE, s!("room_clamp"), s!("cs_5_1"))?;
    let root = crate::root_sig_fallback::create_root_signature_or_text(device, &clear_bc, SOURCE)?;
    // SAFETY: plain D3D12 creations with live `root` and shader bytecodes.
    unsafe {
        let make_pso = |bc: &[u8]| -> windows::core::Result<ID3D12PipelineState> {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bc.as_ptr().cast(),
                    BytecodeLength: bc.len(),
                },
                ..Default::default()
            };
            let _igc = crate::intelgen::igc_lock();
            crate::host::own_pipeline(device.CreateComputePipelineState(&desc), "ambient, quick clears and clamp")
        };
        Ok(ComputePass {
            room_clear: make_pso(&clear_bc)?,
            env_clear: make_pso(&env_bc)?,
            room_clamp: make_pso(&clamp_bc)?,
            root,
        })
    }
}

fn make_pass(device: &ID3D12Device) -> windows::core::Result<FastPass> {
    let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    // SAFETY: plain D3D12 heap creations and descriptor queries (no shader compile).
    unsafe {
        let cpu_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: kind,
            NumDescriptors: SLOTS,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        })?;
        let gpu_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: kind,
            NumDescriptors: SLOTS,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })?;
        Ok(FastPass {
            compute: OnceLock::new(),
            cpu_start: cpu_heap.GetCPUDescriptorHandleForHeapStart().ptr,
            gpu_cpu_start: gpu_heap.GetCPUDescriptorHandleForHeapStart().ptr,
            gpu_start: gpu_heap.GetGPUDescriptorHandleForHeapStart().ptr,
            step: device.GetDescriptorHandleIncrementSize(kind),
            _cpu_heap: cpu_heap,
            gpu_heap,
            next: AtomicU32::new(0),
        })
    }
}

fn pass() -> Option<&'static FastPass> {
    static PASS: OnceLock<Option<FastPass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make_pass(&host.device)
            .inspect_err(|e| tracing::warn!(error = %e, "reflection fast clear/env/clamp pass unavailable"))
            .ok()
    })
    .as_ref()
}

/// Telemetry counters logged every 10 s when any fast reflection op fires:
/// `[clear_zero, clear_room, clear_env, water_clamped, in_heap, heap_fallback]`.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn note_stat(index: usize, effect: ClearEffect) {
    STATS[index].fetch_add(1, Ordering::Relaxed);
    match effect {
        ClearEffect::Preserved | ClearEffect::ComputeState => {
            STATS[4].fetch_add(1, Ordering::Relaxed);
        }
        ClearEffect::HeapChanged | ClearEffect::HeapOnly => {
            STATS[5].fetch_add(1, Ordering::Relaxed);
        }
        ClearEffect::None => {}
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let Ok(mut last) = LAST.try_lock() else { return };
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    let secs = now.duration_since(since).as_secs_f32();
    if secs < 10.0 {
        return;
    }
    *last = Some(now);
    let cz = STATS[0].swap(0, Ordering::Relaxed);
    let cr = STATS[1].swap(0, Ordering::Relaxed);
    let ce = STATS[2].swap(0, Ordering::Relaxed);
    let wc = STATS[3].swap(0, Ordering::Relaxed);
    let ih = STATS[4].swap(0, Ordering::Relaxed);
    let hf = STATS[5].swap(0, Ordering::Relaxed);
    if cz + cr + ce + wc > 0 {
        tracing::info!(
            "reflection fast-clear (last {:.0} s): u31 {} zero / {} room / {} env, water clamped {} (in_heap={}, heap_switch_fallback={})",
            secs,
            cz,
            cr,
            ce,
            wc,
            ih,
            hf,
        );
    }
}

fn uav_desc_2d(format: DXGI_FORMAT, mip_slice: u32) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV {
                MipSlice: mip_slice,
                PlaneSlice: 0,
            },
        },
    }
}

impl FastPass {
    fn bind_cpu_uav(
        &self,
        device: &ID3D12Device,
        tex: &ID3D12Resource,
        format: DXGI_FORMAT,
        mip_slice: u32,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let slot = self.next.fetch_add(1, Ordering::Relaxed) % SLOTS;
        let offset = (slot * self.step) as usize;
        let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu_start + offset,
        };
        let desc = uav_desc_2d(format, mip_slice);
        // SAFETY: live device, texture, and dedicated non-shader-visible CPU heap slot.
        unsafe {
            device.CreateUnorderedAccessView(tex, None::<&ID3D12Resource>, Some(&desc), cpu);
        }
        cpu
    }

    fn bind_uav(
        &self,
        device: &ID3D12Device,
        tex: &ID3D12Resource,
        format: DXGI_FORMAT,
        mip_slice: u32,
    ) -> (D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_GPU_DESCRIPTOR_HANDLE) {
        let slot = self.next.fetch_add(1, Ordering::Relaxed) % SLOTS;
        let offset = (slot * self.step) as usize;
        let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu_start + offset,
        };
        let gpu_cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu_cpu_start + offset,
        };
        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu_start + u64::from(slot * self.step),
        };
        let desc = uav_desc_2d(format, mip_slice);
        // SAFETY: live device, texture, and dedicated heap slots.
        unsafe {
            device.CreateUnorderedAccessView(tex, None::<&ID3D12Resource>, Some(&desc), cpu);
            device.CreateUnorderedAccessView(tex, None::<&ID3D12Resource>, Some(&desc), gpu_cpu);
        }
        (cpu, gpu)
    }

    fn record_zero_clear(
        &self,
        device: &ID3D12Device,
        list: &HostList,
        tex: &ID3D12Resource,
        format: DXGI_FORMAT,
        mip_slice: u32,
        tex_layout: Option<u32>,
        in_heap_gpu: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    ) -> ClearEffect {
        list.leave_mesh();
        let clear = [0.0f32; 4];
        let sub = [mip_slice, 0, 0, 0, 0, 0];
        let clear_sync = [
            crate::barriers::SYNC_CLEAR_UNORDERED_ACCESS_VIEW,
            crate::barriers::SYNC_ALL_SHADING | crate::barriers::SYNC_CLEAR_UNORDERED_ACCESS_VIEW,
        ];
        if let Some(gpu) = in_heap_gpu {
            let cpu = self.bind_cpu_uav(device, tex, format, mip_slice);
            // SAFETY: open list, tex in UNORDERED_ACCESS layout, `gpu` resides
            // in the title's already-bound shader-visible view heap, `cpu` in `_cpu_heap`.
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_clear_uav(list);
            unsafe {
                list.list.ClearUnorderedAccessViewFloat(gpu, cpu, tex, &clear, &[]);
            }
            crate::barriers::uav_wait_texture_and_buffers(list, tex, sub, tex_layout, clear_sync, &[]);
            ClearEffect::Preserved
        } else {
            let (cpu, gpu) = self.bind_uav(device, tex, format, mip_slice);
            // SAFETY: open list, tex in UNORDERED_ACCESS layout, `gpu` in bound `gpu_heap`.
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_clear_uav(list);
            unsafe {
                list.list.SetDescriptorHeaps(&[Some(self.gpu_heap.clone())]);
                list.list.ClearUnorderedAccessViewFloat(gpu, cpu, tex, &clear, &[]);
            }
            crate::barriers::uav_wait_texture_and_buffers(list, tex, sub, tex_layout, clear_sync, &[]);
            static KEEP_PSO: OnceLock<bool> = OnceLock::new();
            if crate::perf_flags::env_bool_default_off(
                &KEEP_PSO,
                "XIAOHU_REFLECT_CLEAR_KEEP_PSO",
                "retain the pipeline across hardware reflection clears",
            ) && crate::mesh_rest::mode() == crate::mesh_rest::Mode::Off {
                // leave_mesh cannot replace the PSO or consume a tracked mesh bind in this mode.
                ClearEffect::HeapOnly
            } else {
                ClearEffect::HeapChanged
            }
        }
    }

    fn compute(&self, device: &ID3D12Device) -> Option<&ComputePass> {
        self.compute
            .get_or_init(|| {
                make_compute(device)
                    .inspect_err(|e| tracing::warn!(error = %e, "reflection fast compute pass unavailable"))
                    .ok()
            })
            .as_ref()
    }

    #[allow(clippy::too_many_arguments)]
    fn record_cells_fill(
        &self,
        device: &ID3D12Device,
        list: &HostList,
        tex: &ID3D12Resource,
        format: DXGI_FORMAT,
        mip_slice: u32,
        tex_layout: Option<u32>,
        size: [u32; 2],
        cells: &ID3D12Resource,
        scale: f32,
        env: bool,
        in_heap_gpu: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    ) -> ClearEffect {
        let Some(cp) = self.compute(device) else {
            return self.record_zero_clear(device, list, tex, format, mip_slice, tex_layout, in_heap_gpu);
        };
        list.leave_mesh();
        let (gpu, effect) = if let Some(gpu) = in_heap_gpu {
            (gpu, ClearEffect::ComputeState)
        } else {
            let (_cpu, gpu) = self.bind_uav(device, tex, format, mip_slice);
            // SAFETY: open list and shader-visible fallback heap.
            unsafe { list.list.SetDescriptorHeaps(&[Some(self.gpu_heap.clone())]) };
            (gpu, ClearEffect::HeapChanged)
        };
        let words = [scale.to_bits(), size[0], size[1], 1u32];
        let pso = if env { &cp.env_clear } else { &cp.room_clear };
        // SAFETY: an open list, tex in UNORDERED_ACCESS layout, cells UAV buffer.
        crate::barriers::drop_covered::work(list);
        crate::barriers::dirty_stages::mark_compute(list);
        unsafe {
            list.list.SetComputeRootSignature(&cp.root);
            list.list.SetComputeRoot32BitConstants(0, 4, words.as_ptr().cast(), 0);
            list.list.SetComputeRootDescriptorTable(1, gpu);
            list.list.SetComputeRootUnorderedAccessView(2, cells.GetGPUVirtualAddress());
            list.list.SetPipelineState(pso);
            list.list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        }
        crate::barriers::uav_wait_texture_and_buffers(
            list,
            tex,
            [mip_slice, 0, 0, 0, 0, 0],
            tex_layout,
            [
                crate::barriers::SYNC_COMPUTE_SHADING,
                crate::barriers::SYNC_ALL_SHADING | crate::barriers::SYNC_CLEAR_UNORDERED_ACCESS_VIEW,
            ],
            &[cells],
        );
        effect
    }

    #[allow(clippy::too_many_arguments)]
    fn record_room_clamp(
        &self,
        device: &ID3D12Device,
        list: &HostList,
        tex: &ID3D12Resource,
        format: DXGI_FORMAT,
        mip_slice: u32,
        tex_layout: Option<u32>,
        size: [u32; 2],
        cells: &ID3D12Resource,
        cap: f32,
        in_heap_gpu: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    ) -> ClearEffect {
        let Some(cp) = self.compute(device) else {
            return ClearEffect::None;
        };
        list.leave_mesh();
        let (gpu, effect) = if let Some(gpu) = in_heap_gpu {
            (gpu, ClearEffect::ComputeState)
        } else {
            let (_cpu, gpu) = self.bind_uav(device, tex, format, mip_slice);
            // SAFETY: open list and shader-visible fallback heap.
            unsafe { list.list.SetDescriptorHeaps(&[Some(self.gpu_heap.clone())]) };
            (gpu, ClearEffect::HeapChanged)
        };
        let words = [cap.to_bits(), size[0], size[1], 0u32];
        let sub = [mip_slice, 0, 0, 0, 0, 0];
        crate::barriers::uav_wait_texture_and_buffers(
            list,
            tex,
            sub,
            tex_layout,
            [
                crate::barriers::SYNC_ALL_SHADING | crate::barriers::SYNC_CLEAR_UNORDERED_ACCESS_VIEW,
                crate::barriers::SYNC_COMPUTE_SHADING,
            ],
            &[cells],
        );
        // SAFETY: an open list, tex in UNORDERED_ACCESS layout, cells UAV buffer.
        crate::barriers::drop_covered::work(list);
        crate::barriers::dirty_stages::mark_compute(list);
        unsafe {
            list.list.SetComputeRootSignature(&cp.root);
            list.list.SetComputeRoot32BitConstants(0, 4, words.as_ptr().cast(), 0);
            list.list.SetComputeRootDescriptorTable(1, gpu);
            list.list.SetComputeRootUnorderedAccessView(2, cells.GetGPUVirtualAddress());
            list.list.SetPipelineState(&cp.room_clamp);
            list.list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        }
        crate::barriers::uav_wait_texture_and_buffers(
            list,
            tex,
            sub,
            tex_layout,
            [
                crate::barriers::SYNC_COMPUTE_SHADING,
                crate::barriers::SYNC_ALL_SHADING | crate::barriers::SYNC_CLEAR_UNORDERED_ACCESS_VIEW,
            ],
            &[cells],
        );
        effect
    }
}

const UNORDERED_ACCESS: u32 = 0x8;

/// Clears or fills `u31` (2D `R11G11B10_FLOAT` reflection UAV) in place of a
/// skipped `CS_RayMiss` dispatch when explicitly opted in via
/// `XIAOHU_REFLECT_FAST_CLEAR` / `VICTORY_REFLECT_FAST_CLEAR`. When
/// `in_heap_gpu` is `Some(handle)` inside the already-bound shader-visible view
/// heap, executes with ZERO `SetDescriptorHeaps` GPU Wait-For-Idle pipeline
/// drains.
pub(crate) fn clear_u31(
    list: &HostList,
    resource: This,
    mip_slice: u32,
    in_heap_gpu: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    mode_override: Option<FastClearMode>,
) -> ClearEffect {
    let mode = mode_override.unwrap_or_else(fast_clear_mode);
    if mode == FastClearMode::Off {
        return ClearEffect::None;
    }
    let (Some(host), Some(pass)) = (host(), pass()) else {
        return ClearEffect::None;
    };
    let Some(copy) = crate::resource::host_copy(resource) else {
        return ClearEffect::None;
    };
    let tex = &copy.texture;
    // SAFETY: live resource.
    let desc = unsafe { tex.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.Format.0 != 26
        || desc.SampleDesc.Count != 1
        || !desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        || desc.Width == 0
        || desc.Height == 0
        || mip_slice >= u32::from(desc.MipLevels)
    {
        return ClearEffect::None;
    }
    let w = ((desc.Width as u32) >> mip_slice).max(1);
    let h = (desc.Height >> mip_slice).max(1);
    let tex_layout = (crate::perf_flags::scoped_barriers() && copy.rest().is_none())
        .then(|| list.layout_of_now(&copy, mip_slice))
        .flatten();
    crate::list::uses(list, resource, UNORDERED_ACCESS);
    list.keep(tex);
    let (stat_idx, effect) = match mode {
        FastClearMode::Off => return ClearEffect::None,
        FastClearMode::Zero => (
            0,
            pass.record_zero_clear(&host.device, list, tex, desc.Format, mip_slice, tex_layout, in_heap_gpu),
        ),
        FastClearMode::Room(scale) => {
            if let Some(cells) = crate::ambient::cells_buffer() {
                list.keep(cells);
                (
                    1,
                    pass.record_cells_fill(
                        &host.device,
                        list,
                        tex,
                        desc.Format,
                        mip_slice,
                        tex_layout,
                        [w, h],
                        cells,
                        scale,
                        false,
                        in_heap_gpu,
                    ),
                )
            } else {
                (
                    0,
                    pass.record_zero_clear(&host.device, list, tex, desc.Format, mip_slice, tex_layout, in_heap_gpu),
                )
            }
        }
        FastClearMode::Env(scale) => {
            if let Some(cells) = crate::ambient::cells_buffer() {
                list.keep(cells);
                (
                    2,
                    pass.record_cells_fill(
                        &host.device,
                        list,
                        tex,
                        desc.Format,
                        mip_slice,
                        tex_layout,
                        [w, h],
                        cells,
                        scale,
                        true,
                        in_heap_gpu,
                    ),
                )
            } else {
                (
                    0,
                    pass.record_zero_clear(&host.device, list, tex, desc.Format, mip_slice, tex_layout, in_heap_gpu),
                )
            }
        }
    };
    note_stat(stat_idx, effect);
    effect
}

/// Clamps `u31` (2D `R11G11B10_FLOAT` reflection UAV) in place after a native
/// `CS_RayMiss` dispatch (`XIAOHU_REFLECT_WATER_CLAMP` / `VICTORY_REFLECT_WATER_CLAMP=<cap>`).
pub(crate) fn clamp_u31(
    list: &HostList,
    resource: This,
    mip_slice: u32,
    cap: f32,
    in_heap_gpu: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
) -> ClearEffect {
    if cap <= 0.0 {
        return ClearEffect::None;
    }
    let (Some(host), Some(pass), Some(cells)) = (host(), pass(), crate::ambient::cells_buffer()) else {
        return ClearEffect::None;
    };
    let Some(copy) = crate::resource::host_copy(resource) else {
        return ClearEffect::None;
    };
    let tex = &copy.texture;
    // SAFETY: live resource.
    let desc = unsafe { tex.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.Format.0 != 26
        || desc.SampleDesc.Count != 1
        || !desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        || desc.Width == 0
        || desc.Height == 0
        || mip_slice >= u32::from(desc.MipLevels)
    {
        return ClearEffect::None;
    }
    let w = ((desc.Width as u32) >> mip_slice).max(1);
    let h = (desc.Height >> mip_slice).max(1);
    let tex_layout = (crate::perf_flags::scoped_barriers() && copy.rest().is_none())
        .then(|| list.layout_of_now(&copy, mip_slice))
        .flatten();
    crate::list::uses(list, resource, UNORDERED_ACCESS);
    list.keep(tex);
    list.keep(cells);
    let effect = pass.record_room_clamp(
        &host.device,
        list,
        tex,
        desc.Format,
        mip_slice,
        tex_layout,
        [w, h],
        cells,
        cap,
        in_heap_gpu,
    );
    if effect != ClearEffect::None {
        note_stat(3, effect);
    }
    effect
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflect_fast_switches_and_shaders() {
        assert_eq!(parse_fast_clear(None, false), FastClearMode::Off);
        assert_eq!(parse_fast_clear(Some(""), false), FastClearMode::Off);
        assert_eq!(parse_fast_clear(Some("0"), false), FastClearMode::Off);
        assert_eq!(parse_fast_clear(Some("off"), false), FastClearMode::Off);
        assert_eq!(parse_fast_clear(None, true), FastClearMode::Off);
        assert_eq!(parse_fast_clear(Some("0"), true), FastClearMode::Off);
        assert_eq!(parse_fast_clear(Some("off"), true), FastClearMode::Off);
        assert_eq!(parse_fast_clear(Some("zero"), false), FastClearMode::Zero);
        assert_eq!(parse_fast_clear(Some("clear"), false), FastClearMode::Zero);
        assert_eq!(parse_fast_clear(Some("room"), false), FastClearMode::Room(DEFAULT_ROOM_SCALE));
        assert_eq!(parse_fast_clear(Some("room:0.4"), true), FastClearMode::Room(0.4));
        assert_eq!(parse_fast_clear(Some("env"), false), FastClearMode::Env(DEFAULT_ENV_SCALE));
        assert_eq!(parse_fast_clear(Some("env:0.6"), false), FastClearMode::Env(0.6));

        // Safe default when env var is unset: Off for all layers (left-out rays keep
        // screen-space results). Explicit zero / room / env overrides remain opt-in.
        let opaque = crate::ambient::MISS_OPAQUE;
        let alpha = crate::ambient::MISS_ALPHA;
        assert_eq!(parse_fast_clear_for_layer(None, false, opaque), FastClearMode::Off);
        assert_eq!(parse_fast_clear_for_layer(None, false, alpha), FastClearMode::Off);
        assert_eq!(parse_fast_clear_for_layer(None, true, opaque), FastClearMode::Off);
        assert_eq!(parse_fast_clear_for_layer(None, true, alpha), FastClearMode::Off);
        assert_eq!(parse_fast_clear_for_layer(Some(""), true, alpha), FastClearMode::Off);
        assert_eq!(parse_fast_clear_for_layer(Some("0"), true, alpha), FastClearMode::Off);
        assert_eq!(parse_fast_clear_for_layer(Some("off"), true, alpha), FastClearMode::Off);
        assert_eq!(parse_fast_clear_for_layer(Some("zero"), true, opaque), FastClearMode::Zero);
        assert_eq!(parse_fast_clear_for_layer(Some("zero"), true, alpha), FastClearMode::Zero);
        assert_eq!(parse_fast_clear_for_layer(Some("1"), true, alpha), FastClearMode::Zero);
        assert_eq!(parse_fast_clear_for_layer(Some("room:0.3"), true, opaque), FastClearMode::Room(0.3));
        assert_eq!(parse_fast_clear_for_layer(Some("room:0.3"), true, alpha), FastClearMode::Room(0.3));
        assert_eq!(parse_fast_clear_for_layer(Some("env:0.6"), true, alpha), FastClearMode::Env(0.6));

        assert_eq!(parse_water_clamp(None), None);
        assert_eq!(parse_water_clamp(Some("0")), None);
        assert_eq!(parse_water_clamp(Some("2.5")), Some(2.5));

        assert!(crate::host::compile(SOURCE, s!("room_clear"), s!("cs_5_1")).is_ok());
        assert!(crate::host::compile(SOURCE, s!("env_clear"), s!("cs_5_1")).is_ok());
        assert!(crate::host::compile(SOURCE, s!("room_clamp"), s!("cs_5_1")).is_ok());
    }
}
