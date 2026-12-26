//! The display planes of a present, drawn into the window's back buffer.
//!
//! The title hands the display one or two planes with each present
//! (`frame_end`): its back buffer, and, where its video settings ask for a
//! user interface of its own size (its Series S preset does), a second
//! back buffer that its HUD phase draws the whole interface into: start
//! screen, menus, map, HUD (`pass_rphase_hud_postfx_q`; with one plane it
//! draws the interface into a target of its own and lays that over its
//! back buffer itself). Each plane covers the whole screen (the placement
//! it passes is the constant 0, 0, 1, 1) whatever its size, and the
//! console's display lays them over each other.
//!
//! Here the window's back buffer is the screen: every plane is drawn over
//! all of it, stretched if it is of another size, the base plane as it is
//! and each other one, in the order the title gives them, blended over what
//! is there by its alpha. The blend takes the plane's colours as already
//! weighted by its alpha (one, one minus alpha): that is what blending
//! interface elements into a cleared target leaves in it.
//!
//! The base is the first plane, except under an HDR output mode with two
//! planes: there `frame_end` gives the interface first (sRGB, 8 bits) and
//! the scene second (HDR10 colour space, 10 bits), and the scene is the
//! base, the interface blended over it (`queue::base_plane`).
//!
//! Not read in the title: the blend its own one-plane path uses for the
//! same picture.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SOURCE: &str = r#"
Texture2D<float4> plane : register(t0);
SamplerState stretch : register(s0);
cbuffer Params : register(b0) {
    float exposure_mul;
    float paper_white_nits;
    uint flags;
    float bar_u_scale;
    float bar_v_scale;
    float fade;
};
struct Corner {
    float4 at : SV_Position;
    float2 uv : TEXCOORD0;
};
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}
float3 pq_to_linear(float3 pq) {
    float3 p = pow(max(pq, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
}
float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}
// "faded": the title's fade over the plane (fade_alpha). What lies under it is
// asked for a bar, not the fade itself, which makes everything near black at its
// end; a step of 1 in 255 more or less is rounding.
float bar_edge_alpha(float2 first_uv, float2 second_uv, float faded) {
    float4 e0 = plane.SampleLevel(stretch, first_uv, 0);
    float4 e1 = plane.SampleLevel(stretch, second_uv, 0);
    float a = min(e0.a, e1.a);
    float m = max(max(e0.r, max(e0.g, e0.b)), max(e1.r, max(e1.g, e1.b)));
    float left = 1.0 - faded;
    float rounding = faded > 0.0 ? 1.0 / 255.0 : 0.0;
    return (a >= faded + 0.90 * left - rounding && m <= 0.03 * left + rounding) ? a : -1.0;
}
// How dark the title's fade makes the picture beside the interface: one value
// for the whole picture. The title draws a fade as one even black rectangle over
// all of the interface, so no place in the plane is covered less than by the
// fade: it is the least of fifteen of them. Where the interface covers all of
// these too that says too much, and the most the title's own fader said lately
// holds ("fade", 0 when no fade to black runs).
float fade_alpha() {
    float a = fade;
    if (a > 0.0) {
        [unroll] for (uint i = 0; i < 15; i++) {
            float2 at = float2(float(i % 5) / 4.0, float(i / 5) / 2.0);
            a = min(a, plane.SampleLevel(stretch, at, 0).a);
        }
    }
    return a;
}
float4 texel(Corner c) : SV_Target {
    // bar_u_scale != 0: a 16:9 interface plane over a wider native output
    // (21:9, 32:9), drawn over the whole width with its 16:9 area in the
    // middle: past it only the rows that are opaque black at both of the
    // plane's left and right edges (a cinematic's bars) go on, so the bars
    // span the output (issue #1266). A fade to black covers all of the added
    // part alike, whatever lies at the plane's edges (fade_alpha).
    // bar_v_scale != 0: over a taller native output (16:10, 4:3), the whole
    // 16:9 plane fits the full width centred vertically so no HUD edges are
    // cropped: above and below it only the columns that are opaque black at
    // both of the plane's top and bottom edges go on, so letterbox bars reach
    // the output edges. In both directions an edge that is black on one side
    // only is discarded, so a dark HUD element at one edge cannot paint a
    // streak across the strip.
    float2 uv = c.uv;
    if (bar_u_scale != 0.0) {
        uv.x = (uv.x - 0.5) * bar_u_scale + 0.5;
    }
    if (bar_v_scale != 0.0) {
        uv.y = (uv.y - 0.5) * bar_v_scale + 0.5;
    }
    float4 col = plane.Sample(stretch, saturate(uv));
    if (uv.x < 0.0 || uv.x > 1.0) {
        float faded = fade_alpha();
        float bar = bar_edge_alpha(float2(0.0, saturate(uv.y)), float2(1.0, saturate(uv.y)), faded);
        float a = max(faded, bar);
        if (a <= 0.0) {
            discard;
        }
        col = float4(0.0, 0.0, 0.0, a);
    }
    if (uv.y < 0.0 || uv.y > 1.0) {
        float faded = fade_alpha();
        float bar = bar_edge_alpha(float2(saturate(uv.x), 0.0), float2(saturate(uv.x), 1.0), faded);
        float a = max(faded, bar);
        if (a <= 0.0) {
            discard;
        }
        col = float4(0.0, 0.0, 0.0, a);
    }
    // flags & 4: an empty texel of a blended plane leaves the target as it is
    // (0 + 1 * target), so it is not blended (XIAOHU_FG_INTERFACE_ONCE,
    // XIAOHU_EMPTY_INTERFACE).
    if ((flags & 4u) != 0u && !any(col)) {
        discard;
    }
    // flags & 2: SDR UI plane over HDR10 PQ back buffer
    if ((flags & 2u) != 0u) {
        // The UI stores premultiplied RGB. Convert the straight colour,
        // then weight it in PQ for the ONE / INV_SRC_ALPHA blend.
        float3 straight = saturate(col.rgb / max(col.a, 1e-6));
        float3 lin709 = pow(straight, 2.2);
        float3 lin2020 = float3(
            0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
            0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
            0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
        );
        col.rgb = linear_to_pq(lin2020 * paper_white_nits) * col.a;
        return col;
    }
    if (exposure_mul != 1.0) {
        if ((flags & 1u) != 0u) {
            col.rgb = linear_to_pq(pq_to_linear(col.rgb) * exposure_mul);
        } else {
            float3 lin = pow(max(col.rgb, 0.0), 2.2) * exposure_mul;
            col.rgb = pow(saturate(lin), 1.0 / 2.2);
        }
    }
    return col;
}
"#;

/// Live exposure offset in EV (`XIAOHU_EXPOSURE`, -2.0 to +2.0, 0.0 = off), stored as f32 bits.
static EXPOSURE_EV: AtomicU32 = AtomicU32::new(0);

/// Sets the live exposure offset in EV (clamped to `-2.0..=2.0`, 0.0 = off).
pub fn ask_exposure(ev: f64) {
    let clamped = if ev.is_finite() { (ev as f32).clamp(-2.0, 2.0) } else { 0.0 };
    EXPOSURE_EV.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Current exposure offset in EV.
pub fn exposure_ev() -> f32 {
    f32::from_bits(EXPOSURE_EV.load(Ordering::Relaxed))
}

/// Whether a non-zero exposure offset is currently active.
pub(crate) fn exposure_active() -> bool {
    exposure_ev().abs() > 1e-4
}

/// Status string for the F10 settings menu.
pub fn exposure_status() -> String {
    let ev = exposure_ev();
    if ev.abs() <= 1e-4 {
        String::new()
    } else {
        let sign_ev = format!("{ev:+.2}");
        let mul = format!("{:.2}", ev.exp2());
        xiaohu_core::i18n::format("status.exposure_active", &[&sign_ev, &mul])
    }
}

/// Views of planes, in a heap of ours used as a ring: a view lasts until
/// its list has run, and a present records one for each plane it draws.
const VIEWS: u32 = 64;

/// Number of 32-bit root constants in `cbuffer Params` (exposure, paper white, flags, u/v scales,
/// the title's fade).
const ROOT_CONSTANTS: usize = 6;

/// Frames to wait before retrying a failed plane pass or PSO creation (~1 s at
/// 60 fps) so a passing OOM does not leave the screen or HUD permanently blank.
const RETRY_FRAMES: u64 = 60;

enum PipelineSlot<P = ID3D12PipelineState> {
    Ready(P),
    RetryAt(u64),
}

/// What the planes are drawn with: the heap of their views, the root
/// signature, and a pipeline for each back buffer format, blending or not.
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    made: Mutex<Vec<(i32, bool, PipelineSlot)>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Pass> = OnceLock::new();
    static PASS_INIT: Mutex<()> = Mutex::new(());
    static PASS_RETRY_AT: AtomicU64 = AtomicU64::new(0);
    cached_try_init_backoff(&PASS, &PASS_INIT, &PASS_RETRY_AT, crate::frame::current(), RETRY_FRAMES, || {
        Pass::new(device)
    })
    .map_err(|(e, first)| {
        if first
            && let Some(e) = e
        {
            tracing::warn!(
                error = %e,
                retry_frames = RETRY_FRAMES,
                "present planes: nothing to draw them with; retrying after cooldown"
            );
        }
    })
    .ok()
}

/// Like [`cached_try_init`], with a frame-based retry cooldown after failure so
/// a passing OOM does not permanently disable present-plane rendering or spin
/// every frame. Returns `Err((err, first_in_outage))` on an attempted failure.
fn cached_try_init_backoff<'a, T, E>(
    cache: &'a OnceLock<T>,
    init_lock: &Mutex<()>,
    retry_at: &AtomicU64,
    frame: u64,
    retry_frames: u64,
    init: impl FnOnce() -> Result<T, E>,
) -> Result<&'a T, (Option<E>, bool)> {
    if let Some(value) = cache.get() {
        return Ok(value);
    }
    let until = retry_at.load(Ordering::Relaxed);
    if until != 0 && frame < until {
        return Err((None, false));
    }
    let _guard = init_lock.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(value) = cache.get() {
        return Ok(value);
    }
    let until = retry_at.load(Ordering::Relaxed);
    if until != 0 && frame < until {
        return Err((None, false));
    }
    match init() {
        Ok(value) => {
            retry_at.store(0, Ordering::Relaxed);
            let _ = cache.set(value);
            Ok(cache.get().expect("successful initializer sets the cache"))
        }
        Err(err) => {
            let first = retry_at.swap(frame.saturating_add(retry_frames).max(1), Ordering::Relaxed) == 0;
            Err((Some(err), first))
        }
    }
}

/// Looks up or builds a plane pipeline for `key`, cooling down for
/// `retry_frames` after a failure instead of permanently caching `None`.
fn pipeline_or_make<P: Clone, E>(
    slots: &mut Vec<(i32, bool, PipelineSlot<P>)>,
    key: (i32, bool),
    frame: u64,
    retry_frames: u64,
    make: impl FnOnce() -> Result<P, E>,
) -> (Option<P>, Option<(E, bool)>) {
    if let Some((_, _, slot)) = slots.iter().find(|m| (m.0, m.1) == key) {
        match slot {
            PipelineSlot::Ready(p) => return (Some(p.clone()), None),
            PipelineSlot::RetryAt(until) if frame < *until => return (None, None),
            PipelineSlot::RetryAt(_) => {}
        }
    }
    match make() {
        Ok(pipeline) => {
            if let Some(entry) = slots.iter_mut().find(|m| (m.0, m.1) == key) {
                entry.2 = PipelineSlot::Ready(pipeline.clone());
            } else {
                slots.push((key.0, key.1, PipelineSlot::Ready(pipeline.clone())));
            }
            (Some(pipeline), None)
        }
        Err(err) => {
            let next = frame.saturating_add(retry_frames).max(1);
            let first = if let Some(entry) = slots.iter_mut().find(|m| (m.0, m.1) == key) {
                let was_ready = matches!(entry.2, PipelineSlot::Ready(_));
                entry.2 = PipelineSlot::RetryAt(next);
                was_ready
            } else {
                slots.push((key.0, key.1, PipelineSlot::RetryAt(next)));
                true
            };
            (None, Some((err, first)))
        }
    }
}

/// Return the cached value, retrying initialization after an error.
fn cached_try_init<'a, T, E>(
    cache: &'a OnceLock<T>,
    init_lock: &Mutex<()>,
    init: impl FnOnce() -> Result<T, E>,
) -> Result<&'a T, E> {
    if let Some(value) = cache.get() {
        return Ok(value);
    }
    let _guard = init_lock.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(value) = cache.get() {
        return Ok(value);
    }
    let value = init()?;
    let _ = cache.set(value);
    Ok(cache.get().expect("successful initializer sets the cache"))
}

/// The bytecode does not depend on the target format or blend state. Compile
/// each entry point once and borrow the same bytes for every plane PSO.
fn shader_bytecode() -> windows::core::Result<&'static (Vec<u8>, Vec<u8>)> {
    static BYTECODE: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();
    static BYTECODE_INIT: Mutex<()> = Mutex::new(());

    cached_try_init(&BYTECODE, &BYTECODE_INIT, || {
        let vertex = crate::host::compile(
            SOURCE,
            windows::core::s!("corner"),
            windows::core::s!("vs_5_1"),
        )
        .map_err(|error| error.code())?;
        let pixel = crate::host::compile(
            SOURCE,
            windows::core::s!("texel"),
            windows::core::s!("ps_5_1"),
        )
        .map_err(|error| error.code())?;
        Ok((vertex, pixel))
    })
    .map_err(|code| windows::core::Error::new(code, "plane shader bytecode compilation failed"))
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: ROOT_CONSTANTS as u32,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameter, range and
        // sampler; the blob's bytes are used before it is dropped; plain
        // heap creation and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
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
                made: Mutex::default(),
            })
        }
    }

    /// The pipeline that draws into a target of `format`, blending over it
    /// (`blend`) or not. A transient creation error cools down briefly instead
    /// of permanently caching `None`.
    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        let (pipeline, err) = pipeline_or_make(
            &mut made,
            (format.0, blend),
            crate::frame::current(),
            RETRY_FRAMES,
            || self.make(device, format, blend),
        );
        if let Some((e, first)) = err
            && first
        {
            tracing::warn!(
                error = %e,
                format = format.0,
                blend,
                retry_frames = RETRY_FRAMES,
                "present planes: no pipeline to draw one; retrying after cooldown"
            );
        }
        pipeline
    }

    fn make(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool) -> windows::core::Result<ID3D12PipelineState> {
        let (vs, ps) = shader_bytecode()?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blending = D3D12_BLEND_DESC::default();
        blending.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: blend.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        // SAFETY: the description points at live data through the call.
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                BlendState: blending,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let _igc = crate::intelgen::igc_lock();
            let what = if blend { "the present's picture, a plane over it" } else { "the present's picture into the window" };
            crate::host::own_pipeline(device.CreateGraphicsPipelineState(&desc), what)
        }
    }
}

/// Records into `list`, a list of the layer's own, the draw of `plane`
/// over all of `back`: `back` a render target of `size` and `format`,
/// `plane` readable by pixel shaders and viewed as `viewed`; blended over
/// what `back` holds (`blend`) or in place of it. The draw sets the list's
/// descriptor heap, root signature, pipeline, target, viewport, scissor
/// and topology and puts none of them back. False if nothing was drawn.
/// Computes an aspect-preserving viewport inside `buf` (`[buf_w, buf_h]`) for a window
/// client size `win` (`[win_w, win_h]`) so DWM's stretch onto 16:10 (`1920x1200`),
/// 21:9 (`3440x1440`), or 32:9 (`5120x1440`) monitors produces unstretched square pixels
/// with black letterbox/pillarbox bars (Issue #22). Returns `None` when the aspect ratio
/// already matches within 1% (all 16:9 monitors) or when `XIAOHU_STRETCH=1` is set.
fn aspect_viewport_for(buf: [u32; 2], win: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    if buf[0] == 0 || buf[1] == 0 || win[0] == 0 || win[1] == 0 {
        return None;
    }
    let buf_ar = buf[0] as f32 / buf[1] as f32;
    let win_ar = win[0] as f32 / win[1] as f32;
    if (win_ar - buf_ar).abs() / buf_ar < 0.01 {
        return None;
    }
    let (bw, bh) = (buf[0] as f32, buf[1] as f32);
    let (x, y, w, h) = if win_ar < buf_ar {
        // Taller monitor (e.g. 1920x1200 16:10): letterbox top & bottom.
        let h = bh * (win_ar / buf_ar);
        (0.0, (bh - h) * 0.5, bw, h)
    } else {
        // Wider monitor (e.g. 3440x1440 21:9, 5120x1440 32:9): pillarbox left & right.
        let w = bw * (buf_ar / win_ar);
        ((bw - w) * 0.5, 0.0, w, bh)
    };
    Some(D3D12_VIEWPORT {
        TopLeftX: x,
        TopLeftY: y,
        Width: w,
        Height: h,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    })
}

/// Computes an exact 1:1 centred viewport inside a monitor-sized back buffer
/// `buf` (`[buf_w, buf_h]`) for a smaller picture `pic` (`[pic_w, pic_h]`)
/// (`XIAOHU_FLIP_COVER=1`). Returns `None` when `pic` already fills or exceeds
/// `buf` (no bars needed).
pub(crate) fn centred_viewport_for(buf: [u32; 2], pic: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    if buf[0] == 0 || buf[1] == 0 || pic[0] == 0 || pic[1] == 0 {
        return None;
    }
    if pic[0] >= buf[0] && pic[1] >= buf[1] {
        return None;
    }
    let w = pic[0].min(buf[0]);
    let h = pic[1].min(buf[1]);
    let x = (buf[0] - w) / 2;
    let y = (buf[1] - h) / 2;
    Some(D3D12_VIEWPORT {
        TopLeftX: x as f32,
        TopLeftY: y as f32,
        Width: w as f32,
        Height: h as f32,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    })
}

/// Computes an aspect-preserving scaled viewport inside a monitor-sized back
/// buffer `buf` (`[buf_w, buf_h]`) for a smaller picture `pic` (`[pic_w, pic_h]`)
/// (`XIAOHU_BORDERLESS_MATCH=scale`). Returns `None` when `buf` and `pic` share
/// the same aspect ratio within 1% (e.g. 1920x1080 scaled to 3840x2160 fills
/// the entire back buffer with no bars needed).
pub(crate) fn fitted_viewport_for(buf: [u32; 2], pic: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    if buf[0] == 0 || buf[1] == 0 || pic[0] == 0 || pic[1] == 0 {
        return None;
    }
    let buf_ar = buf[0] as f32 / buf[1] as f32;
    let pic_ar = pic[0] as f32 / pic[1] as f32;
    if (buf_ar - pic_ar).abs() / pic_ar < 0.01 {
        return None;
    }
    let (bw, bh) = (buf[0] as f32, buf[1] as f32);
    let (x, y, w, h) = if buf_ar > pic_ar {
        // Wider monitor (e.g. 16:9 picture inside 21:9 3440x1440): pillarbox left & right.
        let w = (bh * pic_ar).round().clamp(1.0, bw);
        (((bw - w) * 0.5).floor(), 0.0, w, bh)
    } else {
        // Taller monitor (e.g. 16:9 picture inside 16:10 1920x1200): letterbox top & bottom.
        let h = (bw / pic_ar).round().clamp(1.0, bh);
        (0.0, ((bh - h) * 0.5).floor(), bw, h)
    };
    Some(D3D12_VIEWPORT {
        TopLeftX: x,
        TopLeftY: y,
        Width: w,
        Height: h,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    })
}

fn stretch_requested() -> bool {
    static STRETCH: OnceLock<bool> = OnceLock::new();
    *STRETCH.get_or_init(|| xiaohu_core::switch::on_either("XIAOHU_STRETCH", "VICTORY_STRETCH"))
}

pub(crate) fn picture_viewport(buf: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    let pic = crate::host::picture_size()?;
    if crate::host::picture_scale_fit() {
        if stretch_requested() {
            return None;
        }
        fitted_viewport_for(buf, pic)
    } else {
        centred_viewport_for(buf, pic)
    }
}

pub(crate) fn aspect_viewport(buf: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    if stretch_requested() {
        return None;
    }
    let win = crate::host::shown_client_size()?;
    aspect_viewport_for(buf, win)
}

/// Not asked by the frame plan: what `XIAOHU_CLEAR_BARS_ONLY` says.
const BARS_AUTO: u8 = 255;
static ASKED_BARS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(BARS_AUTO);

/// The frame plan's word `bar_clear`: `1` the bars alone, `0` the whole buffer.
pub(crate) fn ask_bars_only(on: bool) {
    ASKED_BARS.store(u8::from(on), Ordering::Relaxed);
}

/// `XIAOHU_CLEAR_BARS_ONLY` decides again (`crate::live_words`).
pub(crate) fn bars_as_set() {
    ASKED_BARS.store(BARS_AUTO, Ordering::Relaxed);
}

/// `XIAOHU_CLEAR_BARS_ONLY=1` (or `VICTORY_CLEAR_BARS_ONLY=1`; off by
/// default), unless the frame plan asked otherwise since: a picture smaller
/// than the back buffer has only the bars round it cleared to black, not the
/// pixels it is drawn over right after.
fn bars_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let by_switch = crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_CLEAR_BARS_ONLY",
        "VICTORY_CLEAR_BARS_ONLY",
        "present: only the black bars round the picture are cleared",
    );
    match ASKED_BARS.load(Ordering::Relaxed) {
        BARS_AUTO => by_switch,
        asked => asked != 0,
    }
}

/// Not asked by the frame plan: what `XIAOHU_EMPTY_INTERFACE` says.
static ASKED_EMPTY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(BARS_AUTO);

/// The frame plan's word `empty_interface`: `1` left out, `0` blended.
pub(crate) fn ask_empty_left(on: bool) {
    ASKED_EMPTY.store(u8::from(on), Ordering::Relaxed);
}

/// `XIAOHU_EMPTY_INTERFACE=1` (or `VICTORY_EMPTY_INTERFACE=1`; off by default),
/// unless the frame plan asked otherwise since: the texels of the interface
/// that hold nothing (most of them) are left out of its blend over the picture.
/// Blended they read and write the target to leave it as it is.
fn empty_left() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let by_switch = crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_EMPTY_INTERFACE",
        "VICTORY_EMPTY_INTERFACE",
        "present: empty texels of the interface are not blended over the picture",
    );
    match ASKED_EMPTY.load(Ordering::Relaxed) {
        BARS_AUTO => by_switch,
        asked => asked != 0,
    }
}

/// The parts of a buffer of `size` that a draw over the whole of viewport `vp`
/// may leave unwritten: above, below, left, right, the empty ones left out;
/// and how many they are. Pixels a fractional edge of the viewport only
/// touches count as unwritten.
fn bar_rects(size: [u32; 2], vp: &D3D12_VIEWPORT) -> ([RECT; 4], usize) {
    let (w, h) = (size[0] as i32, size[1] as i32);
    let left = (vp.TopLeftX.ceil() as i32).clamp(0, w);
    let top = (vp.TopLeftY.ceil() as i32).clamp(0, h);
    let right = ((vp.TopLeftX + vp.Width).floor() as i32).clamp(left, w);
    let bottom = ((vp.TopLeftY + vp.Height).floor() as i32).clamp(top, h);
    let mut rects = [RECT::default(); 4];
    let mut n = 0;
    for rect in [
        RECT { left: 0, top: 0, right: w, bottom: top },
        RECT { left: 0, top: bottom, right: w, bottom: h },
        RECT { left: 0, top, right: left, bottom },
        RECT { left: right, top, right: w, bottom },
    ] {
        if rect.right > rect.left && rect.bottom > rect.top {
            rects[n] = rect;
            n += 1;
        }
    }
    (rects, n)
}

/// Active sub-buffer viewport for presenting into `buf`: explicit centred
/// monitor-cover picture (`XIAOHU_FLIP_COVER`) if active, else the window
/// aspect-ratio letterbox/pillarbox viewport.
pub(crate) fn present_viewport(buf: [u32; 2]) -> Option<D3D12_VIEWPORT> {
    picture_viewport(buf).or_else(|| aspect_viewport(buf))
}

/// Converts an optional sub-buffer viewport inside `buf` into normalized
/// `[x, y, w, h]` coordinates in `[0.0, 1.0]` (full `[0.0, 0.0, 1.0, 1.0]` when
/// `vp` is `None` or invalid).
pub(crate) fn viewport_rect_norm(buf: [u32; 2], vp: Option<D3D12_VIEWPORT>) -> [f32; 4] {
    let Some(vp) = vp else {
        return [0.0, 0.0, 1.0, 1.0];
    };
    if buf[0] == 0 || buf[1] == 0 || vp.Width <= 0.0 || vp.Height <= 0.0 {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let bw = buf[0] as f32;
    let bh = buf[1] as f32;
    [
        (vp.TopLeftX / bw).clamp(0.0, 1.0),
        (vp.TopLeftY / bh).clamp(0.0, 1.0),
        (vp.Width / bw).clamp(0.0, 1.0),
        (vp.Height / bh).clamp(0.0, 1.0),
    ]
}

/// Active picture rectangle inside the presentation window in normalized
/// `[x, y, w, h]` (`0.0..=1.0`) coordinates. Returns `[0.0, 0.0, 1.0, 1.0]`
/// when the picture fills the whole window.
pub fn present_picture_rect_norm() -> [f32; 4] {
    let Some(buf) = crate::host::output_size() else {
        return [0.0, 0.0, 1.0, 1.0];
    };
    viewport_rect_norm(buf, present_viewport(buf))
}

/// For a 16:9 interface plane (`plane`, its size) blended over a native
/// output of `size`: the `[u, v]` factors the pass's shader maps the plane's
/// texture coordinates with.
///
/// On a wider output (21:9, 32:9, 32:10), `u > 1` (`v == 0`): the 16:9
/// interface stays centred horizontally and only its opaque black rows (a
/// cinematic's bars) go on to the sides (issue #1266).
///
/// On a taller output (16:10, 4:3), `v > 1` (`u == 0`): the whole 16:9
/// interface fits the full width centred vertically so no HUD edges are
/// cropped, and only columns opaque black at both top and bottom edges extend to the output's
/// top and bottom edges.
///
/// Returns `[0.0, 0.0]` (the plane over the whole target) for a 16:9 output,
/// a plane that is not 16:9, or an empty size.
fn interface_scales(size: [u32; 2], plane: [u64; 2]) -> [f32; 2] {
    if size[0] == 0
        || size[1] == 0
        || plane[1] == 0
        || u128::from(plane[0]) * 9 != u128::from(plane[1]) * 16
    {
        return [0.0; 2];
    }
    let (wide, tall) = (u64::from(size[0]) * 9, u64::from(size[1]) * 16);
    if wide > tall {
        [size[0] as f32 / (size[1] as f32 * 16.0 / 9.0), 0.0]
    } else if wide < tall {
        [0.0, size[1] as f32 / (size[0] as f32 * 9.0 / 16.0)]
    } else {
        [0.0; 2]
    }
}

/// `XIAOHU_WIDE_FADES` (off until its run): beside a 16:9 interface in a picture of
/// another shape, a fade to or from black covers the whole picture alike. The
/// title draws it over its interface alone, as one rectangle whose alpha goes
/// from 0 to 1; without this the sides stayed clear until 0.9 of it and were
/// black in the next frame. Only while the title's own fader runs
/// ([`watch_fade`]): no menu, wheel or scope darkens the sides.
pub(crate) fn wide_fades() -> bool {
    #[cfg(test)]
    if crate::perf_flags::test_switch::asked("XIAOHU_WIDE_FADES") {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_WIDE_FADES",
        "VICTORY_WIDE_FADES",
        "fades to black cover the picture beside the interface",
    )
}

/// The title's record of the fade it draws (its address; 0: not known): how much
/// it covers (`f32`, 0 to 1), its colour (`0xAARRGGBB`), and flags, one of the
/// lowest two set while it is drawn.
static FADE_RECORD: AtomicUsize = AtomicUsize::new(0);

/// Tells where the title keeps the fade it draws ([`FADE_RECORD`]).
///
/// # Safety
/// `at` is that record in the mapped title image: 12 bytes that can be read for
/// as long as the process runs.
pub unsafe fn watch_fade(at: usize) {
    FADE_RECORD.store(at, Ordering::Release);
}

/// How many presents of the title's back its fader is looked at. The record is
/// written before the frame it belongs to is drawn: at that frame's present it
/// may already be a later frame's, never an earlier one's.
const FADES_KEPT: usize = 4;

/// The most that a fade to black can cover in the interface of one present of
/// the title's (0: none runs). It goes with that present's interface: every
/// picture made of the present, generated ones too, is drawn with the same.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Fade(f32);

impl Fade {
    pub(crate) const NONE: Fade = Fade(0.0);

    pub(crate) fn to_bits(self) -> u32 {
        self.0.to_bits()
    }

    pub(crate) fn from_bits(bits: u32) -> Fade {
        Fade(f32::from_bits(bits))
    }

    /// The shader's constant, where the plane is mapped with `scales`
    /// ([`interface_scales`]).
    fn beside(self, scales: [f32; 2]) -> f32 {
        if scales == [0.0; 2] { 0.0 } else { self.0 }
    }
}

/// How much of the picture the fade of a [`FADE_RECORD`] covers with black.
fn black_cover(cover: f32, colour: u32, flags: u8) -> f32 {
    if flags & 3 != 0 && colour & 0x00ff_ffff == 0 && cover > 0.0 {
        cover.min(1.0)
    } else {
        0.0
    }
}

/// `now` after the presents before it: the most of the last [`FADES_KEPT`].
fn fade_after(kept: &mut [f32; FADES_KEPT], now: f32) -> Fade {
    kept.rotate_right(1);
    kept[0] = now;
    Fade(kept.iter().copied().fold(0.0, f32::max))
}

/// The fade at the present the title makes now. Asked once a present.
pub(crate) fn fade_of_present() -> Fade {
    static KEPT: Mutex<[f32; FADES_KEPT]> = Mutex::new([0.0; FADES_KEPT]);
    let at = FADE_RECORD.load(Ordering::Acquire);
    if at == 0 || !wide_fades() {
        return Fade::NONE;
    }
    // SAFETY: `watch_fade`'s promise; the title writes the record meanwhile.
    let now = unsafe {
        black_cover(
            (at as *const f32).read_volatile(),
            ((at + 4) as *const u32).read_volatile(),
            ((at + 8) as *const u8).read_volatile(),
        )
    };
    fade_after(&mut KEPT.lock().unwrap_or_else(|e| e.into_inner()), now)
}

/// Whether the interface plane is mapped with [`interface_scales`]: a
/// blended (interface) plane, no HUD layout of the user's, and the back
/// buffer at the native output size xiaohu chose (`XIAOHU_RESOLUTION`), with stretch disabled.
fn maps_interface(
    blend: bool,
    hud_layout: bool,
    native: Option<(u32, u32)>,
    size: [u32; 2],
    stretch: bool,
) -> bool {
    !stretch && blend && !hud_layout && native == Some((size[0], size[1]))
}

/// How many times larger the picture is than the title's 16:9 interface in it, `[across, down]`,
/// where the interface is laid in the middle of a picture that is not 16:9 ([`interface_scales`]).
/// `None`: the interface covers the picture.
pub fn interface_shrink() -> Option<[f32; 2]> {
    let native = xiaohu_core::NATIVE_OUTPUT.get().copied();
    shrink_for(crate::host::output_size()?, native, stretch_requested())
}

fn shrink_for(size: [u32; 2], native: Option<(u32, u32)>, stretch: bool) -> Option<[f32; 2]> {
    if !maps_interface(true, false, native, size, stretch) {
        return None;
    }
    let scales = interface_scales(size, [3840, 2160]);
    // 0: that way the interface is as large as the picture.
    (scales != [0.0; 2]).then(|| scales.map(|s| if s == 0.0 { 1.0 } else { s }))
}

pub(crate) fn record<'a>(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    first: Option<(&'a ID3D12Resource, DXGI_FORMAT)>,
    overlays: impl Iterator<Item = (&'a ID3D12Resource, DXGI_FORMAT)>,
    fade: Fade,
) {
    static REUSE: OnceLock<bool> = OnceLock::new();
    let mut bound = false;
    let planes = first.into_iter().map(|(plane, view)| (plane, view, false))
        .chain(overlays.map(|(plane, view)| (plane, view, true)));
    for (plane, view, blend) in planes {
        let bind = !bound || !crate::perf_flags::env_bool_default_off(
            &REUSE, "XIAOHU_PLANE_HEAP_REUSE", "reuse the descriptor heap across present planes",
        );
        bound |= record_plane(
            host, list, back, size, format, plane, view, blend, bind, None, fade,
        );
    }
}

pub(crate) fn record_one(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
    fade: Fade,
) -> bool {
    record_plane(
        host, list, back, size, format, plane, viewed, blend, true, None, fade,
    )
}

/// The size of the part of a window of `window` that a present's planes cover,
/// where they can be drawn into a texture of that size first and laid over the
/// window from it texel for texel: the picture's place in a monitor-sized
/// window (whole texels, [`picture_viewport`]), else the whole window. `None`:
/// letterboxed to the window's shape, whose place need not be whole texels and
/// follows a window as it is dragged.
pub(crate) fn laid_area(window: [u32; 2]) -> Option<[u32; 2]> {
    area_for(
        window,
        picture_viewport(window).map(|v| [v.Width as u32, v.Height as u32]),
        aspect_viewport(window).is_some(),
        xiaohu_core::NATIVE_OUTPUT.get().copied(),
    )
}

/// [`laid_area`] of a `picture` placed in the window, if it is. (In a window
/// of the native output's size the interface is mapped to the window's shape,
/// [`maps_interface`]: with a place of its own in it, it would be twice.)
fn area_for(
    window: [u32; 2],
    picture: Option<[u32; 2]>,
    letterboxed: bool,
    native: Option<(u32, u32)>,
) -> Option<[u32; 2]> {
    match picture {
        Some(picture) => (native != Some((window[0], window[1]))).then_some(picture),
        None => (!letterboxed).then_some(window),
    }
}

/// Whether a plane can be blended into a target of `format` now: its pipeline
/// is there (made here the first time).
pub(crate) fn can_blend(host: &crate::host::Host, format: DXGI_FORMAT) -> bool {
    pass(&host.device).is_some_and(|pass| pass.pipeline(&host.device, format, true).is_some())
}

/// Blends `plane` into `target`, a texture of the [`laid_area`] of a window of
/// `window` (`size`) and not the window's buffer: over all of it, mapped as in
/// that window.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_area(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    target: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    window: [u32; 2],
    fade: Fade,
) -> bool {
    record_plane(
        host,
        list,
        target,
        size,
        format,
        plane,
        viewed,
        true,
        true,
        Some(window),
        fade,
    )
}

fn record_plane(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
    bind_heap: bool,
    area_of: Option<[u32; 2]>,
    fade: Fade,
) -> bool {
    let Some(pass) = pass(&host.device) else { return false };
    let Some(pipeline) = pass.pipeline(&host.device, format, blend) else { return false };
    let slot = pass.next.fetch_add(1, Ordering::Relaxed) % VIEWS;
    let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: viewed,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + (slot * pass.step) as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) };
    let target = host.rtv(0, Some(back), None);
    // SAFETY: an open list; a slot of our heap; live resources and objects
    // (the pass's own live as long as the process).
    unsafe {
        host.device.CreateShaderResourceView(plane, Some(&view), cpu);
        crate::shows::wrote(cpu, Some(plane), "as a pass's view of a plane");
        if bind_heap {
            list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        }
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, gpu);
        let hdr = crate::hdr::hdr_active();
        let exposure_mul = if blend { 1.0f32 } else { exposure_ev().exp2() };
        let paper_white = crate::hdr::paper_white();
        let mut flags: u32 = if hdr && blend {
            2
        } else if hdr {
            1
        } else {
            0
        };
        if blend && (crate::dlssfg::interface_once() || empty_left()) {
            flags |= 4;
        }
        let window_viewport = if area_of.is_some() { None } else { present_viewport(size) };
        let mapped = area_of.unwrap_or(size);
        let vp = window_viewport.unwrap_or(D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size[0] as f32,
            Height: size[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        });
        let mut scales = [0.0f32; 2];
        if maps_interface(
            blend,
            false,
            xiaohu_core::NATIVE_OUTPUT.get().copied(),
            mapped,
            stretch_requested(),
        ) {
            let source = plane.GetDesc();
            scales = interface_scales(mapped, [source.Width, u64::from(source.Height)]);
        }
        let constants: [u32; ROOT_CONSTANTS] = [
            exposure_mul.to_bits(),
            paper_white.to_bits(),
            flags,
            scales[0].to_bits(),
            scales[1].to_bits(),
            fade.beside(scales).to_bits(),
        ];
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        if !blend && window_viewport.is_some() {
            if bars_only() {
                // (The opaque draw below writes every pixel left out here.)
                crate::live_words::small_did();
                let (rects, n) = bar_rects(size, &vp);
                if n > 0 {
                    list.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0], Some(&rects[..n]));
                }
            } else {
                list.ClearRenderTargetView(target, &[0.0, 0.0, 0.0, 1.0], None);
            }
        }
        let scissor = if window_viewport.is_some() {
            RECT {
                left: (vp.TopLeftX.round() as i32).clamp(0, size[0] as i32),
                top: (vp.TopLeftY.round() as i32).clamp(0, size[1] as i32),
                right: ((vp.TopLeftX + vp.Width).round() as i32).clamp(0, size[0] as i32),
                bottom: ((vp.TopLeftY + vp.Height).round() as i32).clamp(0, size[1] as i32),
            }
        } else {
            RECT { left: 0, top: 0, right: size[0] as i32, bottom: size[1] as i32 }
        };
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[vp]);
        list.RSSetScissorRects(&[scissor]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytecode_cache_retries_after_failed_initialization() {
        let cache = OnceLock::new();
        let init_lock = Mutex::new(());
        let attempts = std::cell::Cell::new(0);

        let first: Result<&u32, &str> = cached_try_init(&cache, &init_lock, || {
            attempts.set(attempts.get() + 1);
            Err("transient compile failure")
        });
        assert_eq!(first, Err("transient compile failure"));

        let second: Result<&u32, &str> = cached_try_init(&cache, &init_lock, || {
            attempts.set(attempts.get() + 1);
            Ok(42)
        });
        assert_eq!(second, Ok(&42));

        let third: Result<&u32, &str> = cached_try_init(&cache, &init_lock, || {
            panic!("a successful bytecode cache must not compile again")
        });
        assert_eq!(third, Ok(&42));
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn the_bars_and_the_picture_cover_every_pixel() {
        let vp = |x: f32, y: f32, w: f32, h: f32| D3D12_VIEWPORT {
            TopLeftX: x,
            TopLeftY: y,
            Width: w,
            Height: h,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        for (size, vp) in [
            ([34, 14], vp(7.0, 1.0, 19.0, 11.0)),
            ([34, 14], vp(4.0, 0.0, 25.0, 14.0)),
            ([19, 12], vp(0.0, 0.5, 19.0, 10.75)),
            ([19, 12], vp(3.25, 0.0, 12.5, 12.0)),
            ([19, 12], vp(0.0, 0.0, 19.0, 12.0)),
        ] {
            let (rects, n) = bar_rects(size, &vp);
            for y in 0..size[1] as i32 {
                for x in 0..size[0] as i32 {
                    let cleared = rects[..n]
                        .iter()
                        .filter(|r| (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y))
                        .count();
                    // Whole pixels inside the viewport are what the draw is sure to write.
                    let inside = x as f32 >= vp.TopLeftX
                        && (x + 1) as f32 <= vp.TopLeftX + vp.Width
                        && y as f32 >= vp.TopLeftY
                        && (y + 1) as f32 <= vp.TopLeftY + vp.Height;
                    assert_eq!(cleared, usize::from(!inside), "{x},{y} of {size:?} beside {vp:?}");
                }
            }
        }
        // The bench's own: 1920x1080 in the middle of 3440x1440, 58 % left to clear.
        let (rects, n) = bar_rects([3440, 1440], &centred_viewport_for([3440, 1440], [1920, 1080]).unwrap());
        let area: i32 = rects[..n].iter().map(|r| (r.right - r.left) * (r.bottom - r.top)).sum();
        assert_eq!((n, area), (4, 3440 * 1440 - 1920 * 1080));
    }

    #[test]
    fn plane_shaders_compile_and_are_cached() {
        let first = shader_bytecode().expect("plane shaders");
        let second = shader_bytecode().expect("cached plane shaders");
        assert!(std::ptr::eq(first.0.as_ptr(), second.0.as_ptr()));
        assert!(std::ptr::eq(first.1.as_ptr(), second.1.as_ptr()));
    }

    /// Manual CPU-only benchmark for two blend variants with one output format. Run with:
    /// `cargo test --locked --offline -p xiaohu-gpu --lib planes::tests::plane_shader_bytecode_cache_benchmark -- --ignored --nocapture --test-threads=1`.
    #[test]
    #[ignore = "manual CPU benchmark"]
    fn plane_shader_bytecode_cache_benchmark() {
        use std::time::Instant;
        use windows::core::s;

        const VARIANTS: usize = 2;
        let start = Instant::now();
        for _ in 0..VARIANTS {
            let vertex = crate::host::compile(
                SOURCE,
                s!("corner"),
                s!("vs_5_1"),
            )
            .expect("plane vertex shader");
            let pixel = crate::host::compile(
                SOURCE,
                s!("texel"),
                s!("ps_5_1"),
            )
            .expect("plane pixel shader");
            std::hint::black_box((vertex, pixel));
        }
        let uncached = start.elapsed();

        let start = Instant::now();
        for _ in 0..VARIANTS {
            std::hint::black_box(shader_bytecode().expect("cached plane shaders"));
        }
        let cached = start.elapsed();
        println!(
            "plane shader bytecode for {VARIANTS} PSO variants: repeated compile={uncached:?}, shared bytecode={cached:?}"
        );
    }

    #[test]
    fn hdr_ui_weights_pq_by_coverage() {
        // Neutral colours survive the gamut conversion unchanged. ST 2084
        // encodes 150 nits as 0.549302 and 150 * 0.5^2.2 nits as 0.400554.
        let channel = |sample: f64, alpha: f64| {
            let straight = (sample / alpha.max(1e-6)).clamp(0.0, 1.0);
            let p = (150.0 * straight.powf(2.2) / 10000.0).powf(0.1593017578125);
            alpha * ((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p)).powf(78.84375)
        };
        for a in [0.0, 0.2, 0.5, 1.0] {
            assert!((channel(a, a) - a * 0.549302).abs() < 1e-6, "white at {a}");
            assert!((channel(0.5 * a, a) - a * 0.400554).abs() < 1e-6, "grey at {a}");
        }
        assert_eq!(channel(1.0, 0.0), 0.0);
        assert!(channel(1e-8, 1e-8) < 1e-8);
        assert_eq!(channel(0.3, 0.2), channel(0.2, 0.2));

        // Pin both sides of the nonlinear transform in the actual shader.
        assert!(SOURCE.contains("float3 straight = saturate(col.rgb / max(col.a, 1e-6));"));
        assert!(SOURCE.contains("float3 lin709 = pow(straight, 2.2);"));
        assert!(SOURCE.contains("col.rgb = linear_to_pq(lin2020 * paper_white_nits) * col.a;"));
    }
    #[test]
    fn interface_scales_fit_taller_outputs_whole_and_widen_ultrawide() {
        // 32:9, 21:9, and 32:10 native outputs: the 16:9 plane is centred horizontally.
        assert_eq!(interface_scales([5120, 1440], [3840, 2160]), [2.0, 0.0]);
        let [u, v] = interface_scales([3440, 1440], [3840, 2160]);
        assert!((u - 3440.0 / 2560.0).abs() < 1e-6 && v == 0.0);
        let [u, v] = interface_scales([3840, 1200], [3840, 2160]);
        assert!((u - 1.8).abs() < 1e-6 && v == 0.0);
        // 16:9 outputs keep the plane over the whole target.
        for size in [[1920, 1080], [2560, 1440], [3840, 2160]] {
            assert_eq!(interface_scales(size, [3840, 2160]), [0.0; 2], "{size:?}");
        }
        // 16:10 outputs fit the whole 16:9 plane across the full width centred vertically.
        for size in [[1280, 800], [1920, 1200], [2560, 1600]] {
            for plane in [[3840, 2160], [1920, 1080]] {
                let [u, v] = interface_scales(size, plane);
                assert!(u == 0.0 && (v - 10.0 / 9.0).abs() < 1e-5, "{size:?} plane={plane:?}");
            }
        }
        // 4:3 outputs also fit full-width without cropping horizontal HUD edges.
        for size in [[1024, 768], [1600, 1200]] {
            let [u, v] = interface_scales(size, [3840, 2160]);
            assert!(u == 0.0 && (v - 4.0 / 3.0).abs() < 1e-5, "{size:?}");
        }
        // A plane that is not 16:9, an empty size, or overflow-prone sizes are left alone.
        assert_eq!(interface_scales([5120, 1440], [5120, 1440]), [0.0; 2]);
        assert_eq!(interface_scales([1920, 1200], [1920, 1200]), [0.0; 2]);
        assert_eq!(interface_scales([5120, 1440], [0, 0]), [0.0; 2]);
        assert_eq!(interface_scales([0, 0], [3840, 2160]), [0.0; 2]);
        assert_eq!(interface_scales([1920, 1200], [3840, 0]), [0.0; 2]);
        assert_eq!(interface_scales([1920, 1200], [u64::MAX, 1]), [0.0; 2]);
    }

    #[test]
    fn interface_scales_match_interface_area_without_cropping_hud_edges() {
        let near = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-5);
        let screen_rect = |size: [u32; 2]| -> ([f32; 2], [f32; 4]) {
            let scales = interface_scales(size, [3840, 2160]);
            let [u, v] = scales;
            let w = if u > 0.0 { 1.0 / u } else { 1.0 };
            let h = if v > 0.0 { 1.0 / v } else { 1.0 };
            (scales, [(1.0 - w) * 0.5, (1.0 - h) * 0.5, w, h])
        };
        for size in [
            [1280, 800],
            [1920, 1200],
            [2560, 1600],
            [1920, 1080],
            [2560, 1440],
            [3840, 2160],
            [3440, 1440],
            [5120, 1440],
            [1024, 768],
            [1600, 1200],
        ] {
            let ([u, v], rect) = screen_rect(size);
            assert!(u == 0.0 || u > 1.0, "horizontal HUD crop on {size:?}: u={u}");
            assert!(v == 0.0 || v > 1.0, "vertical HUD crop on {size:?}: v={v}");
            assert!(!(u != 0.0 && v != 0.0), "both axes scaled on {size:?}: [{u}, {v}]");
            let drawn_ar = (rect[2] * size[0] as f32) / (rect[3] * size[1] as f32);
            assert!((drawn_ar - 16.0 / 9.0).abs() < 1e-5, "{size:?}: drawn_ar={drawn_ar}");
        }
        for size in [[1280, 800], [1920, 1200], [2560, 1600]] {
            let (_, rect) = screen_rect(size);
            assert!(near(rect, [0.0, 0.05, 1.0, 0.9]), "{size:?}: rect={rect:?}");
        }
    }

    #[test]
    fn planes_are_drawn_ahead_at_the_size_of_their_place_in_the_window() {
        let window = [3440, 1440];
        // The picture in the middle of a wider monitor: its own size.
        assert_eq!(area_for(window, Some([2560, 1440]), false, Some((1920, 1080))), Some([2560, 1440]));
        assert_eq!(area_for(window, Some([2560, 1440]), false, None), Some([2560, 1440]));
        // A picture that fills the window.
        assert_eq!(area_for([1920, 1080], None, false, Some((1920, 1080))), Some([1920, 1080]));
        // Mapped to a window of the native output's size, or letterboxed.
        assert_eq!(area_for(window, Some([2560, 1440]), false, Some((3440, 1440))), None);
        assert_eq!(area_for(window, None, true, None), None);
        // Drawn ahead at the whole native output, the picture of the interface
        // is not mapped a second time.
        for size in [[1920, 1080], [1366, 768], [1920, 1200], [3440, 1440], [2560, 1440]] {
            assert_eq!(interface_scales(size, [u64::from(size[0]), u64::from(size[1])]), [0.0; 2], "{size:?}");
        }
        // The places a picture can have in a monitor are of whole texels.
        for placed in [
            centred_viewport_for(window, [2560, 1440]),
            centred_viewport_for([1920, 1200], [1920, 1080]),
            fitted_viewport_for(window, [1920, 1080]),
            fitted_viewport_for([1366, 1024], [1920, 1080]),
        ] {
            let v = placed.unwrap();
            for edge in [v.TopLeftX, v.TopLeftY, v.Width, v.Height] {
                assert_eq!(edge.fract(), 0.0);
            }
        }
    }

    #[test]
    fn maps_interface_only_for_the_blended_plane_at_the_native_output() {
        let native = Some((5120, 1440));
        assert!(maps_interface(true, false, native, [5120, 1440], false));
        assert!(!maps_interface(true, false, native, [5120, 1440], true));
        // the scene plane, a HUD layout of the user's, no native output, or
        // a back buffer of another size (a resize in flight) is left alone
        assert!(!maps_interface(false, false, native, [5120, 1440], false));
        assert!(!maps_interface(true, true, native, [5120, 1440], false));
        assert!(!maps_interface(true, false, None, [5120, 1440], false));
        assert!(!maps_interface(true, false, native, [3440, 1440], false));
    }

    #[test]
    fn the_interface_is_smaller_than_a_picture_that_is_not_16_9() {
        let shrink = |w, h| shrink_for([w, h], Some((w, h)), false);
        assert_eq!(shrink(5120, 1440), Some([2.0, 1.0]));
        assert_eq!(shrink(3440, 1440), Some([1.34375, 1.0]));
        let [across, down] = shrink(2560, 1600).unwrap();
        assert!(across == 1.0 && (down - 10.0 / 9.0).abs() < 1e-5);
        for (w, h) in [(1600, 900), (1920, 1080), (3840, 2160)] {
            assert_eq!(shrink(w, h), None);
        }
        // Stretched, no native output, or a window of another size: over the whole picture.
        assert_eq!(shrink_for([3440, 1440], Some((3440, 1440)), true), None);
        assert_eq!(shrink_for([3440, 1440], None, false), None);
        assert_eq!(shrink_for([3440, 1440], Some((2560, 1440)), false), None);
    }

    #[test]
    fn maps_interface_covers_native_16_10_outputs() {
        for (w, h) in [(1280, 800), (1920, 1200), (2560, 1600)] {
            let native = Some((w, h));
            assert!(maps_interface(true, false, native, [w, h], false));
            assert!(!maps_interface(true, false, native, [w, h], true));
            assert!(!maps_interface(false, false, native, [w, h], false));
            assert!(!maps_interface(true, true, native, [w, h], false));
            assert!(!maps_interface(true, false, None, [w, h], false));
            assert!(!maps_interface(true, false, native, [w + 1, h], false));
        }
    }

    #[test]
    fn aspect_viewport_matches_16_9_and_letterboxes_16_10_and_21_9() {
        assert!(aspect_viewport_for([3840, 2160], [1920, 1080]).is_none());
        assert!(aspect_viewport_for([3840, 2160], [2560, 1440]).is_none());
        // 1920x1200 (16:10): letterboxed vertically so displayed image is 1920x1080
        let vp = aspect_viewport_for([3840, 2160], [1920, 1200]).unwrap();
        assert_eq!(vp.TopLeftX, 0.0);
        assert!((vp.Height - 1944.0).abs() < 0.5);
        assert!((vp.TopLeftY - 108.0).abs() < 0.5);
        // 3440x1440 (21:9): pillarboxed horizontally so displayed image is 2560x1440
        let uw = aspect_viewport_for([3840, 2160], [3440, 1440]).unwrap();
        assert_eq!(uw.TopLeftY, 0.0);
        assert!((uw.Width - 2857.67).abs() < 1.0);
    }
    #[test]
    fn centred_viewport_places_picture_one_to_one_with_black_bars() {
        // 2560x1440 picture centred inside 3440x1440 monitor-covering swap chain: 440 px bars left & right.
        let vp = centred_viewport_for([3440, 1440], [2560, 1440]).unwrap();
        assert_eq!(vp.TopLeftX, 440.0);
        assert_eq!(vp.TopLeftY, 0.0);
        assert_eq!(vp.Width, 2560.0);
        assert_eq!(vp.Height, 1440.0);

        // 1920x1080 exact picture inside 3440x1440: 760 px left/right, 180 px top/bottom.
        let exact = centred_viewport_for([3440, 1440], [1920, 1080]).unwrap();
        assert_eq!(exact.TopLeftX, 760.0);
        assert_eq!(exact.TopLeftY, 180.0);
        assert_eq!(exact.Width, 1920.0);
        assert_eq!(exact.Height, 1080.0);

        // Native 16:9 match or larger picture needs no bars.
        assert!(centred_viewport_for([2560, 1440], [2560, 1440]).is_none());
        assert!(centred_viewport_for([2560, 1440], [3840, 2160]).is_none());
        assert!(centred_viewport_for([0, 1440], [2560, 1440]).is_none());
    }

    #[test]
    fn fitted_viewport_scales_full_on_matching_aspect_and_preserves_aspect_on_ultrawide_and_16_10() {
        // 1920x1080 scaled to 3840x2160 (both 16:9): fills whole 4K back buffer, no bars.
        assert!(fitted_viewport_for([3840, 2160], [1920, 1080]).is_none());
        assert!(fitted_viewport_for([2560, 1440], [1920, 1080]).is_none());

        // 1920x1080 scaled into 3440x1440 (21:9): 2560x1440 centred with 440 px bars left & right.
        let uw = fitted_viewport_for([3440, 1440], [1920, 1080]).unwrap();
        assert_eq!(uw.TopLeftX, 440.0);
        assert_eq!(uw.TopLeftY, 0.0);
        assert_eq!(uw.Width, 2560.0);
        assert_eq!(uw.Height, 1440.0);

        // 1920x1080 scaled into 1920x1200 (16:10): 1920x1080 centred with 60 px bars top & bottom.
        let tall = fitted_viewport_for([1920, 1200], [1920, 1080]).unwrap();
        assert_eq!(tall.TopLeftX, 0.0);
        assert_eq!(tall.TopLeftY, 60.0);
        assert_eq!(tall.Width, 1920.0);
        assert_eq!(tall.Height, 1080.0);

        // Zero dimensions return None.
        assert!(fitted_viewport_for([0, 2160], [1920, 1080]).is_none());
        assert!(fitted_viewport_for([3840, 2160], [1920, 0]).is_none());
    }

    #[test]
    fn viewport_rect_norm_maps_cover_and_full_window() {
        assert_eq!(viewport_rect_norm([2560, 1440], None), [0.0, 0.0, 1.0, 1.0]);
        let vp = centred_viewport_for([3440, 1440], [2560, 1440]).unwrap();
        let n = viewport_rect_norm([3440, 1440], Some(vp));
        assert!((n[0] - 440.0 / 3440.0).abs() < 1e-6);
        assert!((n[1] - 0.0).abs() < 1e-6);
        assert!((n[2] - 2560.0 / 3440.0).abs() < 1e-6);
        assert!((n[3] - 1.0).abs() < 1e-6);

        let exact = centred_viewport_for([3440, 1440], [1920, 1080]).unwrap();
        let n2 = viewport_rect_norm([3440, 1440], Some(exact));
        assert!((n2[0] - 760.0 / 3440.0).abs() < 1e-6);
        assert!((n2[1] - 180.0 / 1440.0).abs() < 1e-6);
        assert!((n2[2] - 1920.0 / 3440.0).abs() < 1e-6);
        assert!((n2[3] - 1080.0 / 1440.0).abs() < 1e-6);
    }

    #[test]
    fn aspect_viewport_fills_a_native_32_10_window() {
        assert!(aspect_viewport_for([3840, 1200], [3840, 1200]).is_none());
    }

    #[test]
    fn aspect_viewport_preserves_16_9_16_10_ultrawide_and_4_3_invariants() {
        for size in [
            [1280, 800],
            [1920, 1200],
            [2560, 1600],
            [1920, 1080],
            [2560, 1440],
            [3840, 2160],
            [3440, 1440],
            [5120, 1440],
            [1024, 768],
            [1600, 1200],
        ] {
            assert!(aspect_viewport_for(size, size).is_none(), "matching {size:?}");
        }
        for win in [[1920, 1080], [2560, 1440], [3840, 2160]] {
            assert!(aspect_viewport_for([3840, 2160], win).is_none(), "16:9 {win:?}");
        }
        for win in [[1280, 800], [1920, 1200], [2560, 1600]] {
            let vp = aspect_viewport_for([3840, 2160], win).unwrap();
            assert_eq!(vp.TopLeftX, 0.0, "{win:?}");
            assert!((vp.TopLeftY - 108.0).abs() < 0.5, "{win:?}");
            assert!((vp.Height - 1944.0).abs() < 0.5, "{win:?}");
        }
        let uw21 = aspect_viewport_for([3840, 2160], [3440, 1440]).unwrap();
        assert_eq!(uw21.TopLeftY, 0.0);
        assert!((uw21.Width - 2857.67).abs() < 1.0);
        let uw32 = aspect_viewport_for([3840, 2160], [5120, 1440]).unwrap();
        assert_eq!(uw32.TopLeftY, 0.0);
        assert!((uw32.TopLeftX - 960.0).abs() < 0.5);
        assert!((uw32.Width - 1920.0).abs() < 0.5);
        for win in [[1024, 768], [1600, 1200]] {
            let vp = aspect_viewport_for([3840, 2160], win).unwrap();
            assert_eq!(vp.TopLeftX, 0.0, "{win:?}");
            assert!((vp.TopLeftY - 270.0).abs() < 0.5, "{win:?}");
            assert!((vp.Height - 1620.0).abs() < 0.5, "{win:?}");
        }
    }

    #[test]
    fn interface_plane_shaders_compile() {
        use windows::core::s;
        crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1")).expect("plane vertex shader");
        crate::host::compile(SOURCE, s!("texel"), s!("ps_5_1")).expect("plane pixel shader");
    }

    struct BareDevice {
        device: ID3D12Device,
        // Drop last so the WARP device is released before another test enters WARP.
        _warp_lock: Option<std::sync::MutexGuard<'static, ()>>,
    }

    impl std::ops::Deref for BareDevice {
        type Target = ID3D12Device;
        fn deref(&self) -> &Self::Target {
            &self.device
        }
    }

    fn bare_d3d12_device() -> Option<BareDevice> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
        };

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: `None` selects the default adapter and `&mut device` is a
        // valid stack out-pointer for the newly created COM interface.
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_ok()
            && let Some(device) = device
        {
            return Some(BareDevice { device, _warp_lock: None });
        }
        let warp_lock = crate::warp_test_lock();
        let mut warp: Option<ID3D12Device> = None;
        // SAFETY: valid DXGI flags and stack out-pointers; `adapter` stays
        // live through `D3D12CreateDevice`.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter().ok()?;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut warp).ok()?;
        }
        warp.map(|device| BareDevice { device, _warp_lock: Some(warp_lock) })
    }

    fn render_interface_plane(
        device: &ID3D12Device,
        src_size: [u32; 2],
        src_pixels: &[[u8; 4]],
        rt_size: [u32; 2],
        bg: [u8; 4],
        fade: Fade,
    ) -> Vec<[u8; 4]> {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::Interface;

        assert_eq!(src_pixels.len(), (src_size[0] * src_size[1]) as usize);
        let scales = interface_scales(rt_size, [u64::from(src_size[0]), u64::from(src_size[1])]);
        let pass = Pass::new(device).expect("create planes Pass");
        let pipeline = pass
            .pipeline(device, DXGI_FORMAT_R8G8B8A8_UNORM, true)
            .expect("compile planes pipeline");

        let make_resource = |heap_type, desc: D3D12_RESOURCE_DESC, state| -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: heap_type,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
                ..Default::default()
            };
            let mut out = None;
            // SAFETY: valid heap/resource descriptors and stack out-pointer.
            unsafe {
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out)
                    .expect("CreateCommittedResource");
            }
            out.expect("created resource")
        };
        let tex_desc = |w, h, flags| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(w),
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
            ..Default::default()
        };
        let buf_desc = |bytes| D3D12_RESOURCE_DESC {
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

        let src_pitch = (src_size[0] * 4).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
        let rt_pitch = (rt_size[0] * 4).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
        let src_tex = make_resource(
            D3D12_HEAP_TYPE_DEFAULT,
            tex_desc(src_size[0], src_size[1], D3D12_RESOURCE_FLAG_NONE),
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let upload = make_resource(
            D3D12_HEAP_TYPE_UPLOAD,
            buf_desc(u64::from(src_pitch) * u64::from(src_size[1])),
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        let rt = make_resource(
            D3D12_HEAP_TYPE_DEFAULT,
            tex_desc(rt_size[0], rt_size[1], D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET),
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        );
        let readback = make_resource(
            D3D12_HEAP_TYPE_READBACK,
            buf_desc(u64::from(rt_pitch) * u64::from(rt_size[1])),
            D3D12_RESOURCE_STATE_COPY_DEST,
        );

        // SAFETY: `upload` is sized for `src_pitch * src_size[1]` bytes and
        // stays unmapped before GPU copy commands run.
        unsafe {
            let mut ptr = std::ptr::null_mut();
            upload
                .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut ptr))
                .expect("map upload buffer");
            for y in 0..src_size[1] as usize {
                let src_row = src_pixels[y * src_size[0] as usize..(y + 1) * src_size[0] as usize]
                    .as_ptr()
                    .cast::<u8>();
                let dst_row = ptr.cast::<u8>().add(y * src_pitch as usize);
                std::ptr::copy_nonoverlapping(src_row, dst_row, src_size[0] as usize * 4);
            }
            upload.Unmap(0, None);
        }

        // SAFETY: all COM objects, heaps, views, and buffers remain live in
        // this stack frame until the fence wait completes before readback.
        unsafe {
            let rtv_heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })
                .expect("create RTV heap");
            let rtv_handle = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&rt, None, rtv_handle);

            let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            device.CreateShaderResourceView(
                &src_tex,
                Some(&srv),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu },
            );

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue");
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .expect("CreateCommandList");

            let placed = |resource: &ID3D12Resource, w, h, pitch| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(resource),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: pitch,
                        },
                    },
                },
            };
            let subresource = |resource: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(resource),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };

            let copy_dst_tex = subresource(&src_tex);
            let copy_src_buf = placed(&upload, src_size[0], src_size[1], src_pitch);
            list.CopyTextureRegion(&copy_dst_tex, 0, 0, 0, &copy_src_buf, None);
            list.ResourceBarrier(&[crate::host::transition(
                &src_tex,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            )]);

            let bg_f32 = [
                bg[0] as f32 / 255.0,
                bg[1] as f32 / 255.0,
                bg[2] as f32 / 255.0,
                bg[3] as f32 / 255.0,
            ];
            list.ClearRenderTargetView(rtv_handle, &bg_f32, None);
            list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
            list.SetGraphicsRootSignature(&pass.root);
            list.SetPipelineState(&pipeline);
            list.SetGraphicsRootDescriptorTable(0, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu });
            let constants: [u32; ROOT_CONSTANTS] = [
                1.0f32.to_bits(),
                200.0f32.to_bits(),
                0u32,
                scales[0].to_bits(),
                scales[1].to_bits(),
                fade.beside(scales).to_bits(),
            ];
            list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.OMSetRenderTargets(1, Some(&rtv_handle), false, None);
            list.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: rt_size[0] as f32,
                Height: rt_size[1] as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            list.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: rt_size[0] as i32,
                bottom: rt_size[1] as i32,
            }]);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(4));
            list.DrawInstanced(3, 1, 0, 0);

            list.ResourceBarrier(&[crate::host::transition(
                &rt,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let copy_dst_buf = placed(&readback, rt_size[0], rt_size[1], rt_pitch);
            let copy_src_tex = subresource(&rt);
            list.CopyTextureRegion(&copy_dst_buf, 0, 0, 0, &copy_src_tex, None);
            list.Close().expect("Close command list");

            queue.ExecuteCommandLists(&[Some(list.cast().expect("ID3D12CommandList"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("CreateFence");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            queue.Signal(&fence, 1).expect("Signal");
            let registered = fence.SetEventOnCompletion(1, event);
            let waited = registered.map(|()| WaitForSingleObject(event, 10_000));
            CloseHandle(event).expect("CloseHandle");
            assert_eq!(waited.expect("SetEventOnCompletion"), WAIT_OBJECT_0, "planes GPU test fence wait");
            device.GetDeviceRemovedReason().expect("D3D12 device removed");

            let mut rb_ptr = std::ptr::null_mut();
            readback
                .Map(
                    0,
                    Some(&D3D12_RANGE { Begin: 0, End: (rt_pitch * rt_size[1]) as usize }),
                    Some(&mut rb_ptr),
                )
                .expect("map readback buffer");
            let mut out = vec![[0u8; 4]; (rt_size[0] * rt_size[1]) as usize];
            for y in 0..rt_size[1] as usize {
                let src_row = rb_ptr.cast::<u8>().add(y * rt_pitch as usize);
                let dst_row = out[y * rt_size[0] as usize..(y + 1) * rt_size[0] as usize]
                    .as_mut_ptr()
                    .cast::<u8>();
                std::ptr::copy_nonoverlapping(src_row, dst_row, rt_size[0] as usize * 4);
            }
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            out
        }
    }

    #[test]
    fn both_edges_rule_enforced_for_top_bottom_and_side_bars() {
        let Some(device) = bare_d3d12_device() else {
            eprintln!("no D3D12 device: skipped");
            return;
        };
        let bg = [40u8, 120, 200, 255];
        let assert_near_pixel = |actual: [u8; 4], expected: [u8; 4], label: &str| {
            for (c, (a, e)) in actual.into_iter().zip(expected).enumerate() {
                assert!(
                    a.abs_diff(e) <= 1,
                    "{label}: channel {c} actual={actual:?} expected={expected:?}"
                );
            }
        };

        // Part A: 16:10 vertical extension (src 64x36 -> rt 64x40, scales = [0, 10/9]).
        let mut src_16_10 = vec![[0u8, 0, 0, 0]; 64 * 36];
        let set_16_10 = |buf: &mut [[u8; 4]], x_range: std::ops::Range<usize>, y: usize, px: [u8; 4]| {
            for x in x_range {
                buf[y * 64 + x] = px;
            }
        };
        // Band 0 (x=0..8): both opaque black, bottom alpha = 235 (~0.922 >= 0.90).
        set_16_10(&mut src_16_10, 0..8, 0, [0, 0, 0, 255]);
        set_16_10(&mut src_16_10, 0..8, 35, [0, 0, 0, 235]);
        // Band 1 (x=8..16): dark opaque top HUD only -> must discard, not streak.
        set_16_10(&mut src_16_10, 8..16, 0, [0, 0, 0, 255]);
        set_16_10(&mut src_16_10, 8..16, 35, [0, 0, 0, 0]);
        // Band 2 (x=16..24): dark opaque bottom HUD only -> must discard.
        set_16_10(&mut src_16_10, 16..24, 0, [0, 0, 0, 0]);
        set_16_10(&mut src_16_10, 16..24, 35, [0, 0, 0, 255]);
        // Band 3 (x=24..32): bottom non-black (40/255 > 0.03) -> must discard.
        set_16_10(&mut src_16_10, 24..32, 0, [0, 0, 0, 255]);
        set_16_10(&mut src_16_10, 24..32, 35, [40, 40, 40, 255]);
        // Band 4 (x=32..40): bottom alpha below threshold (220/255 < 0.90) -> must discard.
        set_16_10(&mut src_16_10, 32..40, 0, [0, 0, 0, 255]);
        set_16_10(&mut src_16_10, 32..40, 35, [0, 0, 0, 220]);
        // Band 5 (x=40..48): both near-black (5/255 <= 0.03) -> must emit pure black float4(0,0,0,1).
        set_16_10(&mut src_16_10, 40..48, 0, [5, 5, 5, 255]);
        set_16_10(&mut src_16_10, 40..48, 35, [5, 5, 5, 255]);
        // Band 6 (x=48..56): interior HUD content only, transparent edges.
        for y in 16..21 {
            set_16_10(&mut src_16_10, 48..56, y, [255, 0, 0, 255]);
        }

        let out_16_10 =
            render_interface_plane(&device, [64, 36], &src_16_10, [64, 40], bg, Fade::NONE);
        let px_16_10 = |x: usize, y: usize| out_16_10[y * 64 + x];

        // Band 0 uses min_a = 235/255 on both top (y=0) and bottom (y=39) strips.
        for y in [0usize, 39] {
            let p = px_16_10(4, y);
            assert_near_pixel(p, [3, 9, 16, 255], &format!("16:10 band 0 (4, {y})"));
            assert!(p[2] >= 14, "expected min_a blend at (4, {y}), got {p:?}");
        }
        // Bands 1..=4 discard into background on both strips.
        for (band, x) in [(1, 12usize), (2, 20), (3, 28), (4, 36)] {
            for y in [0usize, 39] {
                assert_eq!(px_16_10(x, y), bg, "16:10 band {band} ({x}, {y})");
            }
        }
        // Band 5 emits pure black instead of sampled [5, 5, 5, 255].
        for y in [0usize, 39] {
            assert_eq!(px_16_10(44, y), [0, 0, 0, 255], "16:10 band 5 (44, {y})");
        }
        // Band 6 preserves interior 16:9 HUD while discarding top/bottom strips.
        assert_eq!(px_16_10(52, 20), [255, 0, 0, 255], "16:10 band 6 interior");
        assert_eq!(px_16_10(52, 0), bg, "16:10 band 6 top strip");
        assert_eq!(px_16_10(52, 39), bg, "16:10 band 6 bottom strip");

        // Part B: 32:9 horizontal parity (src 32x18 -> rt 64x18, scales = [2.0, 0]).
        let mut src_32_9 = vec![[0u8, 0, 0, 0]; 32 * 18];
        for y in 0..6 {
            src_32_9[y * 32] = [0, 0, 0, 255];
            src_32_9[y * 32 + 31] = [0, 0, 0, 235];
        }
        for y in 6..12 {
            src_32_9[y * 32] = [0, 0, 0, 255];
            src_32_9[y * 32 + 31] = [0, 0, 0, 0];
        }
        for y in 12..18 {
            src_32_9[y * 32] = [0, 0, 0, 0];
            src_32_9[y * 32 + 31] = [0, 0, 0, 255];
        }

        let out_32_9 =
            render_interface_plane(&device, [32, 18], &src_32_9, [64, 18], bg, Fade::NONE);
        let px_32_9 = |x: usize, y: usize| out_32_9[y * 64 + x];

        for x in [4usize, 59] {
            let p = px_32_9(x, 3);
            assert_near_pixel(p, [3, 9, 16, 255], &format!("32:9 band 0 ({x}, 3)"));
            assert!(p[2] >= 14, "expected min_a blend at ({x}, 3), got {p:?}");
            assert_eq!(px_32_9(x, 9), bg, "32:9 band 1 ({x}, 9)");
            assert_eq!(px_32_9(x, 15), bg, "32:9 band 2 ({x}, 15)");
        }
    }

    /// One texel of the title's interface: `under` (its colour weighted by its
    /// alpha) with the title's fade over it.
    fn faded(under: [u8; 4], fade: u8) -> [u8; 4] {
        let left = 255 - u32::from(fade);
        let through = |c: u8| ((u32::from(c) * left + 127) / 255) as u8;
        let [r, g, b, a] = under.map(through);
        [r, g, b, a + fade]
    }

    /// The place beside a 16:9 interface in the pictures of these tests.
    const SHAPES: [([u32; 2], [u32; 2]); 3] = [
        ([32, 18], [43, 18]),
        ([32, 18], [64, 18]),
        ([64, 36], [64, 40]),
    ];

    /// An interface: the texel at a place of it, 0 to 1 across and down.
    type Under<'a> = &'a dyn Fn(f32, f32) -> [u8; 4];

    /// All that is drawn beside the interface `under`, faded by `fade` of 255,
    /// while the title's fader says `said`; and what is drawn over its middle.
    fn beside_and_middle(
        device: &ID3D12Device,
        (src, rt): ([u32; 2], [u32; 2]),
        under: Under<'_>,
        fade: u8,
        said: Fade,
    ) -> (Vec<[u8; 4]>, [u8; 4]) {
        let at = |i: u32, n: u32| (i as f32 + 0.5) / n as f32;
        let pixels: Vec<[u8; 4]> = (0..src[1])
            .flat_map(|y| (0..src[0]).map(move |x| (x, y)))
            .map(|(x, y)| faded(under(at(x, src[0]), at(y, src[1])), fade))
            .collect();
        let out = render_interface_plane(device, src, &pixels, rt, BEHIND, said);
        // Whole texels that no part of the interface reaches.
        let (dx, dy) = ((rt[0] - src[0]) / 2, (rt[1] - src[1]) / 2);
        let added = (0..rt[1])
            .flat_map(|y| (0..rt[0]).map(move |x| (x, y)))
            .filter(|&(x, y)| x < dx || x >= rt[0] - dx || y < dy || y >= rt[1] - dy)
            .map(|(x, y)| out[(y * rt[0] + x) as usize])
            .collect();
        (added, out[(rt[1] / 2 * rt[0] + rt[0] / 2) as usize])
    }

    /// The scene behind the interface.
    const BEHIND: [u8; 4] = [40, 120, 200, 255];

    fn nothing(_: f32, _: f32) -> [u8; 4] {
        [0; 4]
    }

    /// The HUD while a fade runs: a map in a corner, a header over the whole
    /// width, a light piece at the left edge, a dark one at the right.
    fn hud(x: f32, y: f32) -> [u8; 4] {
        match (x, y) {
            (_, y) if y < 0.12 => [0, 0, 0, 90],
            (x, y) if x < 0.2 && y > 0.7 => [200, 180, 40, 230],
            (x, y) if x < 0.05 && y > 0.4 => [160, 160, 160, 160],
            (x, y) if x > 0.95 && y > 0.6 => [0, 0, 0, 255],
            (_, y) if y > 0.95 => [30, 60, 30, 128],
            _ => [0; 4],
        }
    }

    /// The title's fade over a HUD that lies at its edges: beside it one even
    /// darkness, in every row and column that of the empty middle, from the first
    /// step to black. No stripe, no band, no step back.
    #[test]
    fn a_fade_to_black_darkens_the_sides_evenly_with_the_middle() {
        let Some(device) = bare_d3d12_device() else {
            eprintln!("no D3D12 device: skipped");
            return;
        };
        for shape in SHAPES {
            let interfaces: [Under<'_>; 2] = [&nothing, &hud];
            for under in interfaces {
                let mut before = BEHIND[2];
                for alpha in [0u8, 1, 13, 64, 128, 200, 228, 245] {
                    // The fader may be some frames further, to either side.
                    for said in [alpha, alpha.saturating_add(20), 255] {
                        let said = Fade(f32::from(said) / 255.0);
                        let (beside, middle) =
                            beside_and_middle(&device, shape, under, alpha, said);
                        assert!(
                            beside.iter().all(|p| *p == middle),
                            "{shape:?}, {alpha}, {said:?}"
                        );
                        assert!(middle[2] <= before, "{shape:?}, {alpha}: it gets darker");
                        before = middle[2];
                    }
                }
                let (beside, _) = beside_and_middle(&device, shape, under, 255, Fade(1.0));
                assert!(
                    beside.iter().all(|p| *p == [0, 0, 0, 255]),
                    "{shape:?}: black"
                );
            }
        }
    }

    /// Whatever else the title lays over its interface stays there: with no fade
    /// running nothing thinner than a cinematic's bars goes on beside it.
    #[test]
    fn no_menu_wheel_or_scope_darkens_the_sides() {
        let Some(device) = bare_d3d12_device() else {
            eprintln!("no D3D12 device: skipped");
            return;
        };
        let header = |_: f32, y: f32| [0, 0, 0, if (0.1..0.9).contains(&y) { 0 } else { 150 }];
        let strips = |x: f32, _: f32| [0, 0, 0, if (0.1..0.9).contains(&x) { 0 } else { 150 }];
        // (Clear where one looks through it, as a scope is.)
        let scope = |x: f32, y: f32| {
            let r = ((x - 0.5).powi(2) + (y - 0.5).powi(2)).sqrt();
            [0, 0, 0, ((r - 0.1).max(0.0) * 300.0) as u8]
        };
        let veil = |_: f32, _: f32| [0, 0, 0, 128];
        let grey = |_: f32, _: f32| [4, 4, 4, 111];
        let interfaces: [(&str, Under<'_>); 6] = [
            ("header", &header),
            ("strips", &strips),
            ("scope", &scope),
            ("HUD", &hud),
            ("wheel", &veil),
            ("grey", &grey),
        ];
        for shape in SHAPES {
            for (name, under) in interfaces {
                let (beside, _) = beside_and_middle(&device, shape, under, 0, Fade::NONE);
                let bars = beside.iter().filter(|p| **p != BEHIND).count();
                assert_eq!(bars, 0, "{shape:?}: {name}");
            }
            // A fader that runs while the interface has no fade in it.
            for (name, under) in &interfaces[..4] {
                let (beside, _) = beside_and_middle(&device, shape, *under, 0, Fade(0.5));
                assert!(
                    beside.iter().all(|p| *p == BEHIND),
                    "{shape:?}: {name}, faded"
                );
            }
            // A picture that covers all of the interface: only the fader knows.
            let (beside, _) = beside_and_middle(
                &device,
                shape,
                &|_, _| [90, 90, 90, 255],
                64,
                Fade(64.0 / 255.0),
            );
            let (thin, _) = beside_and_middle(&device, shape, &nothing, 64, Fade(64.0 / 255.0));
            assert_eq!(beside, thin, "{shape:?}: as dark as the fade, not black");
        }
    }

    #[test]
    fn a_fade_belongs_to_its_present_and_is_black() {
        // As the title keeps it: how much, the colour, the flags.
        assert_eq!(black_cover(0.25, 0xff00_0000, 1), 0.25);
        assert_eq!(black_cover(0.25, 0, 2), 0.25);
        assert_eq!(black_cover(1.5, 0, 3), 1.0);
        for (cover, colour, flags) in [
            (0.25, 0xffff_ffff, 1),
            (0.25, 0x0000_0001, 1),
            (0.25, 0, 4),
            (0.0, 0, 1),
            (-1.0, 0, 1),
            (f32::NAN, 0, 1),
        ] {
            assert_eq!(
                black_cover(cover, colour, flags),
                0.0,
                "{cover} {colour:#x} {flags}"
            );
        }
        // The fader is ahead of the picture by some frames: while a fade to the
        // world ends, the thicker one of the picture still holds, and then none.
        let mut kept = [0.0; FADES_KEPT];
        for (now, most) in [(0.2, 0.2), (0.6, 0.6), (0.4, 0.6), (0.1, 0.6)] {
            assert_eq!(fade_after(&mut kept, now), Fade(most));
        }
        assert_eq!(fade_after(&mut kept, 0.0), Fade(0.6));
        assert_eq!(fade_after(&mut kept, 0.0), Fade(0.4));
        assert_eq!(fade_after(&mut kept, 0.0), Fade(0.1));
        assert_eq!(fade_after(&mut kept, 0.0), Fade::NONE);
        // Kept with the pictures made of the present, bit for bit.
        assert_eq!(Fade::from_bits(Fade(0.6).to_bits()), Fade(0.6));
        // Only where the interface is smaller than the picture.
        for (size, beside) in [
            ([3440, 1440], 0.6),
            ([1920, 1200], 0.6),
            ([2560, 1440], 0.0),
        ] {
            assert_eq!(
                Fade(0.6).beside(interface_scales(size, [3840, 2160])),
                beside
            );
        }
    }

    /// The record is read at each present. (The only test that names one.)
    #[test]
    fn the_titles_fader_is_read_at_each_present() {
        let _on = crate::perf_flags::test_switch::on("XIAOHU_WIDE_FADES");
        assert_eq!(fade_of_present(), Fade::NONE, "none is known");
        let record: &'static [AtomicU32; 3] = Box::leak(Box::new(
            [0.5f32.to_bits(), 0xff00_0000, 1].map(AtomicU32::new),
        ));
        // SAFETY: twelve bytes that are never freed.
        unsafe { watch_fade(record.as_ptr() as usize) };
        assert_eq!(fade_of_present(), Fade(0.5));
        record[0].store(0.75f32.to_bits(), Ordering::Relaxed);
        assert_eq!(fade_of_present(), Fade(0.75));
        record[2].store(0, Ordering::Relaxed);
        let after: Vec<Fade> = (0..FADES_KEPT).map(|_| fade_of_present()).collect();
        assert_eq!(after.last(), Some(&Fade::NONE));
        FADE_RECORD.store(0, Ordering::Release);
    }

    #[test]
    fn pass_and_pipeline_recover_after_transient_oom() {
        let cache = OnceLock::<u32>::new();
        let lock = Mutex::new(());
        let retry_at = AtomicU64::new(0);
        let err = cached_try_init_backoff(&cache, &lock, &retry_at, 10, RETRY_FRAMES, || Err::<u32, _>("oom"));
        assert!(matches!(err, Err((Some("oom"), true))));
        // Throttled during cooldown without calling init.
        let mut calls = 0;
        let throttled = cached_try_init_backoff(&cache, &lock, &retry_at, 10 + RETRY_FRAMES - 1, RETRY_FRAMES, || {
            calls += 1;
            Ok::<u32, &str>(1)
        });
        assert!(matches!(throttled, Err((None, false))));
        assert_eq!(calls, 0);
        // Retries once cooldown elapses and caches the success.
        let ok = cached_try_init_backoff(&cache, &lock, &retry_at, 10 + RETRY_FRAMES, RETRY_FRAMES, || {
            calls += 1;
            Ok::<u32, &str>(42)
        });
        assert_eq!(ok, Ok(&42));
        assert_eq!(calls, 1);

        // Per-(format, blend) pipeline cache retries after cooldown instead of latching None forever.
        let mut slots: Vec<(i32, bool, PipelineSlot<u32>)> = Vec::new();
        let (p, err) = pipeline_or_make(&mut slots, (28, false), 100, RETRY_FRAMES, || Err::<u32, _>("E_OUTOFMEMORY"));
        assert!(p.is_none());
        assert_eq!(err, Some(("E_OUTOFMEMORY", true)));
        let (p2, err2) = pipeline_or_make(&mut slots, (28, false), 120, RETRY_FRAMES, || -> Result<u32, &str> {
            panic!("should still be cooling down");
        });
        assert!(p2.is_none() && err2.is_none());
        let (p3, err3) = pipeline_or_make(&mut slots, (28, false), 100 + RETRY_FRAMES, RETRY_FRAMES, || Ok::<u32, &str>(7));
        assert_eq!(p3, Some(7));
        assert!(err3.is_none());
        let (p4, err4) = pipeline_or_make(&mut slots, (28, false), 100 + RETRY_FRAMES + 1, RETRY_FRAMES, || -> Result<u32, &str> {
            panic!("cached Ready pipeline must be reused");
        });
        assert_eq!(p4, Some(7));
        assert!(err4.is_none());
    }
}
