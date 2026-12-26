//! Pre-upscaler scene-colour sanitization (`XIAOHU_UPSCALE_SANITIZE`, alias
//! `VICTORY_UPSCALE_SANITIZE`, default OFF).
//!
//! A single `NaN`, `±Inf`, or extreme ray-tracing firefly in the upscaler's
//! scene-colour input can smear across temporal history in DLSS, FSR, or XeSS
//! as persistent sparkles or black blotches. When enabled, this module runs a
//! tiny compute pass immediately before the upscaler reads the colour buffer:
//!
//! - `off` (default): single `OnceLock` check, zero allocations, zero shaders,
//!   byte-identical original upscaler path.
//! - `nan` (also `1` / `on` / `true` / `yes`): replaces only non-finite
//!   (`NaN` / `±Inf`) channels with the finite 3x3 neighbourhood average (or
//!   `0.0` if every neighbour is non-finite). Finite pixels take an unentered
//!   branch with zero floating-point arithmetic, preserving their bits
//!   identically.
//! - `firefly` (also `2`): performs `nan` sanitization, clamps negative RGB
//!   to `0.0`, and clamps isolated single-pixel bright outliers whose peak
//!   channel exceeds `max(nbr_max * 8.0, 4.0 * pre_exposure)` against the 3x3
//!   neighbourhood maximum while preserving chromaticity.
//!
//! The pass reads the title's colour texture directly as an SRV (no extra copy
//! and no state change on the title's texture) and writes a layer-owned scratch
//! texture of matching size and floating-point format, which is handed to the
//! upscaler in `NON_PIXEL_SHADER_RESOURCE`.

use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::HostList;

/// Active sanitization mode (`XIAOHU_UPSCALE_SANITIZE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    Nan,
    Firefly,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Nan => "nan",
            Mode::Firefly => "firefly",
        }
    }

    fn pipeline_index(self) -> Option<usize> {
        match self {
            Mode::Off => None,
            Mode::Nan => Some(0),
            Mode::Firefly => Some(1),
        }
    }
}

/// Threadgroup dimensions (`16x8 = 128` threads; divides `1120x624`, `1920x1080`,
/// `2560x1440`, and `3840x2160` with zero wasted edge lanes).
const GROUP_X: u32 = 16;
const GROUP_Y: u32 = 8;

/// Descriptor ring capacity (2 descriptors per dispatch: `t0` SRV + `u0` UAV).
const VIEWS: u32 = 64;

/// Default relative multiplier over the 3x3 neighbourhood peak in `firefly` mode.
const FIREFLY_MULT: f32 = 8.0;
/// Default minimum pre-exposed peak floor in `firefly` mode (scaled by `pre_exposure`).
const FIREFLY_FLOOR_BASE: f32 = 4.0;

/// Resting D3D12 state of our scratch texture (`NON_PIXEL_SHADER_RESOURCE`),
/// matching DLSS, FSR (`STATE_COMPUTE_READ`), and XeSS colour input expectations.
const REST_STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// Root constants passed to `SHADER_SOURCE` (`b0`, 4 x 32-bit values).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Params {
    width: u32,
    height: u32,
    firefly_mult: f32,
    firefly_floor: f32,
}

const CONSTANTS: u32 = (size_of::<Params>() / 4) as u32;
const _: () = assert!(CONSTANTS == 4);

/// HLSL `cs_5_1` compute shaders for `nan` and `firefly` sanitization.
///
/// Non-finite detection uses pure integer IEEE-754 exponent checks via `asuint`
/// (`(bits & 0x7F800000u) == 0x7F800000u`) so neither FXC nor GPU drivers can
/// fold away `isnan`/`isinf` under default fast-math compilation.
const SHADER_SOURCE: &str = r#"
Texture2D<float4> src : register(t0);
RWTexture2D<float4> dst : register(u0);

cbuffer Params : register(b0) {
    uint width;
    uint height;
    float firefly_mult;
    float firefly_floor;
};

[numthreads(16, 8, 1)]
void main_nan(uint3 dtid : SV_DispatchThreadID) {
    if (dtid.x >= width || dtid.y >= height) {
        return;
    }
    int2 p = int2(dtid.xy);
    float4 c = src.Load(int3(p, 0));
    uint4 bits = asuint(c);
    bool4 bad = (bits & 0x7F800000u) == 0x7F800000u;
    if (any(bad)) {
        float4 sum = float4(0.0, 0.0, 0.0, 0.0);
        float4 cnt = float4(0.0, 0.0, 0.0, 0.0);
        [unroll]
        for (int dy = -1; dy <= 1; ++dy) {
            [unroll]
            for (int dx = -1; dx <= 1; ++dx) {
                if (dx == 0 && dy == 0) {
                    continue;
                }
                int2 q = p + int2(dx, dy);
                if (q.x < 0 || q.y < 0 || q.x >= int(width) || q.y >= int(height)) {
                    continue;
                }
                float4 n = src.Load(int3(q, 0));
                bool4 ok = (asuint(n) & 0x7F800000u) != 0x7F800000u;
                sum += ok ? n : float4(0.0, 0.0, 0.0, 0.0);
                cnt += ok ? float4(1.0, 1.0, 1.0, 1.0) : float4(0.0, 0.0, 0.0, 0.0);
            }
        }
        float4 repl = (cnt > 0.0) ? (sum / cnt) : float4(0.0, 0.0, 0.0, 0.0);
        bool4 repl_bad = (asuint(repl) & 0x7F800000u) == 0x7F800000u;
        repl = repl_bad ? float4(0.0, 0.0, 0.0, 0.0) : repl;
        c = bad ? repl : c;
    }
    dst[p] = c;
}

// 18x10 halo tile for a 16x8 threadgroup (180 texels, 2,880 bytes LDS).
// .rgb holds finite non-negative neighbour RGB (0 if invalid or out of bounds); .a holds 1.0 if valid else 0.0.
groupshared float4 s_tile[180];

[numthreads(16, 8, 1)]
void main_firefly(
    uint3 gid : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    uint3 dtid : SV_DispatchThreadID
) {
    uint tid = gtid.y * 16u + gtid.x;
    int2 origin = int2(gid.xy) * int2(16, 8) - int2(1, 1);

    [unroll]
    for (uint idx = tid; idx < 180u; idx += 128u) {
        uint ty = idx / 18u;
        uint tx = idx - ty * 18u;
        int2 sc = origin + int2(tx, ty);
        if (sc.x >= 0 && sc.y >= 0 && sc.x < int(width) && sc.y < int(height)) {
            float3 v = src.Load(int3(sc, 0)).rgb;
            bool3 bad3 = (asuint(v) & 0x7F800000u) == 0x7F800000u;
            bool ok = !any(bad3);
            float3 clean_v = ok ? max(v, float3(0.0, 0.0, 0.0)) : float3(0.0, 0.0, 0.0);
            s_tile[idx] = float4(clean_v, ok ? 1.0 : 0.0);
        } else {
            s_tile[idx] = float4(0.0, 0.0, 0.0, 0.0);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (dtid.x >= width || dtid.y >= height) {
        return;
    }

    int2 p = int2(dtid.xy);
    float4 c = src.Load(int3(p, 0));
    uint4 bits = asuint(c);
    bool4 bad = (bits & 0x7F800000u) == 0x7F800000u;

    uint cx = gtid.x + 1u;
    uint cy = gtid.y + 1u;
    uint row0 = (cy - 1u) * 18u + cx;
    uint row1 = cy * 18u + cx;
    uint row2 = (cy + 1u) * 18u + cx;

    float4 n0 = s_tile[row0 - 1u];
    float4 n1 = s_tile[row0];
    float4 n2 = s_tile[row0 + 1u];
    float4 n3 = s_tile[row1 - 1u];
    float4 n4 = s_tile[row1 + 1u];
    float4 n5 = s_tile[row2 - 1u];
    float4 n6 = s_tile[row2];
    float4 n7 = s_tile[row2 + 1u];

    float3 max_rgb = max(
        max(max(n0.rgb, n1.rgb), max(n2.rgb, n3.rgb)),
        max(max(n4.rgb, n5.rgb), max(n6.rgb, n7.rgb))
    );
    float nbr_max = max(max_rgb.r, max(max_rgb.g, max_rgb.b));

    if (any(bad)) {
        float3 sum = n0.rgb + n1.rgb + n2.rgb + n3.rgb + n4.rgb + n5.rgb + n6.rgb + n7.rgb;
        float cnt = n0.a + n1.a + n2.a + n3.a + n4.a + n5.a + n6.a + n7.a;
        float3 avg = (cnt > 0.0) ? (sum / cnt) : float3(0.0, 0.0, 0.0);
        bool3 avg_bad = (asuint(avg) & 0x7F800000u) == 0x7F800000u;
        avg = avg_bad ? float3(0.0, 0.0, 0.0) : avg;
        c.rgb = bad.rgb ? avg : c.rgb;
        c.a = bad.a ? 1.0 : c.a;
    }

    c.rgb = max(c.rgb, float3(0.0, 0.0, 0.0));

    float peak = max(c.r, max(c.g, c.b));
    float limit = max(nbr_max * firefly_mult, firefly_floor);
    if (peak > limit && peak > 0.0) {
        c.rgb *= (limit / peak);
    }

    dst[p] = c;
}
"#;

static MODE: OnceLock<Mode> = OnceLock::new();
static GIVEN_UP: OnceLock<String> = OnceLock::new();
static PASS: OnceLock<Option<Pass>> = OnceLock::new();
static LOGGED_ACTIVE: AtomicBool = AtomicBool::new(false);
static LOGGED_SKIP_FORMAT: AtomicBool = AtomicBool::new(false);
static DISPATCHES: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);

fn unquoted_once(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map_or(value, str::trim)
}

fn is_non_blank(value: &OsStr) -> bool {
    value.to_str().is_none_or(|s| !unquoted_once(s).is_empty())
}

fn parse_mode_value(name: &str, value: &OsStr) -> Mode {
    let Some(raw) = value.to_str() else {
        tracing::warn!(
            "{name}: {value:?} is not Unicode text, read as off; use off, nan, or firefly"
        );
        return Mode::Off;
    };
    let word = unquoted_once(raw);
    if word.is_empty()
        || word.eq_ignore_ascii_case("0")
        || word.eq_ignore_ascii_case("off")
        || word.eq_ignore_ascii_case("false")
        || word.eq_ignore_ascii_case("no")
        || word.eq_ignore_ascii_case("none")
    {
        return Mode::Off;
    }
    if word.eq_ignore_ascii_case("nan")
        || word.eq_ignore_ascii_case("1")
        || word.eq_ignore_ascii_case("on")
        || word.eq_ignore_ascii_case("true")
        || word.eq_ignore_ascii_case("yes")
    {
        return Mode::Nan;
    }
    if word.eq_ignore_ascii_case("firefly") || word.eq_ignore_ascii_case("2") {
        return Mode::Firefly;
    }
    tracing::warn!(
        "{name}: {raw:?} is not one of off, nan, firefly; read as off"
    );
    Mode::Off
}

/// Parses `XIAOHU_UPSCALE_SANITIZE` (alias `VICTORY_UPSCALE_SANITIZE`, default OFF).
fn parse_mode(primary: Option<&OsStr>, alias: Option<&OsStr>) -> Mode {
    if let Some(v) = primary.filter(|v| is_non_blank(v)) {
        parse_mode_value("XIAOHU_UPSCALE_SANITIZE", v)
    } else if let Some(v) = alias.filter(|v| is_non_blank(v)) {
        parse_mode_value("VICTORY_UPSCALE_SANITIZE", v)
    } else {
        Mode::Off
    }
}

/// Active mode for this run, cached once.
pub(crate) fn mode() -> Mode {
    *MODE.get_or_init(|| {
        parse_mode(
            std::env::var_os("XIAOHU_UPSCALE_SANITIZE").as_deref(),
            std::env::var_os("VICTORY_UPSCALE_SANITIZE").as_deref(),
        )
    })
}

/// Resolves a floating-point DXGI view/storage format eligible for sanitization.
///
/// Integer/UNORM formats cannot represent `NaN` or `±Inf` and return `None` so
/// the original colour texture passes straight to the upscaler at zero cost.
fn float_view_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
            Some(DXGI_FORMAT_R16G16B16A16_FLOAT)
        }
        DXGI_FORMAT_R11G11B10_FLOAT => Some(DXGI_FORMAT_R11G11B10_FLOAT),
        DXGI_FORMAT_R32G32B32A32_FLOAT | DXGI_FORMAT_R32G32B32A32_TYPELESS => {
            Some(DXGI_FORMAT_R32G32B32A32_FLOAT)
        }
        _ => None,
    }
}

/// Builds the shader parameters clamped to the active render subrect inside `tex_size`.
fn build_params(render: [u32; 2], tex_size: [u32; 2], pre_exposure: f32) -> Option<Params> {
    let width = if render[0] == 0 { tex_size[0] } else { render[0].min(tex_size[0]) };
    let height = if render[1] == 0 { tex_size[1] } else { render[1].min(tex_size[1]) };
    if width == 0 || height == 0 {
        return None;
    }
    let safe_pre = if pre_exposure.is_finite() && pre_exposure > 0.0 { pre_exposure } else { 1.0 };
    Some(Params {
        width,
        height,
        firefly_mult: FIREFLY_MULT,
        firefly_floor: FIREFLY_FLOOR_BASE * safe_pre,
    })
}

fn dispatch_groups(width: u32, height: u32) -> (u32, u32) {
    (width.div_ceil(GROUP_X), height.div_ceil(GROUP_Y))
}

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!(
            "upscaler sanitize: given up for the run; upscaler reads raw colour input: {why}"
        );
    }
}

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipelines: [OnceLock<Option<ID3D12PipelineState>>; 2],
    scratch: Mutex<Option<ID3D12Resource>>,
}

// SAFETY: D3D12 device objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = |kind, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1),
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: descriptor ranges and root parameters live through serialization.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipelines: [OnceLock::new(), OnceLock::new()],
                scratch: Mutex::new(None),
            })
        }
    }

    fn make(&self, device: &ID3D12Device, mode: Mode) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let entry = match mode {
            Mode::Nan => s!("main_nan"),
            Mode::Firefly => s!("main_firefly"),
            Mode::Off => return Err(windows::core::Error::empty()),
        };
        let code = crate::host::compile(SHADER_SOURCE, entry, s!("cs_5_1"))?;
        let _igc = crate::intelgen::igc_lock();
        // SAFETY: `self.root` and `code` live through `CreateComputePipelineState`.
        unsafe {
            let made = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            });
            crate::host::own_pipeline(made, "upscaler input sanitize")
        }
    }

    fn pipeline(&self, device: &ID3D12Device, mode: Mode) -> Option<&ID3D12PipelineState> {
        let idx = mode.pipeline_index()?;
        self.pipelines[idx]
            .get_or_init(|| {
                self.make(device, mode)
                    .map_err(|e| give_up(format!("pipeline for mode {} ({e})", mode.label())))
                    .ok()
            })
            .as_ref()
    }

    fn scratch(
        &self,
        device: &ID3D12Device,
        desc: &D3D12_RESOURCE_DESC,
        view_format: DXGI_FORMAT,
    ) -> Option<ID3D12Resource> {
        let mut slot = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = slot.as_ref() {
            // SAFETY: live D3D12 resource.
            let d = unsafe { existing.GetDesc() };
            if (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, view_format) {
                return Some(existing.clone());
            }
        }
        if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || desc.DepthOrArraySize != 1
            || desc.SampleDesc.Count != 1
        {
            give_up(format!("colour input is not a plain 2D texture ({desc:?})"));
            return None;
        }
        if !usable(device, view_format) {
            give_up(format!(
                "colour input format {} cannot be loaded and stored via typed UAV on this host",
                view_format.0
            ));
            return None;
        }
        // Not given up for one moment without memory: tried again.
        static FAILED: crate::later::Later = crate::later::Later::new();
        let frame = crate::frame::current();
        if FAILED.waits(frame) {
            return None;
        }
        let made_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: desc.Width,
            Height: desc.Height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: view_format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain default-heap UAV 2D texture in REST_STATE.
        let result = unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &made_desc,
                REST_STATE,
                None,
                &mut made,
            )
        };
        let made = match (result, made) {
            (Ok(()), Some(t)) => t,
            (result, _) => {
                if FAILED.failed(frame) {
                    tracing::warn!(
                        "upscaler sanitize: no scratch colour texture ({}x{}, format {}: {result:?}); the upscaler reads \
                         the raw colour until there is one",
                        desc.Width,
                        desc.Height,
                        view_format.0
                    );
                }
                return None;
            }
        };
        FAILED.made();
        crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
        crate::residency::set_resource(device, &made, crate::residency::Priority::Critical);
        MADE.fetch_add(1, Relaxed);
        *slot = Some(made.clone());
        Some(made)
    }
}

fn usable(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: plain format-support query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            (&raw mut support).cast(),
            size_of_val(&support) as u32,
        )
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_SHADER_LOAD.0 != 0
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    PASS.get_or_init(|| {
        Pass::new(device)
            .map_err(|e| give_up(format!("descriptor heap or root signature ({e})")))
            .ok()
    })
    .as_ref()
}

/// Optional startup prewarm when both `XIAOHU_UPSCALER_PREWARM=1` and
/// `XIAOHU_UPSCALE_SANITIZE` are enabled. Strictly a no-op when sanitize is off.
pub(crate) fn prewarm(device: &ID3D12Device) -> windows::core::Result<()> {
    let active = mode();
    let Some(idx) = active.pipeline_index() else {
        return Ok(());
    };
    crate::upscaler_prewarm::publish(&PASS, || Pass::new(device).map(Some))?;
    if let Some(Some(p)) = PASS.get() {
        crate::upscaler_prewarm::publish(&p.pipelines[idx], || p.make(device, active).map(Some))?;
    }
    Ok(())
}

/// Records the pre-upscaler colour sanitization pass onto `list` immediately
/// before DLSS, FSR, or XeSS evaluates.
///
/// Returns `Some(sanitized)` (in `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`,
/// already pinned on `list` via `list.keep`) when sanitization ran, or `None`
/// when `XIAOHU_UPSCALE_SANITIZE` is off, the colour format is non-float, or
/// setup failed (caller keeps the original colour resource unchanged).
pub(crate) fn record(
    list: &HostList,
    state: &mut crate::draw::State,
    color: &ID3D12Resource,
    render: [u32; 2],
    pre_exposure: f32,
    upscaler: &'static str,
) -> Option<ID3D12Resource> {
    let active = mode();
    if active == Mode::Off || GIVEN_UP.get().is_some() {
        return None;
    }
    let _zone = xiaohu_tracy::zone!("upscaler: sanitize colour");
    // SAFETY: live colour input resource.
    let desc = unsafe { color.GetDesc() };
    let Some(view_format) = float_view_format(desc.Format) else {
        if !LOGGED_SKIP_FORMAT.swap(true, Relaxed) {
            tracing::info!(
                mode = active.label(),
                upscaler,
                format = desc.Format.0,
                "upscaler sanitize: skipped non-float colour format (cannot hold NaN/Inf)"
            );
        }
        return None;
    };
    let params = build_params(render, [desc.Width as u32, desc.Height], pre_exposure)?;
    let host = crate::host::host()?;
    let pass = pass(&host.device)?;
    let pipeline = pass.pipeline(&host.device, active)?;
    let scratch = pass.scratch(&host.device, &desc, view_format)?;

    let slot = pass.next.fetch_add(1, Relaxed) % (VIEWS / 2) * 2;
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: pass.cpu + ((slot + at) * pass.step) as usize,
    };
    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: view_format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: view_format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    let (gx, gy) = dispatch_groups(params.width, params.height);

    crate::cardzones::own(list, "layer: upscaler input sanitize");
    list.leave_mesh();
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("upscaler input sanitize (ours, mode={})", active.label()));
    #[cfg(not(feature = "diagnostics"))]
    list.note_own("layer: upscaler input sanitize");
    crate::indirect_coalesce::flush(list);
    crate::barriers::drop_covered::opaque(list);
    crate::barriers::dirty_stages::mark_all(list);

    let l = &list.list;
    // SAFETY: open command list; live colour SRV and layer-owned scratch UAV;
    // disjoint descriptor ring slot; root signature and PSO live for process lifetime.
    unsafe {
        host.device.CreateShaderResourceView(color, Some(&srv), cpu(0));
        crate::shows::wrote(cpu(0), Some(color), "as upscaler sanitize source colour view");
        host.device.CreateUnorderedAccessView(&scratch, None::<&ID3D12Resource>, Some(&uav), cpu(1));
        crate::shows::wrote(cpu(1), Some(&scratch), "as upscaler sanitize target colour view");
        l.ResourceBarrier(&[crate::host::transition(
            &scratch,
            REST_STATE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(pipeline);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const params).cast(), 0);
        l.SetComputeRootDescriptorTable(
            1,
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) },
        );
        l.Dispatch(gx, gy, 1);
        l.ResourceBarrier(&[crate::host::transition(
            &scratch,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            REST_STATE,
        )]);
    }
    list.keep(&scratch);
    state.after_foreign(list);

    let dispatches = DISPATCHES.fetch_add(1, Relaxed) + 1;
    if !LOGGED_ACTIVE.swap(true, Relaxed) {
        tracing::info!(
            mode = active.label(),
            upscaler,
            render = format_args!("{}x{}", params.width, params.height),
            texture = format_args!("{}x{}", desc.Width, desc.Height),
            format = view_format.0,
            groups = format_args!("{gx}x{gy}"),
            firefly_mult = params.firefly_mult,
            firefly_floor = params.firefly_floor,
            dispatches,
            textures_made = MADE.load(Relaxed),
            "upscaler sanitize: active (XIAOHU_UPSCALE_SANITIZE)"
        );
    }
    Some(scratch)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn switch_defaults_off_and_parses_modes_and_alias() {
        assert_eq!(parse_mode(None, None), Mode::Off);
        assert_eq!(parse_mode(Some(OsStr::new("")), None), Mode::Off);
        assert_eq!(parse_mode(Some(OsStr::new("  ")), Some(OsStr::new(""))), Mode::Off);
        assert_eq!(parse_mode(Some(OsStr::new("0")), None), Mode::Off);
        assert_eq!(parse_mode(Some(OsStr::new("off")), None), Mode::Off);
        assert_eq!(parse_mode(Some(OsStr::new("false")), None), Mode::Off);
        assert_eq!(parse_mode(Some(OsStr::new("no")), None), Mode::Off);
        assert_eq!(parse_mode(Some(OsStr::new("none")), None), Mode::Off);

        assert_eq!(parse_mode(Some(OsStr::new("nan")), None), Mode::Nan);
        assert_eq!(parse_mode(Some(OsStr::new(" NAN \r\n")), None), Mode::Nan);
        assert_eq!(parse_mode(Some(OsStr::new("\"nan\"")), None), Mode::Nan);
        assert_eq!(parse_mode(Some(OsStr::new("1")), None), Mode::Nan);
        assert_eq!(parse_mode(Some(OsStr::new("on")), None), Mode::Nan);
        assert_eq!(parse_mode(Some(OsStr::new("true")), None), Mode::Nan);
        assert_eq!(parse_mode(Some(OsStr::new("yes")), None), Mode::Nan);

        assert_eq!(parse_mode(Some(OsStr::new("firefly")), None), Mode::Firefly);
        assert_eq!(parse_mode(Some(OsStr::new(" \"FireFly\" ")), None), Mode::Firefly);
        assert_eq!(parse_mode(Some(OsStr::new("2")), None), Mode::Firefly);

        // Primary overrides alias; blank primary falls back to alias.
        assert_eq!(parse_mode(None, Some(OsStr::new("firefly"))), Mode::Firefly);
        assert_eq!(parse_mode(Some(OsStr::new("   ")), Some(OsStr::new("nan"))), Mode::Nan);
        assert_eq!(parse_mode(Some(OsStr::new("off")), Some(OsStr::new("firefly"))), Mode::Off);
        assert_eq!(parse_mode(Some(OsStr::new("nan")), Some(OsStr::new("firefly"))), Mode::Nan);

        // Unknown text stays off.
        assert_eq!(parse_mode(Some(OsStr::new("bogus")), None), Mode::Off);
    }

    #[test]
    fn float_format_selection_and_params_clamping() {
        assert_eq!(
            float_view_format(DXGI_FORMAT_R16G16B16A16_FLOAT),
            Some(DXGI_FORMAT_R16G16B16A16_FLOAT)
        );
        assert_eq!(
            float_view_format(DXGI_FORMAT_R16G16B16A16_TYPELESS),
            Some(DXGI_FORMAT_R16G16B16A16_FLOAT)
        );
        assert_eq!(
            float_view_format(DXGI_FORMAT_R11G11B10_FLOAT),
            Some(DXGI_FORMAT_R11G11B10_FLOAT)
        );
        assert_eq!(
            float_view_format(DXGI_FORMAT_R32G32B32A32_FLOAT),
            Some(DXGI_FORMAT_R32G32B32A32_FLOAT)
        );
        assert_eq!(
            float_view_format(DXGI_FORMAT_R32G32B32A32_TYPELESS),
            Some(DXGI_FORMAT_R32G32B32A32_FLOAT)
        );
        assert_eq!(float_view_format(DXGI_FORMAT_R8G8B8A8_UNORM), None);
        assert_eq!(float_view_format(DXGI_FORMAT_R10G10B10A2_UNORM), None);

        let p = build_params([1120, 624], [1920, 1080], 1.0).unwrap();
        assert_eq!(p.width, 1120);
        assert_eq!(p.height, 624);
        assert_eq!(dispatch_groups(p.width, p.height), (70, 78));
        assert_eq!(p.firefly_mult, 8.0);
        assert_eq!(p.firefly_floor, 4.0);

        let p_scaled = build_params([1120, 624], [1120, 624], 0.25).unwrap();
        assert_eq!(p_scaled.firefly_floor, 1.0);

        let p_bad_pre = build_params([1120, 624], [1120, 624], f32::NAN).unwrap();
        assert_eq!(p_bad_pre.firefly_floor, 4.0);

        let p_clamped = build_params([4096, 4096], [1120, 624], 1.0).unwrap();
        assert_eq!((p_clamped.width, p_clamped.height), (1120, 624));

        assert!(build_params([0, 0], [0, 624], 1.0).is_none());
    }

    #[test]
    fn both_sanitize_shaders_compile_for_cs_5_1() {
        use windows::core::s;
        let nan_dxbc = crate::host::compile(SHADER_SOURCE, s!("main_nan"), s!("cs_5_1"))
            .expect("main_nan must compile");
        let ff_dxbc = crate::host::compile(SHADER_SOURCE, s!("main_firefly"), s!("cs_5_1"))
            .expect("main_firefly must compile");
        assert!(nan_dxbc.len() > 64);
        assert!(ff_dxbc.len() > 64);
    }

    fn f32_to_f16(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xFF) as i32;
        let mant = bits & 0x007F_FFFF;
        if exp == 0xFF {
            return if mant == 0 { sign | 0x7C00 } else { sign | 0x7E00 };
        }
        let half_exp = exp - 127 + 15;
        if half_exp >= 31 {
            return sign | 0x7C00;
        }
        if half_exp <= 0 {
            if half_exp < -10 {
                return sign;
            }
            let full_mant = mant | 0x0080_0000;
            let shift = (14 - half_exp) as u32;
            let rounded = (full_mant + (1 << (shift - 1))) >> shift;
            return sign | (rounded as u16);
        }
        let rounded = mant + 0x1000;
        if rounded & 0x0080_0000 != 0 {
            sign | (((half_exp + 1) as u16) << 10)
        } else {
            sign | ((half_exp as u16) << 10) | ((rounded >> 13) as u16)
        }
    }

    fn f16_to_f32(h: u16) -> f32 {
        let sign = u32::from(h & 0x8000) << 16;
        let exp = u32::from((h >> 10) & 0x1F);
        let mant = u32::from(h & 0x03FF);
        let bits = match exp {
            0 if mant == 0 => sign,
            0 => {
                let mut m = mant;
                let mut e: i32 = -14;
                while (m & 0x0400) == 0 {
                    m <<= 1;
                    e -= 1;
                }
                m &= 0x03FF;
                sign | (((e + 127) as u32) << 23) | (m << 13)
            }
            31 => sign | 0x7F80_0000 | (mant << 13),
            _ => sign | ((exp + 112) << 23) | (mant << 13),
        };
        f32::from_bits(bits)
    }

    #[test]
    fn nan_and_firefly_shaders_verified_on_gpu_and_warp() {
        use std::mem::ManuallyDrop;

        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
        };
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::Interface;

        // Run on hardware D3D12 device and WARP (serialized with warp_test_lock).
        let (hardware, software): (ID3D12Device, IDXGIAdapter1) = unsafe {
            let factory: IDXGIFactory4 =
                CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("CreateDXGIFactory2");
            let software: IDXGIAdapter1 = factory.EnumWarpAdapter().expect("EnumWarpAdapter");
            let gpu: IDXGIAdapter1 = factory.EnumAdapters1(0).expect("EnumAdapters1(0)");
            let mut hardware = None;
            D3D12CreateDevice(&gpu, D3D_FEATURE_LEVEL_11_0, &mut hardware)
                .expect("D3D12CreateDevice hardware");
            (hardware.unwrap(), software)
        };
        verify_device(&hardware, "hardware");
        drop(hardware);
        {
            let _warp_lock = crate::warp_test_lock();
            let mut warp = None;
            // SAFETY: `software` adapter is live through device creation.
            unsafe {
                D3D12CreateDevice(&software, D3D_FEATURE_LEVEL_11_0, &mut warp)
                    .expect("D3D12CreateDevice WARP");
            }
            let warp = warp.unwrap();
            verify_device(&warp, "WARP");
            drop(warp);
        }

        fn verify_device(device: &ID3D12Device, label: &str) {
            // Active render subrect (24x16) inside a larger 32x24 texture, with NaNs outside
            // the subrect to prove edge clamping never pulls in out-of-subrect garbage.
            const TEX_W: u32 = 32;
            const TEX_H: u32 = 24;
            const REN_W: u32 = 24;
            const REN_H: u32 = 16;

            let pass = Pass::new(device).expect("Pass::new");
            let pso_nan = pass.make(device, Mode::Nan).expect("main_nan PSO");
            let pso_ff = pass.make(device, Mode::Firefly).expect("main_firefly PSO");

            let encode = |rgba: [f32; 4]| rgba.map(f32_to_f16);
            // Fill entire 32x24 texture with qNaN first (outside render subrect remains qNaN).
            let mut pixels = vec![[0x7E00u16; 4]; (TEX_W * TEX_H) as usize];
            let idx = |x: u32, y: u32| (y * TEX_W + x) as usize;

            // Fill active 24x16 render subrect with varied finite values (uniform 1.0 base).
            for y in 0..REN_H {
                for x in 0..REN_W {
                    pixels[idx(x, y)] = encode([1.0, 1.0, 1.0, 1.0]);
                }
            }

            // Finite corner cases inside active subrect (must be BIT-EXACT in nan mode):
            let finite_cases: &[(u32, u32, [u16; 4])] = &[
                (0, 0, encode([0.25, 0.5, 0.75, 1.0])),            // top-left corner
                (REN_W - 1, REN_H - 1, encode([0.5, 0.25, 0.125, 0.5])), // bottom-right subrect edge (adjacent to out-of-subrect NaNs!)
                (2, 2, [0x0000, 0x8000, 0x0001, 0x3C00]),          // +0.0, -0.0, smallest fp16 subnormal, 1.0
                (4, 2, encode([-0.25, 12.5, 65_504.0, -1.0])),     // negative finite, HDR, FP16 max, negative alpha
                (6, 2, [0x03FF, 0x0400, 0x7BFF, 0xFBFF]),          // max subnormal, min normal, +65504, -65504
            ];
            for &(x, y, val) in finite_cases {
                pixels[idx(x, y)] = val;
            }

            // Non-finite test pixels surrounded by [2.0, 4.0, 6.0, 0.5]:
            for y in 5..=9 {
                for x in 1..=9 {
                    pixels[idx(x, y)] = encode([2.0, 4.0, 6.0, 0.5]);
                }
            }
            // Single-channel NaN (R=qNaN, G/B/A finite): only R should be replaced with 2.0.
            pixels[idx(3, 7)] = [0x7E00, f32_to_f16(1.5), f32_to_f16(3.5), f32_to_f16(0.75)];
            // All-non-finite pixel (+Inf, -Inf, -qNaN, qNaN): replaced by [2.0, 4.0, 6.0, 0.5].
            pixels[idx(7, 7)] = [0x7C00, 0xFC00, 0xFE00, 0x7E00];

            // 3x3 all-NaN island centered at (14, 7): no finite neighbour -> must fall back to 0.0.
            for y in 6..=8 {
                for x in 13..=15 {
                    pixels[idx(x, y)] = [0x7E00, 0x7C00, 0xFC00, 0x7E00];
                }
            }

            // Firefly test area (base 1.0):
            // 1. Isolated single-pixel firefly at (18, 4): (500, 200, 100) surrounded by 1.0.
            //    nbr_max = 1.0, limit = max(8.0 * 1.0, 4.0) = 8.0 -> scales to (8.0, 3.2, 1.6).
            pixels[idx(18, 4)] = encode([500.0, 200.0, 100.0, 1.0]);
            // 2. Legitimate 2-pixel bright light at (18, 11) and (19, 11): (50, 40, 30).
            //    Each sees nbr_max = 50.0, limit = 400.0 -> completely untouched!
            pixels[idx(18, 11)] = encode([50.0, 40.0, 30.0, 1.0]);
            pixels[idx(19, 11)] = encode([50.0, 40.0, 30.0, 1.0]);
            // 3. Isolated negative finite RGB pixel at (10, 12): (-2.0, 0.5, -0.25).
            //    nan mode preserves bit-exact; firefly mode clamps negatives to 0.0 -> (0.0, 0.5, 0.0).
            pixels[idx(10, 12)] = encode([-2.0, 0.5, -0.25, 1.0]);
            // 4. Isolated single-pixel firefly on subrect borders: (0, 12) and (REN_W - 1, 4).
            //    Must not fold onto itself via OOB clamping; nbr_max = 1.0 -> (8.0, 3.2, 1.6).
            pixels[idx(0, 12)] = encode([500.0, 200.0, 100.0, 1.0]);
            pixels[idx(REN_W - 1, 4)] = encode([500.0, 200.0, 100.0, 1.0]);

            // SAFETY: self-contained D3D12 upload -> dispatch -> readback -> fence wait.
            unsafe {
                let tex_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(TEX_W),
                    Height: TEX_H,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                    Flags: D3D12_RESOURCE_FLAG_NONE,
                    ..Default::default()
                };
                let out_desc = D3D12_RESOURCE_DESC {
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    ..tex_desc
                };
                let default_heap =
                    D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                let upload_heap =
                    D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
                let readback_heap =
                    D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };

                let mut src_tex: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &default_heap,
                        D3D12_HEAP_FLAG_NONE,
                        &tex_desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut src_tex,
                    )
                    .expect("create src_tex");
                let src_tex = src_tex.unwrap();

                let mut dst_tex: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &default_heap,
                        D3D12_HEAP_FLAG_NONE,
                        &out_desc,
                        REST_STATE,
                        None,
                        &mut dst_tex,
                    )
                    .expect("create dst_tex");
                let dst_tex = dst_tex.unwrap();

                let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                let mut rows = 0u32;
                let mut row_bytes = 0u64;
                let mut total_bytes = 0u64;
                device.GetCopyableFootprints(
                    &tex_desc,
                    0,
                    1,
                    0,
                    Some(&mut footprint),
                    Some(&mut rows),
                    Some(&mut row_bytes),
                    Some(&mut total_bytes),
                );
                let buf_desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: total_bytes,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: D3D12_RESOURCE_FLAG_NONE,
                    ..Default::default()
                };
                let make_buf = |heap: &D3D12_HEAP_PROPERTIES, state| {
                    let mut buf: Option<ID3D12Resource> = None;
                    device
                        .CreateCommittedResource(
                            heap,
                            D3D12_HEAP_FLAG_NONE,
                            &buf_desc,
                            state,
                            None,
                            &mut buf,
                        )
                        .expect("create buffer");
                    buf.unwrap()
                };
                let upload_buf = make_buf(&upload_heap, D3D12_RESOURCE_STATE_GENERIC_READ);
                let rb_nan = make_buf(&readback_heap, D3D12_RESOURCE_STATE_COPY_DEST);
                let rb_ff = make_buf(&readback_heap, D3D12_RESOURCE_STATE_COPY_DEST);

                let row_pitch = footprint.Footprint.RowPitch as usize;
                let mut upload_ptr = std::ptr::null_mut();
                upload_buf.Map(0, None, Some(&mut upload_ptr)).expect("map upload");
                for y in 0..TEX_H as usize {
                    let dst = upload_ptr
                        .cast::<u8>()
                        .add(footprint.Offset as usize + y * row_pitch)
                        .cast::<[u16; 4]>();
                    std::ptr::copy_nonoverlapping(
                        pixels.as_ptr().add(y * TEX_W as usize),
                        dst,
                        TEX_W as usize,
                    );
                }
                upload_buf.Unmap(0, None);

                let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: pass.cpu + (at * pass.step) as usize,
                };
                device.CreateShaderResourceView(
                    &src_tex,
                    Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV {
                                MostDetailedMip: 0,
                                MipLevels: 1,
                                ..Default::default()
                            },
                        },
                    }),
                    cpu(0),
                );
                device.CreateUnorderedAccessView(
                    &dst_tex,
                    None::<&ID3D12Resource>,
                    Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
                        },
                    }),
                    cpu(1),
                );

                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .expect("CreateCommandQueue");
                let allocator: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .expect("CreateCommandAllocator");
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pso_nan)
                    .expect("CreateCommandList");
                let fence: ID3D12Fence =
                    device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");

                let upload_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(upload_buf.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                };
                let tex_loc = |res: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(res.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let rb_loc = |res: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(res.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                };
                let src_loc = tex_loc(&src_tex);
                let dst_loc = tex_loc(&dst_tex);
                let rb_nan_loc = rb_loc(&rb_nan);
                let rb_ff_loc = rb_loc(&rb_ff);

                let params = build_params([REN_W, REN_H], [TEX_W, TEX_H], 1.0).unwrap();
                let (gx, gy) = dispatch_groups(params.width, params.height);

                // Upload input texture.
                list.CopyTextureRegion(&src_loc, 0, 0, 0, &upload_loc, None);
                list.ResourceBarrier(&[crate::host::transition(
                    &src_tex,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    REST_STATE,
                )]);

                // Pass 1: main_nan
                list.ResourceBarrier(&[crate::host::transition(
                    &dst_tex,
                    REST_STATE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pso_nan);
                list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const params).cast(), 0);
                list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu });
                list.Dispatch(gx, gy, 1);
                list.ResourceBarrier(&[crate::host::transition(
                    &dst_tex,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyTextureRegion(&rb_nan_loc, 0, 0, 0, &dst_loc, None);

                // Pass 2: main_firefly
                list.ResourceBarrier(&[crate::host::transition(
                    &dst_tex,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                list.SetPipelineState(&pso_ff);
                list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const params).cast(), 0);
                list.Dispatch(gx, gy, 1);
                list.ResourceBarrier(&[crate::host::transition(
                    &dst_tex,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyTextureRegion(&rb_ff_loc, 0, 0, 0, &dst_loc, None);

                list.Close().expect("Close");
                drop(ManuallyDrop::into_inner(upload_loc.pResource));
                drop(ManuallyDrop::into_inner(src_loc.pResource));
                drop(ManuallyDrop::into_inner(dst_loc.pResource));
                drop(ManuallyDrop::into_inner(rb_nan_loc.pResource));
                drop(ManuallyDrop::into_inner(rb_ff_loc.pResource));

                queue.ExecuteCommandLists(&[Some(list.cast().expect("ID3D12CommandList"))]);
                queue.Signal(&fence, 1).expect("Signal");
                let event = CreateEventW(None, false, false, None).expect("CreateEventW");
                fence.SetEventOnCompletion(1, event).expect("SetEventOnCompletion");
                let wait = WaitForSingleObject(event, 10_000);
                CloseHandle(event).expect("CloseHandle");
                assert_eq!(wait, WAIT_OBJECT_0, "{label}: fence wait timed out");
                device.GetDeviceRemovedReason().expect("device not removed");

                let read_bits = |buf: &ID3D12Resource| -> Vec<[u16; 4]> {
                    let mut ptr = std::ptr::null_mut();
                    buf.Map(
                        0,
                        Some(&D3D12_RANGE { Begin: 0, End: total_bytes as usize }),
                        Some(&mut ptr),
                    )
                    .expect("map readback");
                    let mut out = Vec::with_capacity((TEX_W * TEX_H) as usize);
                    for y in 0..TEX_H as usize {
                        let row = ptr
                            .cast::<u8>()
                            .add(footprint.Offset as usize + y * row_pitch)
                            .cast::<[u16; 4]>();
                        for x in 0..TEX_W as usize {
                            out.push(row.add(x).read_unaligned());
                        }
                    }
                    buf.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
                    out
                };

                let out_nan = read_bits(&rb_nan);
                let out_ff = read_bits(&rb_ff);

                // 1. Every pixel inside the active render subrect must be finite in BOTH modes.
                for (mode_name, out) in [("nan", &out_nan), ("firefly", &out_ff)] {
                    for y in 0..REN_H {
                        for x in 0..REN_W {
                            let f = out[idx(x, y)].map(f16_to_f32);
                            assert!(
                                f.iter().all(|v| v.is_finite()),
                                "{label} {mode_name} pixel ({x},{y}) non-finite: {f:?}"
                            );
                        }
                    }
                }

                // 2. nan mode MUST be bit-exact on EVERY finite pixel in the active render subrect!
                for y in 0..REN_H {
                    for x in 0..REN_W {
                        let raw_in = pixels[idx(x, y)];
                        let all_finite = raw_in.iter().all(|&h| (h & 0x7C00) != 0x7C00);
                        if all_finite {
                            assert_eq!(
                                out_nan[idx(x, y)],
                                raw_in,
                                "{label} nan mode modified finite pixel ({x},{y}): in={raw_in:#06x?}, out={:#06x?}",
                                out_nan[idx(x, y)]
                            );
                        }
                    }
                }

                // 3. nan mode non-finite replacements:
                let single_nan = out_nan[idx(3, 7)].map(f16_to_f32);
                assert!(
                    (single_nan[0] - 2.0).abs() < 1e-2
                        && single_nan[1] == 1.5
                        && single_nan[2] == 3.5
                        && single_nan[3] == 0.75,
                    "{label} nan single-channel replacement mismatch: {single_nan:?}"
                );
                let all_bad = out_nan[idx(7, 7)].map(f16_to_f32);
                assert!(
                    (all_bad[0] - 2.0).abs() < 1e-2
                        && (all_bad[1] - 4.0).abs() < 1e-2
                        && (all_bad[2] - 6.0).abs() < 1e-2
                        && (all_bad[3] - 0.5).abs() < 1e-2,
                    "{label} nan all-bad replacement mismatch: {all_bad:?}"
                );
                let island = out_nan[idx(14, 7)].map(f16_to_f32);
                assert_eq!(island, [0.0, 0.0, 0.0, 0.0], "{label} all-NaN island must fall back to 0");

                // 4. firefly mode checks:
                // 4a. Isolated firefly (500, 200, 100) clamped to peak 8.0 preserving 5:2:1 hue -> (8.0, 3.2, 1.6).
                let ff_px = out_ff[idx(18, 4)].map(f16_to_f32);
                assert!(
                    (ff_px[0] - 8.0).abs() < 0.05
                        && (ff_px[1] - 3.2).abs() < 0.05
                        && (ff_px[2] - 1.6).abs() < 0.05,
                    "{label} firefly clamp mismatch: {ff_px:?}"
                );
                // 4b. Legitimate 2-pixel bright light (50, 40, 30) untouched.
                assert_eq!(
                    out_ff[idx(18, 11)],
                    pixels[idx(18, 11)],
                    "{label} firefly mode altered 2-pixel bright light (18,11)"
                );
                assert_eq!(
                    out_ff[idx(19, 11)],
                    pixels[idx(19, 11)],
                    "{label} firefly mode altered 2-pixel bright light (19,11)"
                );
                // 4c. Negative finite RGB clamped to 0.0 in firefly mode.
                let neg_px = out_ff[idx(10, 12)].map(f16_to_f32);
                assert_eq!(neg_px, [0.0, 0.5, 0.0, 1.0], "{label} firefly negative clamp mismatch");
                // 4d. All-NaN island center RGB falls back to 0.0 (alpha 1.0).
                let ff_island = out_ff[idx(14, 7)].map(f16_to_f32);
                assert_eq!(ff_island, [0.0, 0.0, 0.0, 1.0], "{label} firefly all-NaN island mismatch");
                // 4e. Subrect edge (REN_W-1, REN_H-1) adjacent to out-of-subrect NaNs stays exact.
                assert_eq!(
                    out_ff[idx(REN_W - 1, REN_H - 1)],
                    pixels[idx(REN_W - 1, REN_H - 1)],
                    "{label} firefly subrect edge polluted by out-of-subrect NaN"
                );
                // 4f. Border-pixel fireflies at (0, 12) and (REN_W-1, 4) clamp to (8.0, 3.2, 1.6).
                for (bx, by) in [(0, 12), (REN_W - 1, 4)] {
                    let b_px = out_ff[idx(bx, by)].map(f16_to_f32);
                    assert!(
                        (b_px[0] - 8.0).abs() < 0.05
                            && (b_px[1] - 3.2).abs() < 0.05
                            && (b_px[2] - 1.6).abs() < 0.05,
                        "{label} border firefly ({bx},{by}) clamp mismatch: {b_px:?}"
                    );
                }
            }

            // Also verify DXGI_FORMAT_R11G11B10_FLOAT (3-channel HDR format) with nan mode
            // when the device supports typed UAV stores for it.
            if usable(device, DXGI_FORMAT_R11G11B10_FLOAT) {
                const W: u32 = 16;
                const H: u32 = 8;
                let pack = |r11: u32, g11: u32, b10: u32| {
                    (r11 & 0x7FF) | ((g11 & 0x7FF) << 11) | ((b10 & 0x3FF) << 22)
                };
                // 2.0 (11b: exp=16 -> 0x400), 4.0 (11b: exp=17 -> 0x440), 0.5 (10b: exp=14 -> 0x1C0)
                let clean = pack(0x400, 0x440, 0x1C0);
                // R=qNaN (0x7E0), G=+Inf (0x7C0), B=qNaN (0x3F0)
                let bad_px = pack(0x7E0, 0x7C0, 0x3F0);
                // Finite varied pixel: subnormal R (0x001), 1.0 G (0x3C0), max finite B (0x3DF)
                let varied = pack(0x001, 0x3C0, 0x3DF);
                let mut px = vec![clean; (W * H) as usize];
                px[(4 * W + 4) as usize] = bad_px;
                px[(2 * W + 2) as usize] = varied;

                // SAFETY: self-contained R11G11B10F upload -> dispatch -> readback.
                unsafe {
                    let desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(W),
                        Height: H,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_R11G11B10_FLOAT,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                        Flags: D3D12_RESOURCE_FLAG_NONE,
                        ..Default::default()
                    };
                    let uav_desc = D3D12_RESOURCE_DESC {
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        ..desc
                    };
                    let def_heap = D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    };
                    let up_heap = D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_UPLOAD,
                        ..Default::default()
                    };
                    let rb_heap = D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_READBACK,
                        ..Default::default()
                    };
                    let mut src: Option<ID3D12Resource> = None;
                    device
                        .CreateCommittedResource(
                            &def_heap,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut src,
                        )
                        .expect("create r11g11b10 src");
                    let src = src.unwrap();
                    let mut dst: Option<ID3D12Resource> = None;
                    device
                        .CreateCommittedResource(
                            &def_heap,
                            D3D12_HEAP_FLAG_NONE,
                            &uav_desc,
                            REST_STATE,
                            None,
                            &mut dst,
                        )
                        .expect("create r11g11b10 dst");
                    let dst = dst.unwrap();

                    let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                    let mut total = 0u64;
                    device.GetCopyableFootprints(
                        &desc,
                        0,
                        1,
                        0,
                        Some(&mut fp),
                        None,
                        None,
                        Some(&mut total),
                    );
                    let bdesc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: total,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        Flags: D3D12_RESOURCE_FLAG_NONE,
                        ..Default::default()
                    };
                    let mut up: Option<ID3D12Resource> = None;
                    device
                        .CreateCommittedResource(
                            &up_heap,
                            D3D12_HEAP_FLAG_NONE,
                            &bdesc,
                            D3D12_RESOURCE_STATE_GENERIC_READ,
                            None,
                            &mut up,
                        )
                        .expect("r11 upload");
                    let up = up.unwrap();
                    let mut rb: Option<ID3D12Resource> = None;
                    device
                        .CreateCommittedResource(
                            &rb_heap,
                            D3D12_HEAP_FLAG_NONE,
                            &bdesc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut rb,
                        )
                        .expect("r11 readback");
                    let rb = rb.unwrap();

                    let pitch = fp.Footprint.RowPitch as usize;
                    let mut ptr = std::ptr::null_mut();
                    up.Map(0, None, Some(&mut ptr)).expect("map r11 upload");
                    for y in 0..H as usize {
                        let row = ptr
                            .cast::<u8>()
                            .add(fp.Offset as usize + y * pitch)
                            .cast::<u32>();
                        std::ptr::copy_nonoverlapping(
                            px.as_ptr().add(y * W as usize),
                            row,
                            W as usize,
                        );
                    }
                    up.Unmap(0, None);

                    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: pass.cpu + (at * pass.step) as usize,
                    };
                    device.CreateShaderResourceView(
                        &src,
                        Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: DXGI_FORMAT_R11G11B10_FLOAT,
                            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Texture2D: D3D12_TEX2D_SRV {
                                    MostDetailedMip: 0,
                                    MipLevels: 1,
                                    ..Default::default()
                                },
                            },
                        }),
                        cpu(2),
                    );
                    device.CreateUnorderedAccessView(
                        &dst,
                        None::<&ID3D12Resource>,
                        Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: DXGI_FORMAT_R11G11B10_FLOAT,
                            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
                            },
                        }),
                        cpu(3),
                    );

                    let queue: ID3D12CommandQueue = device
                        .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                            ..Default::default()
                        })
                        .expect("r11 queue");
                    let alloc: ID3D12CommandAllocator = device
                        .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                        .expect("r11 alloc");
                    let list: ID3D12GraphicsCommandList = device
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso_nan)
                        .expect("r11 list");
                    let fence: ID3D12Fence =
                        device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("r11 fence");

                    let up_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: ManuallyDrop::new(Some(up.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
                    };
                    let rb_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: ManuallyDrop::new(Some(rb.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
                    };
                    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: ManuallyDrop::new(Some(src.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: ManuallyDrop::new(Some(dst.clone())),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    let p = build_params([W, H], [W, H], 1.0).unwrap();

                    list.CopyTextureRegion(&src_loc, 0, 0, 0, &up_loc, None);
                    list.ResourceBarrier(&[
                        crate::host::transition(&src, D3D12_RESOURCE_STATE_COPY_DEST, REST_STATE),
                        crate::host::transition(
                            &dst,
                            REST_STATE,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        ),
                    ]);
                    list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
                    list.SetComputeRootSignature(&pass.root);
                    list.SetPipelineState(&pso_nan);
                    list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const p).cast(), 0);
                    list.SetComputeRootDescriptorTable(
                        1,
                        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(2 * pass.step) },
                    );
                    list.Dispatch(1, 1, 1);
                    list.ResourceBarrier(&[crate::host::transition(
                        &dst,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    list.CopyTextureRegion(&rb_loc, 0, 0, 0, &dst_loc, None);
                    list.Close().expect("r11 close");

                    drop(ManuallyDrop::into_inner(up_loc.pResource));
                    drop(ManuallyDrop::into_inner(rb_loc.pResource));
                    drop(ManuallyDrop::into_inner(src_loc.pResource));
                    drop(ManuallyDrop::into_inner(dst_loc.pResource));

                    queue.ExecuteCommandLists(&[Some(list.cast().expect("ID3D12CommandList"))]);
                    queue.Signal(&fence, 1).expect("r11 signal");
                    let ev = CreateEventW(None, false, false, None).expect("r11 event");
                    fence.SetEventOnCompletion(1, ev).expect("r11 wait event");
                    assert_eq!(WaitForSingleObject(ev, 10_000), WAIT_OBJECT_0);
                    CloseHandle(ev).expect("r11 close handle");
                    device.GetDeviceRemovedReason().expect("r11 device alive");

                    let mut rptr = std::ptr::null_mut();
                    rb.Map(0, Some(&D3D12_RANGE { Begin: 0, End: total as usize }), Some(&mut rptr))
                        .expect("map r11 rb");
                    for y in 0..H as usize {
                        let row = rptr
                            .cast::<u8>()
                            .add(fp.Offset as usize + y * pitch)
                            .cast::<u32>();
                        for x in 0..W as usize {
                            let got = row.add(x).read_unaligned();
                            let expected = if x == 4 && y == 4 { clean } else { px[y * W as usize + x] };
                            assert_eq!(
                                got, expected,
                                "{label} R11G11B10F nan mode mismatch at ({x},{y}): got={got:#010x} expected={expected:#010x}"
                            );
                        }
                    }
                    rb.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
                }
            }
        }
    }
}
