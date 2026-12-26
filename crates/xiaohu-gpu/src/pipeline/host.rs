//! Host pipelines for title pipelines (decision 0007, step 3): the
//! title's graphics state with the translated shaders, under a root
//! signature of our own that the translated shaders' bindings define
//! (`xiaohu_shader::emit`): per stage one block of root constants for the
//! user data, root views for the title's root views, static samplers for
//! the immediate samplers, and directly indexed heaps.

use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use xiaohu_core::pipeline_in_flight::{
    IN_FLIGHT, Kind as InFlightKind, MAX_SHADERS as IN_FLIGHT_MAX_SHADERS, RECENT,
    SLOW_THRESHOLD_US as IN_FLIGHT_SLOW_US, ShaderRef, Stage as InFlightStage,
};
use xiaohu_shader::emit::{
    MAX_ROOT_SIGNATURE_DWORDS, PROMOTED_SPACE, ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE,
};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use super::{Shader, Translated};
use crate::host::host;

#[cfg(test)]
#[path = "host/tests.rs"]
mod tests;

/// A stream's graphics state, owned (the title's stream lives only for the
/// creation call). Subobjects the stream leaves out keep D3D12's defaults.
pub(crate) struct GraphicsState {
    blend: D3D12_BLEND_DESC,
    sample_mask: u32,
    rasterizer: D3D12_RASTERIZER_DESC,
    /// Unscaled `DepthBias` as passed by the title in subobject 10.
    title_depth_bias: i32,
    depth: D3D12_DEPTH_STENCIL_DESC,
    depth_bounds: bool,
    /// Input elements, their names pointing into `names`.
    inputs: Vec<D3D12_INPUT_ELEMENT_DESC>,
    names: Vec<CString>,
    strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE,
    pub(crate) topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE,
    pub(crate) targets: D3D12_RT_FORMAT_ARRAY,
    depth_format: DXGI_FORMAT,
    /// The title's own depth format where the host makes another of it
    /// (`crate::resource::depth16_as_32`): [`GraphicsState::key_str`] names it.
    depth_asked: Option<DXGI_FORMAT>,
    /// Whether subobject 16 asked for console format 118 (`D16_UNORM_S8_UINT`),
    /// which `pc_format` promotes to `D24_UNORM_S8_UINT` (45).
    promoted_d16_s8: bool,
    samples: DXGI_SAMPLE_DESC,
    /// Cached text form from [`describe_str`] so `Pending::new` and
    /// `HostPipeline::new` do not format the same D3D12 structs twice.
    described: std::sync::OnceLock<Arc<str>>,
    /// The text of [`key_str`] where it is not `described`.
    key_text: std::sync::OnceLock<Arc<str>>,
}

// SAFETY: `inputs`'s `SemanticName` pointers reference the `CString` heap buffers owned by
// `names`; after construction the state is only read.
unsafe impl Send for GraphicsState {}
// SAFETY: as above.
unsafe impl Sync for GraphicsState {}

impl Default for GraphicsState {
    fn default() -> Self {
        let target = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ZERO,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        GraphicsState {
            blend: D3D12_BLEND_DESC {
                RenderTarget: [target; 8],
                ..Default::default()
            },
            sample_mask: u32::MAX,
            rasterizer: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_BACK,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            title_depth_bias: 0,
            depth: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                StencilReadMask: 0xff,
                StencilWriteMask: 0xff,
                FrontFace: keep,
                BackFace: keep,
                ..Default::default()
            },
            depth_bounds: false,
            inputs: Vec::new(),
            names: Vec::new(),
            strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE_UNDEFINED,
            targets: D3D12_RT_FORMAT_ARRAY::default(),
            depth_format: DXGI_FORMAT_UNKNOWN,
            depth_asked: None,
            promoted_d16_s8: false,
            samples: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            described: std::sync::OnceLock::new(),
            key_text: std::sync::OnceLock::new(),
        }
    }
}

/// Integer render target formats: D3D12 cannot blend into them.
fn integer_format(f: DXGI_FORMAT) -> bool {
    matches!(
        f,
        DXGI_FORMAT_R32G32B32A32_UINT
            | DXGI_FORMAT_R32G32B32A32_SINT
            | DXGI_FORMAT_R32G32B32_UINT
            | DXGI_FORMAT_R32G32B32_SINT
            | DXGI_FORMAT_R16G16B16A16_UINT
            | DXGI_FORMAT_R16G16B16A16_SINT
            | DXGI_FORMAT_R32G32_UINT
            | DXGI_FORMAT_R32G32_SINT
            | DXGI_FORMAT_R10G10B10A2_UINT
            | DXGI_FORMAT_R8G8B8A8_UINT
            | DXGI_FORMAT_R8G8B8A8_SINT
            | DXGI_FORMAT_R16G16_UINT
            | DXGI_FORMAT_R16G16_SINT
            | DXGI_FORMAT_R32_UINT
            | DXGI_FORMAT_R32_SINT
            | DXGI_FORMAT_R8G8_UINT
            | DXGI_FORMAT_R8G8_SINT
            | DXGI_FORMAT_R16_UINT
            | DXGI_FORMAT_R16_SINT
            | DXGI_FORMAT_R8_UINT
            | DXGI_FORMAT_R8_SINT
    )
}

/// The title's blend state as the host takes it: blending off on integer
/// render targets. The console ignores blending there, and titles leave it
/// on (the world sets it on an `R8_UINT` target), but D3D12 does not allow
/// it: vkd3d-proton refuses such a pipeline with `E_INVALIDARG` ("using
/// integer format is not supported"), and its draws are lost. With one
/// description for every target, each target gets its own copy so the
/// others keep theirs.
///
/// On an Intel card under Windows ([`crate::host::is_intel`]) a target that
/// is no integer one and has write mask 0 also gets a blend that writes what
/// is there ([`host_blend_for`]).
fn host_blend(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY) -> D3D12_BLEND_DESC {
    // Off on Alchemist: there the rewrite recompiled pipelines in play.
    host_blend_for(blend, targets, crate::host::is_intel() && !crate::host::is_intel_xe_hpg())
}

/// Whether a target of `format` takes the no-op blend when its write mask is 0: a bound colour
/// target that is not of an integer format. An unbound slot (`DXGI_FORMAT_UNKNOWN`) blends
/// nothing and must not be given blending.
fn masked_colour(format: DXGI_FORMAT) -> bool {
    format.0 != 0 && !integer_format(format)
}

/// [`host_blend`] for a host that is (`intel`) or is not an Intel card under
/// Windows. Not Intel, the description is what it was before the flag: the
/// title's, or that with blending off on integer targets.
///
/// Intel's Windows compiler (`igc-default64.dll`, driver 32.0.101.9175 on an
/// Arc B580) reads a null pointer (or aborts with `0xc0000409`) compiling a
/// pixel shader with a discard into a pipeline where a non-integer target has
/// `RenderTargetWriteMask == 0`: it drops the masked `SV_Target` output while
/// compiling and then reads it. Such a target gets all channels written with
/// `0 * source + 1 * destination` instead, which keeps the output and leaves
/// the target's pixels unchanged.
fn host_blend_for(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY, intel: bool) -> D3D12_BLEND_DESC {
    let count = (targets.NumRenderTargets as usize).min(8);
    let per_target = blend.IndependentBlendEnable.as_bool();
    // (By value: the title's description of target `i`.)
    let of = |i: usize| blend.RenderTarget[if per_target { i } else { 0 }];
    let integer_blend = (0..count).any(|i| integer_format(targets.RTFormats[i]) && of(i).BlendEnable.as_bool());
    let masked =
        intel && (0..count).any(|i| masked_colour(targets.RTFormats[i]) && of(i).RenderTargetWriteMask == 0);
    if !integer_blend && !masked {
        return *blend;
    }
    let mut host = *blend;
    if !per_target {
        host.IndependentBlendEnable = true.into();
        host.RenderTarget = [blend.RenderTarget[0]; 8];
    }
    if integer_blend {
        for i in 0..count {
            if integer_format(targets.RTFormats[i]) {
                host.RenderTarget[i].BlendEnable = false.into();
            }
        }
    }
    if masked {
        for i in 0..count {
            if masked_colour(targets.RTFormats[i]) && host.RenderTarget[i].RenderTargetWriteMask == 0 {
                host.RenderTarget[i] = D3D12_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    LogicOpEnable: false.into(),
                    SrcBlend: D3D12_BLEND_ZERO,
                    DestBlend: D3D12_BLEND_ONE,
                    BlendOp: D3D12_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D12_BLEND_ZERO,
                    DestBlendAlpha: D3D12_BLEND_ONE,
                    BlendOpAlpha: D3D12_BLEND_OP_ADD,
                    LogicOp: D3D12_LOGIC_OP_NOOP,
                    RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
                };
            }
        }
    }
    host
}

/// The cable mesh program (`MSNC_VS_Cable`). The title asks for conservative rasterization in
/// one of its pipelines, that with pixel program `d42a2d8a9d2c954a`, whose cross-fade between
/// levels of detail discards pixels by a dither.
const CABLE_MESH: &str = "38ad582f523fd7cf";

/// The mesh program of the pieces of plants a car throws up in the crop fields. An RX 7900 XT is
/// reported to hang in its draws where they run side by side.
const FIELD_PLANTS: &str = "b09233175cb86373";

/// Whether each draw of mesh program `mesh` waits for the one before it (`on`:
/// `XIAOHU_MESH_ORDER`, off by default).
fn drawn_in_turn(mesh: &str, on: bool) -> bool {
    on && mesh.eq_ignore_ascii_case(FIELD_PLANTS)
}

/// Whether a mesh pipeline of mesh program `mesh` is made without the conservative
/// rasterization the title asks for.
///
/// AMD's Windows driver hangs RDNA 3 cards in the cable pipeline's draws: device removal
/// reports end in them, and with this one flag off, and nothing else changed, the hangs there
/// stopped. Distant power lines get slightly thinner. Unset, that is done for the cables on
/// such a card (`rdna3`) alone; `XIAOHU_MESH_CONSERVATIVE` / `VICTORY_MESH_CONSERVATIVE`
/// (`asked`) keeps what the title asks for everywhere (`1`) or leaves it out of every mesh
/// pipeline on any card (`0`).
fn conservative_left_out(asked: Option<bool>, rdna3: bool, mesh: &str) -> bool {
    asked.map_or_else(|| rdna3 && mesh.eq_ignore_ascii_case(CABLE_MESH), |keep| !keep)
}

/// The rasterizer state of a mesh pipeline and the state text its blob is named by: with
/// `leave_out`, conservative rasterization off where `raster` has it on, and the text saying
/// so, so that the two pipelines never share a blob. Everything else, and a pipeline that does
/// not ask for it, keeps both as they are.
fn mesh_raster<'a>(
    mut raster: D3D12_RASTERIZER_DESC,
    state: std::borrow::Cow<'a, str>,
    leave_out: bool,
) -> (D3D12_RASTERIZER_DESC, std::borrow::Cow<'a, str>, bool) {
    let changed = leave_out && raster.ConservativeRaster == D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON;
    if changed {
        raster.ConservativeRaster = D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF;
        let mut owned = state.into_owned();
        owned.push_str(" conservative off");
        return (raster, std::borrow::Cow::Owned(owned), true);
    }
    (raster, state, false)
}

/// What this run's card and switches add to a mesh pipeline's name ([`mesh_state`]).
#[derive(Clone, Copy, Debug)]
struct MeshRules {
    /// Those that only write depth get the empty pixel program (`crate::depth_pixel::on`).
    empty_pixels: bool,
    /// `XIAOHU_MESH_CONSERVATIVE` as asked ([`conservative_left_out`]).
    conservative: Option<bool>,
    /// The card is an RDNA 3 one under Windows (`crate::host::is_windows_rdna3`).
    rdna3: bool,
}

impl MeshRules {
    fn of_this_run() -> Self {
        static ASKED: OnceLock<Option<bool>> = OnceLock::new();
        MeshRules {
            empty_pixels: crate::depth_pixel::on(),
            conservative: *ASKED.get_or_init(|| {
                xiaohu_core::switch::asked_either(
                    "XIAOHU_MESH_CONSERVATIVE",
                    "VICTORY_MESH_CONSERVATIVE",
                )
            }),
            rdna3: crate::host::is_windows_rdna3(),
        }
    }
}

/// The state text a pipeline's blob is named by, before the marks of [`mesh_state`].
fn state_text(g: &GraphicsState, quad: bool) -> std::borrow::Cow<'_, str> {
    if quad {
        std::borrow::Cow::Owned(format!("{} quad mask", g.describe_str()))
    } else {
        std::borrow::Cow::Borrowed(g.describe_str())
    }
}

/// How a mesh pipeline is made from the title's state on this card, and the text that says so
/// in its blob's name.
struct MeshState<'a> {
    raster: D3D12_RASTERIZER_DESC,
    text: std::borrow::Cow<'a, str>,
    /// It gets the empty pixel program.
    empty_pixels: bool,
    /// The title's conservative rasterization is left out.
    conservative_off: bool,
}

/// The one place where the state of a mesh pipeline (mesh program `mesh`, `stages` stages) is
/// changed for a card. The creation ([`HostPipeline::build_once`]) and the preparation's look
/// for what is on disk ([`HostPipeline::preload_meta`]) both ask here: with a change known to
/// one of them alone the other looks under a name the pipeline does not have.
fn mesh_state<'a>(g: &'a GraphicsState, quad: bool, mesh: &str, stages: usize, rules: MeshRules) -> MeshState<'a> {
    let empty_pixels = crate::depth_pixel::takes(rules.empty_pixels, stages, g.depth_format);
    let text = crate::depth_pixel::described(state_text(g, quad), empty_pixels);
    let leave_out = conservative_left_out(rules.conservative, rules.rdna3, mesh);
    let (raster, text, conservative_off) = mesh_raster(g.rasterizer, text, leave_out);
    MeshState { raster, text, empty_pixels, conservative_off }
}

/// The kinds a pipeline with a geometry stage of ours is named by ([`graphics_name`]).
const RECTANGLE_KIND: &str = "graphics rectangles";
const BARYCENTRIC_KIND: &str = "graphics barycentrics";

/// The name of a vertex pipeline's blob: `prefix` holds its root signature `root` and its
/// stages' `codes` already; one with a geometry stage of ours (`gs`: its kind and code) has a
/// name of its own.
fn graphics_name(
    prefix: &blake3::Hasher,
    root: &[u8],
    codes: &[Arc<[u8]>],
    gs: Option<(&str, &[u8])>,
    state: &str,
) -> [u8; 16] {
    let Some((kind, gs)) = gs else {
        return super::blobs::finish_name_key(prefix.clone(), state);
    };
    let absent: &[u8] = &[];
    let code = |i: usize| codes.get(i).map_or(absent, |c| &c[..]);
    super::blobs::name_key(kind, root, &[code(0), code(1), gs], state)
}

/// The geometry stage of a pipeline whose pixel shader (`codes[1]`) was translated without
/// barycentrics (no `SV_Barycentrics` on the host): it reads inputs of ours in their place,
/// which a title vertex shader (`codes[0]`) does not write; the stage writes them
/// (`xiaohu_shader::emit::barycentric_gs`). Triangles only.
/// Only on a host where barycentrics are emulated: elsewhere no pixel shader of ours reads
/// those inputs (the setting is part of the shader cache key), and parsing every pixel
/// shader's input signature at each pipeline creation would be work for nothing.
fn barycentric_stage(
    topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE,
    codes: &[Arc<[u8]>],
    shaders: &[Arc<Shader>],
) -> Option<Arc<[u8]>> {
    let [vs, ps] = codes else {
        return None;
    };
    if topology != D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE
        || !xiaohu_shader::emit::barycentrics_emulated()
        || !xiaohu_shader::emit::reads_emulated_barycentrics(ps)
    {
        return None;
    }
    match xiaohu_shader::emit::barycentric_gs(vs, ps) {
        Ok(gs) => Some(Arc::from(gs)),
        Err(e) => {
            tracing::warn!(error = %e, ?shaders, "barycentric geometry stage: not made");
            None
        }
    }
}

impl GraphicsState {
    /// Whether a draw can set the quad sample mask with this pipeline (the
    /// title's dithered fade-in, `super::quad_pipeline`): depth-tested,
    /// depth format 20, triangles, one sample. Every quad mask variant seen
    /// in a catalog was of such a pipeline, but most pipelines of that kind
    /// never get one asked for.
    pub(crate) fn takes_quad_mask(&self) -> bool {
        self.depth.DepthEnable.as_bool() && self.depth_format.0 == 20 && self.topology.0 == 3 && self.samples.Count == 1
    }

    /// Structural geometry/MSAA invariant for `XIAOHU_WARM_SIBLINGS`: pipelines
    /// sharing exact shader stages and this tuple differ only in render-pass
    /// state (blend, depth-stencil, depth format, render-target formats, or
    /// rasterizer state).
    pub(crate) fn sibling_invariant(&self) -> (i32, u32, u32, i32) {
        (
            self.topology.0,
            self.samples.Count,
            self.samples.Quality,
            self.strip_cut.0,
        )
    }

    /// Opt-in switch (`XIAOHU_D16_S8_DEPTH_BIAS` / `VICTORY_D16_S8_DEPTH_BIAS`,
    /// default OFF) for scaling constant `DepthBias` by 256 when console format
    /// 118 (`D16_UNORM_S8_UINT`) is promoted to `D24_UNORM_S8_UINT` (45).
    pub(super) fn d16_s8_depth_bias_enabled() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        crate::perf_flags::env_bool_default_off_with_alias(
            &ON,
            "XIAOHU_D16_S8_DEPTH_BIAS",
            "VICTORY_D16_S8_DEPTH_BIAS",
            "scale constant depth bias on promoted D16_S8 depth targets",
        )
    }

    /// Console format 118 (`D16_UNORM_S8_UINT`) has no PC equivalent and is
    /// promoted to `D24_UNORM_S8_UINT` (45). In D3D12, `DepthBias` for UNORM
    /// depth formats is scaled by one step. The nearest integer scale
    /// to (2^24 - 1) / (2^16 - 1) is 256. Rescale the
    /// title's bias by 256 (saturating) regardless of subobject stream order.
    fn apply_d16_s8_depth_bias_when(&mut self, enabled: bool) {
        if !enabled {
            return;
        }
        const D16_TO_D24_BIAS_SCALE: i32 = 256;
        self.rasterizer.DepthBias = if self.promoted_d16_s8 {
            self.title_depth_bias.saturating_mul(D16_TO_D24_BIAS_SCALE)
        } else {
            self.title_depth_bias
        };
    }

    /// Takes the depth format `asked` of the title (a PC one). With `as_32` the
    /// host makes 16-bit depth 32 bits wide; `title_keys`: the pipeline's key
    /// still names the format asked for ([`Self::key_str`]).
    fn set_depth_format(&mut self, asked: u32, as_32: bool, title_keys: bool) {
        let made = crate::resource::depth_format_for(asked, as_32);
        self.depth_format = DXGI_FORMAT(made as i32);
        self.depth_asked = (title_keys && made != asked).then_some(DXGI_FORMAT(asked as i32));
        let _ = self.described.take();
        let _ = self.key_text.take();
    }

    /// This state as a card that makes 16-bit depth 32 bits wide (`as_32`), or
    /// one that does not, would hold it.
    #[cfg(test)]
    pub(crate) fn make_depth16(&mut self, as_32: bool) {
        let asked = self.depth_asked.unwrap_or(self.depth_format).0 as u32;
        self.set_depth_format(asked, as_32, true);
    }

    /// Takes in one subobject of a stream: its type, then its data at +4
    /// (+8 for those holding pointers). Whether it took anything from it.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`.
    pub(crate) unsafe fn read(&mut self, kind: u32, at: *const u8) -> bool {
        // SAFETY: the caller passes a whole subobject.
        unsafe { self.read_with_d16_bias_scale(kind, at, Self::d16_s8_depth_bias_enabled()) }
    }

    unsafe fn read_with_d16_bias_scale(
        &mut self,
        kind: u32,
        at: *const u8,
        scale_d16_s8_bias: bool,
    ) -> bool {
        // SAFETY: the caller passes a whole subobject.
        unsafe {
            let data = at.add(4);
            match kind {
                8 => self.blend = data.cast::<D3D12_BLEND_DESC>().read_unaligned(),
                9 => self.sample_mask = data.cast::<u32>().read_unaligned(),
                10 => {
                    self.rasterizer = data.cast::<D3D12_RASTERIZER_DESC>().read_unaligned();
                    self.title_depth_bias = self.rasterizer.DepthBias;
                    self.apply_d16_s8_depth_bias_when(scale_d16_s8_bias);
                }
                11 => {
                    self.depth = data.cast::<D3D12_DEPTH_STENCIL_DESC>().read_unaligned();
                    self.depth_bounds = false;
                }
                21 => {
                    let d = data.cast::<D3D12_DEPTH_STENCIL_DESC1>().read_unaligned();
                    self.depth_bounds = d.DepthBoundsTestEnable.as_bool();
                    self.depth = D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: d.DepthEnable,
                        DepthWriteMask: d.DepthWriteMask,
                        DepthFunc: d.DepthFunc,
                        StencilEnable: d.StencilEnable,
                        StencilReadMask: d.StencilReadMask,
                        StencilWriteMask: d.StencilWriteMask,
                        FrontFace: d.FrontFace,
                        BackFace: d.BackFace,
                    };
                }
                12 => {
                    let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                    if layout.pInputElementDescs.is_null() {
                        return false;
                    }
                    let elements = std::slice::from_raw_parts(
                        layout.pInputElementDescs,
                        layout.NumElements as usize,
                    );
                    self.names = elements
                        .iter()
                        .map(|e| CStr::from_ptr(e.SemanticName.0.cast()).to_owned())
                        .collect();
                    self.inputs = elements
                        .iter()
                        .zip(&self.names)
                        .map(|(e, name)| D3D12_INPUT_ELEMENT_DESC {
                            SemanticName: PCSTR(name.as_ptr().cast()),
                            Format: DXGI_FORMAT(
                                crate::resource::pc_format(e.Format.0 as u32) as i32
                            ),
                            ..*e
                        })
                        .collect();
                }
                13 => {
                    self.strip_cut =
                        D3D12_INDEX_BUFFER_STRIP_CUT_VALUE(data.cast::<i32>().read_unaligned())
                }
                14 => {
                    self.topology =
                        D3D12_PRIMITIVE_TOPOLOGY_TYPE(data.cast::<i32>().read_unaligned())
                }
                15 => {
                    self.targets = data.cast::<D3D12_RT_FORMAT_ARRAY>().read_unaligned();
                    for f in &mut self.targets.RTFormats {
                        f.0 = crate::resource::target_format(crate::resource::pc_format(
                            f.0 as u32,
                        )) as i32;
                    }
                }
                16 => {
                    const XBOX_D16_UNORM_S8_UINT: u32 = 118;
                    let f = data.cast::<u32>().read_unaligned();
                    self.promoted_d16_s8 = f == XBOX_D16_UNORM_S8_UINT;
                    let as_32 = crate::resource::depth16_as_32();
                    self.set_depth_format(
                        crate::resource::pc_format(f),
                        as_32,
                        as_32 && crate::perf_flags::title_depth_keys(),
                    );
                    self.apply_d16_s8_depth_bias_when(scale_d16_s8_bias);
                }
                17 => self.samples = data.cast::<DXGI_SAMPLE_DESC>().read_unaligned(),
                _ => return false,
            }
        }
        let _ = self.described.take();
        let _ = self.key_text.take();
        true
    }

    /// Installs input layout elements directly from owned semantic names and
    /// `[semantic_index, format, input_slot, aligned_byte_offset, input_slot_class, instance_data_step_rate]`
    /// records (matching `read(12, ...)` without an intermediate copy).
    pub(crate) fn set_input_layout(
        &mut self,
        names: Vec<CString>,
        fields: impl IntoIterator<Item = [u32; 6]>,
    ) {
        self.names = names;
        self.inputs = self
            .names
            .iter()
            .zip(fields)
            .map(|(name, f)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: f[0],
                Format: DXGI_FORMAT(crate::resource::pc_format(f[1]) as i32),
                InputSlot: f[2],
                AlignedByteOffset: f[3],
                InputSlotClass: D3D12_INPUT_CLASSIFICATION(f[4] as i32),
                InstanceDataStepRate: f[5],
            })
            .collect();
        let _ = self.described.take();
        let _ = self.key_text.take();
    }

    /// Exact field-by-field BLAKE3 key covering every value formatted by
    /// [`text_with_depth`] of `depth` (including raw `BOOL.0` bits and float
    /// bits, with zero uninitialized padding bytes), used to intern identical graphics state
    /// descriptions across 83,909 pipelines into a few thousand `Arc<str>`s.
    fn describe_intern_key(&self, depth: DXGI_FORMAT) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(&self.blend.AlphaToCoverageEnable.0.to_le_bytes());
        h.update(&self.blend.IndependentBlendEnable.0.to_le_bytes());
        for rt in &self.blend.RenderTarget {
            h.update(&rt.BlendEnable.0.to_le_bytes());
            h.update(&rt.LogicOpEnable.0.to_le_bytes());
            h.update(&rt.SrcBlend.0.to_le_bytes());
            h.update(&rt.DestBlend.0.to_le_bytes());
            h.update(&rt.BlendOp.0.to_le_bytes());
            h.update(&rt.SrcBlendAlpha.0.to_le_bytes());
            h.update(&rt.DestBlendAlpha.0.to_le_bytes());
            h.update(&rt.BlendOpAlpha.0.to_le_bytes());
            h.update(&rt.LogicOp.0.to_le_bytes());
            h.update(&[rt.RenderTargetWriteMask]);
        }
        h.update(&self.sample_mask.to_le_bytes());
        let r = &self.rasterizer;
        h.update(&r.FillMode.0.to_le_bytes());
        h.update(&r.CullMode.0.to_le_bytes());
        h.update(&r.FrontCounterClockwise.0.to_le_bytes());
        h.update(&r.DepthBias.to_le_bytes());
        h.update(&r.DepthBiasClamp.to_bits().to_le_bytes());
        h.update(&r.SlopeScaledDepthBias.to_bits().to_le_bytes());
        h.update(&r.DepthClipEnable.0.to_le_bytes());
        h.update(&r.MultisampleEnable.0.to_le_bytes());
        h.update(&r.AntialiasedLineEnable.0.to_le_bytes());
        h.update(&r.ForcedSampleCount.to_le_bytes());
        h.update(&r.ConservativeRaster.0.to_le_bytes());
        let d = &self.depth;
        h.update(&d.DepthEnable.0.to_le_bytes());
        h.update(&d.DepthWriteMask.0.to_le_bytes());
        h.update(&d.DepthFunc.0.to_le_bytes());
        h.update(&d.StencilEnable.0.to_le_bytes());
        h.update(&[d.StencilReadMask, d.StencilWriteMask, u8::from(self.depth_bounds)]);
        for face in [&d.FrontFace, &d.BackFace] {
            h.update(&face.StencilFailOp.0.to_le_bytes());
            h.update(&face.StencilDepthFailOp.0.to_le_bytes());
            h.update(&face.StencilPassOp.0.to_le_bytes());
            h.update(&face.StencilFunc.0.to_le_bytes());
        }
        h.update(&(self.inputs.len() as u32).to_le_bytes());
        for (e, name) in self.inputs.iter().zip(&self.names) {
            let nb = name.as_bytes();
            h.update(&(nb.len() as u32).to_le_bytes());
            h.update(nb);
            h.update(&e.SemanticIndex.to_le_bytes());
            h.update(&e.Format.0.to_le_bytes());
            h.update(&e.InputSlot.to_le_bytes());
            h.update(&e.AlignedByteOffset.to_le_bytes());
            h.update(&e.InputSlotClass.0.to_le_bytes());
            h.update(&e.InstanceDataStepRate.to_le_bytes());
        }
        h.update(&self.strip_cut.0.to_le_bytes());
        h.update(&self.topology.0.to_le_bytes());
        h.update(&self.targets.NumRenderTargets.to_le_bytes());
        for f in &self.targets.RTFormats {
            h.update(&f.0.to_le_bytes());
        }
        h.update(&depth.0.to_le_bytes());
        h.update(&self.samples.Count.to_le_bytes());
        h.update(&self.samples.Quality.to_le_bytes());
        *h.finalize().as_bytes()
    }
    /// Everything the state holds, as text: part of a pipeline's name in
    /// its blob on disk and, where the host makes the title's depth format as
    /// it is, of the key a title pipeline has across runs ([`key_str`]).
    pub(crate) fn describe_str(&self) -> &str {
        self.described.get_or_init(|| self.text_with_depth(self.depth_format)).as_ref()
    }

    /// The state's part of the key a title pipeline has across runs and PCs:
    /// [`describe_str`], but with the depth format the title asked for. The
    /// shipped lists hold such keys, so a key must not say what this card
    /// makes of the format: a shipped shadow pipeline was never made ahead on
    /// Battlemage, whose 16-bit depth is made 32 bits wide.
    pub(crate) fn key_str(&self) -> &str {
        match self.depth_asked {
            None => self.describe_str(),
            Some(asked) => self.key_text.get_or_init(|| self.text_with_depth(asked)).as_ref(),
        }
    }

    /// The text the key was made from before [`key_str`] named the title's
    /// depth format; none where the two are one. This PC's own lists still
    /// hold such keys.
    pub(crate) fn earlier_key_str(&self) -> Option<&str> {
        self.depth_asked.map(|_| self.describe_str())
    }

    /// The state's text with `depth` as its depth format.
    /// Interned by exact binary fields so tens of thousands of identical
    /// graphics states share one `Arc<str>` with byte-identical output.
    fn text_with_depth(&self, depth: DXGI_FORMAT) -> Arc<str> {
        use std::collections::HashMap;
        use std::sync::{OnceLock, RwLock};
        const SHARDS: usize = 16;
        static INTERN: OnceLock<[RwLock<HashMap<[u8; 32], Arc<str>>>; SHARDS]> = OnceLock::new();
        let shards = INTERN.get_or_init(|| std::array::from_fn(|_| RwLock::new(HashMap::new())));
        let key = self.describe_intern_key(depth);
        let shard = &shards[key[0] as usize & (SHARDS - 1)];
        if let Some(existing) = shard.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return existing.clone();
        }
        let inputs: Vec<String> = self
            .inputs
            .iter()
            .zip(&self.names)
            .map(|(e, name)| {
                format!(
                    "{name:?} {} {} {} {} {} {}",
                    e.SemanticIndex,
                    e.Format.0,
                    e.InputSlot,
                    e.AlignedByteOffset,
                    e.InputSlotClass.0,
                    e.InstanceDataStepRate
                )
            })
            .collect();
        let bounds = if self.depth_bounds {
            " depth-bounds"
        } else {
            ""
        };
        let formatted: Arc<str> = Arc::from(format!(
            "{:?} {} {:?} {:?}{bounds} {inputs:?} {} {} {:?} {} {:?}",
            self.blend,
            self.sample_mask,
            self.rasterizer,
            self.depth,
            self.strip_cut.0,
            self.topology.0,
            self.targets,
            depth.0,
            self.samples
        ));
        let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
        map.entry(key).or_insert_with(|| formatted.clone()).clone()
    }

    /// Owned form of [`describe_str`] kept for backwards-compatibility.
    #[allow(dead_code)]
    pub(crate) fn describe(&self) -> String {
        self.describe_str().to_owned()
    }

    fn depth1(&self) -> D3D12_DEPTH_STENCIL_DESC1 {
        let d = &self.depth;
        D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: d.DepthEnable,
            DepthWriteMask: d.DepthWriteMask,
            DepthFunc: d.DepthFunc,
            StencilEnable: d.StencilEnable,
            StencilReadMask: d.StencilReadMask,
            StencilWriteMask: d.StencilWriteMask,
            FrontFace: d.FrontFace,
            BackFace: d.BackFace,
            DepthBoundsTestEnable: self.depth_bounds.into(),
        }
    }

    /// The vertex buffer slots the input layout reads.
    fn slots(&self) -> u32 {
        self.inputs
            .iter()
            .fold(0, |m, e| m | 1 << e.InputSlot.min(31))
    }

    /// The input elements with their byte offsets worked out.
    fn elements(&self) -> Vec<Input> {
        let mut next = [0u32; 32];
        self.inputs
            .iter()
            .map(|e| {
                let slot = e.InputSlot.min(31) as usize;
                let format = e.Format.0 as u32;
                let offset = if e.AlignedByteOffset == D3D12_APPEND_ALIGNED_ELEMENT {
                    next[slot]
                } else {
                    e.AlignedByteOffset
                };
                let bytes = crate::resource::element(format).map_or(0, |(b, _)| b as u32);
                // Saturating: a catalog record can name an offset near
                // u32::MAX, which wrapped (or panicked in debug) here.
                next[slot] = offset.saturating_add(bytes);
                Input {
                    slot: slot as u32,
                    offset,
                    format,
                    per_instance: e.InputSlotClass == D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                }
            })
            .collect()
    }
}

/// One input element: vertex buffer slot, byte offset, format.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Input {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
    pub(crate) format: u32,
    pub(crate) per_instance: bool,
}

/// The console's own primitive topology types.
const RECTANGLES: i32 = 19;
const QUADS: i32 = 32;

/// One stage of a host pipeline and where its bindings go.
pub(crate) struct Stage {
    pub(crate) shader: Arc<Shader>,
    /// The root parameter of its user data, and its size in dwords.
    pub(crate) user_data: Option<(u32, u32)>,
    /// Root parameters of its root views: (title root parameter, ours).
    pub(crate) root_cbvs: Vec<(u8, u32)>,
    /// Promoted table CBVs (`b<reg>, space 2`): `(table_slot, entry_index, host_param)`.
    pub(crate) promoted_cbvs: Vec<(u8, u32, u32)>,
    /// Promoted table SRVs (`t<reg>, space 2`, 1-descriptor table):
    /// `(table_slot, entry_index, dxil_kind, elem_type, shift_slot, host_param)`.
    pub(crate) promoted_srvs: Vec<(u8, u32, u8, u8, u8, u32)>,
    pub(crate) root_srvs: Vec<(u8, u32)>,
    /// Root UAVs: one-view tables.
    pub(crate) root_uavs: Vec<(u8, u32)>,
    /// The program walks structures by the sites table
    /// (`xiaohu_shader::emit::sites::listed`) and binds no host structure
    /// view: what `crate::rt::walks_bound` is told of at each bind.
    pub(crate) walks_listed: bool,
    /// Its replacement picks structures from the view heap
    /// (`crate::shader_replace::heap_structures`): each bind keeps what the
    /// heap's structure slots show (`crate::rt::heap_structures`).
    pub(crate) heap_structures: bool,
    /// The stage runs its program's quad mask variant (`Shader::quad_translated`).
    pub(crate) quad: bool,
    /// Whether this stage uses the shader's cached unreplaced translation after
    /// its replacement was refused by host PSO creation.
    pub(crate) fallback: bool,
    /// Whether this stage runs the shader's unpromoted ("lean") translation
    /// after the combined pipeline would have exceeded D3D12's 64-DWORD root
    /// signature budget (`Shader::lean_translated(quad)`).
    pub(crate) lean: bool,
    /// What a bind reads of the stage's program ([`Plan`]), shared via `Arc`
    /// across every pipeline using this shader.
    pub(crate) plan: Arc<Plan>,
}

/// Pre-decoded user-data word source computed once per shader in [`Plan::of`]
/// so `draw::State::bind` avoids linear scans over `made` and per-word
/// `RootType` dispatch on every draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UserDataOp {
    /// Table whose list offset may be written by `stage_lists` at `plan.tables[table_idx]`;
    /// falls back to the bound heap byte offset of `slot` when not listed (e.g. sampler table).
    TableListed { index: u16, slot: u8, table_idx: u16 },
    /// Table when the stage does not read view tables through lists (`!plan.lists`).
    TableOffset { index: u16, slot: u8 },
    /// Root constant dword (`RootType::Constants`).
    Constant { index: u16, slot: u8, dword: u16 },
    /// Contiguous run of `count` root constant dwords from `(slot, dword..dword+count)`
    /// into `values[index..index+count]` (`XIAOHU_USER_DATA_RUNS`).
    ConstantRun { index: u16, slot: u8, dword: u16, count: u16 },
    /// `USER_VIEW_BIAS` for root view `slot`.
    ViewBias { index: u16, slot: u8 },
    /// `USER_QUAD_MASK`.
    QuadMask { index: u16 },
    /// `USER_MEMORY_BASE`.
    MemoryBase { index: u16 },
    /// `USER_PROMOTED_SHIFTS`: 2-bit raw-buffer view shifts for promoted table SRVs.
    PromotedShifts { index: u16 },
    /// `USER_TABLE_WORD`: list word `dword` of the view table at root parameter `slot`.
    TableWord { index: u16, slot: u8, dword: u32 },
    /// Host word that is always 0 at bind time (`USER_GROUP_BASE`, `USER_ZERO`, `USER_RTAS*`).
    Zero { index: u16 },
    /// Other `RootType::Other(kind)` (`USER_VIEW_ADDRESS`, unknown).
    HostWord { index: u16, kind: u32, slot: u8, dword: u32 },
    /// Root argument of another type (rare / unset -> `user_value`).
    OtherRoot { index: u16, slot: u8, root: xiaohu_shader::RootType, dword: u32 },
}

/// What a bind of a stage reads of its program alone, laid out once when
/// the host pipeline is made (`crate::draw`'s `bind` and `table_lists`).
pub(crate) struct Plan {
    /// It reads its view tables through lists (`t<SLOT_TABLES>`).
    pub(crate) lists: bool,
    /// Its `t<SLOT_TABLES>` words pack 2-bit raw-view shifts in bits `28..29`
    /// (`XIAOHU_DIRECT_BINDINGS` Phase A; false for replacements and lean stages).
    pub(crate) packed_shifts: bool,
    /// It reads list words from its user data (`USER_TABLE_WORD`), which a
    /// bind fills from the lists it builds.
    pub(crate) words: bool,
    /// It reads title memory by address (`t<SLOT_MEMORY>`); it traces a
    /// host structure (a structure view's root SRV).
    pub(crate) memory: bool,
    pub(crate) structures: bool,
    /// It picks buffers from the view heap by index (`t<SLOT_STRIDES>`).
    pub(crate) has_strides: bool,
    /// Precomputed from `NativeMeta::stores`, `NativeMeta::stores_by_address`,
    /// and `!Translated::host::half_views.is_empty()` so `draw::State::bind`
    /// never calls `Stage::translated()` / `Stage::meta()` `OnceLock`s on the
    /// release fast path (`XIAOHU_BIND_OWING_INLINE`).
    pub(crate) stores: bool,
    pub(crate) stores_by_address: bool,
    pub(crate) stores_images: bool,
    /// `NativeMeta::picks_views`.
    pub(crate) picks_views: bool,
    pub(crate) has_half_views: bool,
    /// True when this stage uses an audited replacement shader (`Translated::replaced`).
    pub(crate) replaced: bool,
    /// The root SRV slots whose raw view's early bytes the shader adds
    /// (`USER_VIEW_BIAS`), one bit per slot.
    pub(crate) biased: [u64; 4],
    /// The user-data entry that holds structure view k's title address:
    /// (root parameter, dword).
    pub(crate) structure_user: [Option<(u8, u32)>; xiaohu_shader::emit::sites::RTAS_VIEWS as usize],
    /// The used-resource entries read through tables.
    pub(crate) table_used: Vec<xiaohu_shader::UsedResource>,
    /// The tables whose user-data dword the stage reads or whose entries it
    /// names, by root parameter in order.
    pub(crate) tables: Vec<TablePlan>,
    /// Pre-decoded user-data ops matching `t.host.user_data` in order.
    pub(crate) user_data_ops: Vec<UserDataOp>,
    /// As `user_data_ops`, with contiguous `Constant` entries coalesced into
    /// `ConstantRun` slice copies (`XIAOHU_USER_DATA_RUNS`).
    pub(crate) user_data_ops_runs: Vec<UserDataOp>,
}

/// One table of a [`Plan`]. Hot scalars are packed into cache line 0 (`#[repr(C)]`)
/// so the `stage_lists` / `reads_any_owed` / `inspect_built_for_stage` fast path
/// touches a single cache line per table (`XIAOHU_BIND_OWING_INLINE`).
#[repr(C)]
pub(crate) struct TablePlan {
    /// Inline copy of `named_bits[0]` (slots `0..64`) for O(1) `reads_any_owed`
    /// and `Reads::has` without dereferencing the `named_bits` / `named` Vecs.
    pub(crate) named_bits0: u64,
    /// Precomputed bitmask for slots `0..64` that are both slot-only views
    /// (`every_slot` or `slot_bits[0]`) and named by this stage (`named_bits[0]`),
    /// allowing `inspect_built_for_stage` to skip scanning `built.bytes` with a
    /// single bitwise AND when all byte-view slots lie below 64 and `picks` is empty.
    pub(crate) slot_and_named_mask0: u64,
    pub(crate) slot: u8,
    pub(crate) every_slot: bool,
    /// Precomputed `every_slot || !slot_bits.is_empty()` for O(1) skip of
    /// `built.bytes` scanning when no entry of this table is a slot-only view.
    pub(crate) has_slot_views: bool,
    /// Its used-resource entries.
    pub(crate) used: Vec<xiaohu_shader::UsedResource>,
    /// The kind the stage names entry k as (its first used-resource entry
    /// there), for k up to the highest entry it names.
    pub(crate) named: Vec<Option<xiaohu_shader::ResourceType>>,
    /// The entries it names, a bit each (entry k: bit k % 64 of word
    /// k / 64): what a bind tests a list's owed entries against.
    pub(crate) named_bits: Vec<u64>,
    /// The views it picks by a root constant (`root_indexed_views`).
    pub(crate) indexed: Vec<xiaohu_shader::resource::RootIndexedView>,
    /// The entries the shader moves halves through (`half_views`), in order,
    /// each once; and their dwords as the shader gives them.
    pub(crate) halves: Vec<u32>,
    pub(crate) half_dwords: Vec<u32>,
    /// The entries whose dword the shader takes as a view's slot alone
    /// (`slot_views`), as bits (entry k is bit k % 64 of word k / 64);
    /// `every_slot`: every entry of the table. At the others a buffer
    /// view's bytes may be named by their place.
    pub(crate) slot_bits: Vec<u64>,
    /// The constant views in the table the shader reads (`constant_reads`):
    /// dword of the view, end of its reads at fixed offsets, reads at
    /// computed ones. Diagnostics builds.
    #[cfg(feature = "diagnostics")]
    pub(crate) constant_reads: Vec<(u32, u32, u32)>,
}

/// Programs with a table buffer they read past its end by design, counting on the zeros the
/// console gives there: the program, the table and its entry. The entry is bound as a view of
/// its own (as the translation's `slot_views` are), which ends where the title's does, never
/// named by its bytes' place in the heap view, which does not end there.
///
/// PS_GaussianSeparableHorizontalRGBA and PS_GaussianSeparableVerticalRGBA, which blur a
/// character's make-up: t78 holds pairs of an offset and a weight, 8 bytes each, and the loop
/// runs over the count in the constants, which may be larger than the pairs there are. The
/// bytes behind them were taken as weights, and the make-up spread over the whole face.
///
/// This is here and not in the translation because the translated code is the same either way
/// (both forms of the word are read): nothing is translated or compiled again for it.
const ENDED_VIEWS: [(u64, u8, u32); 2] = [
    (0xfd67_a8f1_ed9d_bd52, 0, 0),
    (0x99c7_7b68_6a2d_332c, 0, 0),
];

/// The [`ENDED_VIEWS`] of `program`, as `slot_views` names them.
pub(super) fn ended_views(program: u64) -> Option<(u8, u32)> {
    ENDED_VIEWS.iter().find(|e| e.0 == program).map(|e| (e.1, e.2))
}

/// Whether the records of [`ended_entries`] get views with an end: on unless
/// `XIAOHU_HIT_RECORD_ENDS=0`.
fn hit_record_ends() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| xiaohu_core::switch::asked("XIAOHU_HIT_RECORD_ENDS").unwrap_or(true));
    *ON
}

/// The table entries (root parameter, entry) whose reads may pass the end of the title's view
/// and rely on the zeros the console gives there. A buffer view named by its bytes' place has no
/// end (`xiaohu_shader::emit::BYTES_IN_HEAP`): such a read would return whatever memory follows.
///
/// They are the 64-byte records of the programs that look up what a ray hit: an object drawn in
/// a batch reads its paint there by its number in the batch, and where the batch has no paint of
/// its own the title binds one record, so that every object but the first reads past it. The
/// programs are known by the two lists of the scene's records that only they read, of 68 and of
/// 116 bytes each.
fn ended_entries(table_used: &[xiaohu_shader::UsedResource]) -> Vec<(u8, u32)> {
    let records = |stride| {
        table_used.iter().filter(move |u| u.kind == xiaohu_shader::ResourceType::Srv && u.stride == stride)
    };
    if records(68).next().is_none() || records(116).next().is_none() {
        return Vec::new();
    }
    records(64).map(|u| (u.slot, u.table_offset_dwords / 8)).collect()
}

impl Plan {
    #[cfg(test)]
    pub(crate) fn of(t: &Translated, meta: &super::NativeMeta) -> Plan {
        Self::with_ended(t, meta, None)
    }

    /// The plan of `t`, with `ended` among the table entries its translation takes as a view's
    /// slot alone ([`ended_views`]).
    pub(crate) fn with_ended(t: &Translated, meta: &super::NativeMeta, ended: Option<(u8, u32)>) -> Plan {
        use xiaohu_shader::RootType;
        use xiaohu_shader::emit::{
            SLOT_MEMORY, SLOT_STRIDES, SLOT_TABLES, USER_GROUP_BASE, USER_MEMORY_BASE,
            USER_PROMOTED_SHIFTS, USER_QUAD_MASK, USER_TABLE_WORD, USER_VIEW_BIAS, USER_ZERO,
            sites,
        };
        let host = &t.host;
        let mut biased = [0u64; 4];
        for u in host.user_data.iter().filter(|u| u.root == RootType::Other(USER_VIEW_BIAS)) {
            biased[usize::from(u.slot / 64)] |= 1 << (u.slot % 64);
        }
        let mut structure_user = [None; sites::RTAS_VIEWS as usize];
        for (k, user) in structure_user.iter_mut().enumerate() {
            *user = host
                .user_data
                .iter()
                .find(|u| u.root == RootType::Other(sites::USER_RTAS + k as u32))
                .map(|u| (u.slot, u.dword));
        }
        let is_promoted_cbv = |slot: u8, table_dword: u32| {
            !host.promoted_cbvs.is_empty()
                && host
                    .promoted_cbvs
                    .iter()
                    .any(|c| c.table_slot == slot && c.table_dword == table_dword)
        };
        let is_promoted_srv = |slot: u8, table_dword: u32| {
            !host.promoted_srvs.is_empty()
                && host
                    .promoted_srvs
                    .iter()
                    .any(|s| s.table_slot == slot && s.table_dword == table_dword)
        };
        let table_used: Vec<_> = meta
            .used
            .iter()
            .filter(|u| {
                u.root == RootType::Table
                    && !(u.kind == xiaohu_shader::ResourceType::Cbv
                        && is_promoted_cbv(u.slot, u.table_offset_dwords))
                    && !(u.kind == xiaohu_shader::ResourceType::Srv
                        && is_promoted_srv(u.slot, u.table_offset_dwords))
            })
            .copied()
            .collect();
        let hit_ended = if hit_record_ends() { ended_entries(&table_used) } else { Vec::new() };
        let words = host.user_data.iter().any(|u| u.root == RootType::Other(USER_TABLE_WORD));
        let mut slots: Vec<u8> = host
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Table || u.root == RootType::Other(USER_TABLE_WORD))
            .map(|u| u.slot)
            .chain(table_used.iter().map(|u| u.slot))
            .collect();
        slots.sort_unstable();
        slots.dedup();
        // Lists also for a program that reads some of their words only
        // from its user data (`USER_TABLE_WORD`): building them is what
        // makes the views they name readable and what the words come from.
        let lists = host.root_srvs.contains(&SLOT_TABLES) || words;
        let packed_shifts = !t.replaced && host.packed_shifts;
        let tables: Vec<TablePlan> = slots
            .into_iter()
            .map(|slot| {
                let used: Vec<_> = table_used.iter().filter(|u| u.slot == slot).copied().collect();
                let mut named = Vec::new();
                for u in &used {
                    let k = (u.table_offset_dwords / 8) as usize;
                    if named.len() <= k {
                        named.resize(k + 1, None);
                    }
                    named[k].get_or_insert(u.kind);
                }
                let mut named_bits = vec![0u64; named.len().div_ceil(64)];
                for (k, _) in named.iter().enumerate().filter(|(_, kind)| kind.is_some()) {
                    named_bits[k / 64] |= 1 << (k % 64);
                }
                let half_dwords: Vec<u32> = host.half_views.iter().filter(|h| h.0 == slot).map(|h| h.1).collect();
                let mut halves: Vec<u32> = half_dwords.iter().map(|d| d / 8).collect();
                halves.sort_unstable();
                halves.dedup();
                let slot_bits = {
                    let mut bits = Vec::new();
                    let views = host.slot_views.iter().chain(&ended).chain(&hit_ended);
                    for v in views.filter(|v| v.0 == slot && v.1 != xiaohu_shader::emit::EVERY_ENTRY) {
                        let at = v.1 as usize / 64;
                        if bits.len() <= at {
                            bits.resize(at + 1, 0u64);
                        }
                        bits[at] |= 1 << (v.1 % 64);
                    }
                    bits
                };
                let every_slot = host.slot_views.contains(&(slot, xiaohu_shader::emit::EVERY_ENTRY));
                let has_slot_views = every_slot || !slot_bits.is_empty();
                let slot0 = if every_slot { !0u64 } else { slot_bits.first().copied().unwrap_or(0) };
                let named0 = named_bits.first().copied().unwrap_or(0);
                let slot_and_named_mask0 = slot0 & named0;
                TablePlan {
                    named_bits0: named0,
                    slot_and_named_mask0,
                    slot,
                    every_slot,
                    has_slot_views,
                    used,
                    named,
                    named_bits,
                    indexed: host.root_indexed_views.iter().filter(|v| v.table_slot == slot).copied().collect(),
                    halves,
                    half_dwords,
                    slot_bits,
                    #[cfg(feature = "diagnostics")]
                    constant_reads: host
                        .constant_reads
                        .iter()
                        .filter(|r| r.0 == slot)
                        .map(|&(_, dword, end, computed)| (dword, end, computed))
                        .collect(),
                }
            })
            .collect();
        let user_data_ops: Vec<UserDataOp> = host
            .user_data
            .iter()
            .map(|u| {
                let index = u.index as u16;
                match u.root {
                    RootType::Other(USER_VIEW_BIAS) => UserDataOp::ViewBias { index, slot: u.slot },
                    RootType::Other(USER_QUAD_MASK) => UserDataOp::QuadMask { index },
                    RootType::Other(USER_MEMORY_BASE) => UserDataOp::MemoryBase { index },
                    RootType::Other(USER_PROMOTED_SHIFTS) => UserDataOp::PromotedShifts { index },
                    RootType::Other(USER_TABLE_WORD) => {
                        UserDataOp::TableWord { index, slot: u.slot, dword: u.dword }
                    }
                    RootType::Other(USER_GROUP_BASE | USER_ZERO) => UserDataOp::Zero { index },
                    RootType::Other(kind)
                        if kind == sites::USER_RTAS_HEAP
                            || kind.wrapping_sub(sites::USER_RTAS) < u32::from(sites::RTAS_VIEWS) =>
                    {
                        UserDataOp::Zero { index }
                    }
                    RootType::Other(kind) => {
                        UserDataOp::HostWord { index, kind, slot: u.slot, dword: u.dword }
                    }
                    RootType::Table => {
                        if lists
                            && let Some(ti) = tables.iter().position(|tp| tp.slot == u.slot)
                            && let Ok(table_idx) = u16::try_from(ti)
                        {
                            UserDataOp::TableListed { index, slot: u.slot, table_idx }
                        } else {
                            UserDataOp::TableOffset { index, slot: u.slot }
                        }
                    }
                    RootType::Constants if u.dword <= u32::from(u16::MAX) => {
                        UserDataOp::Constant { index, slot: u.slot, dword: u.dword as u16 }
                    }
                    root => UserDataOp::OtherRoot { index, slot: u.slot, root, dword: u.dword },
                }
            })
            .collect();
        let user_data_ops_runs = coalesce_user_data_ops(&user_data_ops);
        Plan {
            lists,
            packed_shifts,
            words,
            memory: host.root_srvs.contains(&SLOT_MEMORY),
            structures: host.root_srvs.iter().any(|&s| sites::is_rtas_slot(s)),
            has_strides: host.root_srvs.contains(&SLOT_STRIDES),
            stores: meta.stores,
            stores_by_address: meta.stores_by_address,
            stores_images: meta.stores_images || t.replaced,
            picks_views: meta.picks_views,
            has_half_views: !host.half_views.is_empty(),
            replaced: t.replaced,
            biased,
            structure_user,
            table_used,
            tables,
            user_data_ops,
            user_data_ops_runs,
        }
    }

    /// Whether a texture it stores into may be one its bind does not name: a
    /// view picked by an index the code computes or by a root constant, or
    /// taken from the title's memory.
    pub(crate) fn stores_unseen(&self) -> bool {
        self.has_strides || self.memory || !self.lists || self.tables.iter().any(|t| t.every_slot || !t.indexed.is_empty())
    }

    /// The same for the twins of depth textures, where also a texture taken from
    /// the heap itself counts. What a program takes there it mostly reads, and
    /// nothing here tells the two apart: it counts as written.
    pub(crate) fn stores_images_unseen(&self) -> bool {
        self.stores_images && (self.picks_views || self.stores_unseen())
    }

    /// Whether the shader adds the early bytes of root SRV `slot`'s raw view.
    pub(crate) fn biased(&self, slot: u8) -> bool {
        self.biased[usize::from(slot / 64)] & 1 << (slot % 64) != 0
    }
}

/// Coalesces contiguous `UserDataOp::Constant` entries (same `slot`, consecutive
/// `index` and `dword`) into `UserDataOp::ConstantRun` (`XIAOHU_USER_DATA_RUNS`).
pub(crate) fn coalesce_user_data_ops(ops: &[UserDataOp]) -> Vec<UserDataOp> {
    let mut out = Vec::with_capacity(ops.len());
    for &op in ops {
        if let UserDataOp::Constant { index, slot, dword } = op {
            match out.last_mut() {
                Some(last @ UserDataOp::Constant { .. }) => {
                    let UserDataOp::Constant {
                        index: i0,
                        slot: s0,
                        dword: d0,
                    } = *last
                    else {
                        unreachable!()
                    };
                    if s0 == slot
                        && i0.checked_add(1) == Some(index)
                        && d0.checked_add(1) == Some(dword)
                    {
                        *last = UserDataOp::ConstantRun {
                            index: i0,
                            slot,
                            dword: d0,
                            count: 2,
                        };
                        continue;
                    }
                }
                Some(UserDataOp::ConstantRun {
                    index: i0,
                    slot: s0,
                    dword: d0,
                    count,
                }) if *s0 == slot
                    && i0.checked_add(*count) == Some(index)
                    && d0.checked_add(*count) == Some(dword)
                    && *count < u16::MAX =>
                {
                    *count += 1;
                    continue;
                }
                _ => {}
            }
        }
        out.push(op);
    }
    out
}

impl Stage {
    pub(crate) fn translated(&self) -> &Translated {
        if self.lean {
            return self
                .shader
                .lean_translated(self.quad)
                .expect("lean translation was cached before pipeline construction");
        }
        if self.fallback {
            return self
                .shader
                .translate_unreplaced(self.quad)
                .expect("fallback translation was cached before pipeline construction");
        }
        if self.quad { self.shader.quad_translated() } else { self.shader.translated() }
            .expect("host pipelines are made from translated shaders")
    }

    pub(crate) fn meta(&self) -> &super::NativeMeta {
        self.shader.native_meta()
    }

    /// A compute stage of a program translated to `host`, with these root
    /// constant buffer views (title root parameter, ours) and nothing else.
    #[cfg(test)]
    pub(crate) fn for_test(mut host: xiaohu_shader::emit::HostShader, root_cbvs: Vec<(u8, u32)>) -> Stage {
        let translated = Translated {
            code: super::Code::take(&mut host),
            host,
            replaced: false,
            plan: std::sync::OnceLock::new(),
        };
        let shader = Shader::for_test("compute", "00000000000000d8", translated, None);
        let plan = shader.translated().expect("given above").plan(&shader);
        Stage {
            shader,
            user_data: None,
            root_cbvs,
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            walks_listed: false,
            heap_structures: false,
            quad: false,
            fallback: false,
            lean: false,
            plan,
        }
    }

    /// Its host code (DXIL), made again if `super::evict_dxil` let it go.
    #[cfg(test)]
    pub(crate) fn dxil(&self) -> Result<Arc<[u8]>, String> {
        self.shader.dxil(self.translated(), self.quad, self.lean)
    }
}

/// A pipeline the host refused is made again without its shader
/// replacements only on a device that is still there and when a stage ran one.
fn should_retry_without_replacement(device_healthy: bool, any_replaced: bool) -> bool {
    device_healthy && any_replaced
}

fn translation(s: &Shader, quad: bool) -> Option<&Translated> {
    if quad { s.quad_translated() } else { s.translated() }
}

/// Raw graphics fields kept to format [`HostPipeline::state_str`] lazily on
/// demand instead of allocating 3 `String`s on every compiled pipeline.
#[derive(Clone, Copy)]
struct StateSummary {
    depth: D3D12_DEPTH_STENCIL_DESC,
    rasterizer: D3D12_RASTERIZER_DESC,
    blend0: D3D12_RENDER_TARGET_BLEND_DESC,
    depth_bounds: bool,
}

impl StateSummary {
    fn format(&self) -> String {
        let (d, r, b) = (&self.depth, &self.rasterizer, &self.blend0);
        let face = |f: &D3D12_DEPTH_STENCILOP_DESC| {
            format!(
                "fail {} depth-fail {} pass {} func {}",
                f.StencilFailOp.0, f.StencilDepthFailOp.0, f.StencilPassOp.0, f.StencilFunc.0
            )
        };
        let bounds = if self.depth_bounds { " bounds true" } else { "" };
        format!(
            "depth {} write {} func {}{bounds}; stencil {} read {:#x} write {:#x} front [{}] back [{}]; cull {} front-ccw {}; blend {} src {} dst {} op {} mask {:#x}",
            d.DepthEnable.as_bool(),
            d.DepthWriteMask.0,
            d.DepthFunc.0,
            d.StencilEnable.as_bool(),
            d.StencilReadMask,
            d.StencilWriteMask,
            face(&d.FrontFace),
            face(&d.BackFace),
            r.CullMode.0,
            r.FrontCounterClockwise.as_bool(),
            b.BlendEnable.as_bool(),
            b.SrcBlend.0,
            b.DestBlend.0,
            b.BlendOp.0,
            b.RenderTargetWriteMask
        )
    }
}

/// Shared COM handle for deduplicating identical `ID3D12PipelineState` objects
/// across distinct title `Pending` keys that compile to the same `blob_key`
/// (`XIAOHU_PIPELINE_DEDUP` / `XIAOHU_PIPELINE_LRU_CAP`).
pub(crate) struct SharedPso(ID3D12PipelineState);

// SAFETY: `ID3D12PipelineState` is immutable and free-threaded after creation.
unsafe impl Send for SharedPso {}
// SAFETY: as above.
unsafe impl Sync for SharedPso {}

static PSO_DEDUP_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Number of `HostPipeline` constructions that reused an already-live
/// `ID3D12PipelineState` via `blob_key` deduplication.
pub(crate) fn pso_dedup_hits() -> u64 {
    PSO_DEDUP_HITS.load(std::sync::atomic::Ordering::Relaxed)
}

fn shared_pso_shards() -> &'static [std::sync::RwLock<std::collections::HashMap<(usize, [u8; 16]), std::sync::Weak<SharedPso>>>; 16] {
    use std::collections::HashMap;
    use std::sync::{OnceLock, RwLock, Weak};
    static SHARDS: OnceLock<[RwLock<HashMap<(usize, [u8; 16]), Weak<SharedPso>>>; 16]> = OnceLock::new();
    SHARDS.get_or_init(|| std::array::from_fn(|_| RwLock::new(HashMap::new())))
}

fn shared_pso_get(device_raw: usize, blob_key: [u8; 16]) -> Option<Arc<SharedPso>> {
    let shard = &shared_pso_shards()[blob_key[0] as usize & 15];
    let map = shard.read().unwrap_or_else(|e| e.into_inner());
    map.get(&(device_raw, blob_key)).and_then(std::sync::Weak::upgrade)
}

fn shared_pso_insert(
    device_raw: usize,
    blob_key: [u8; 16],
    pso: ID3D12PipelineState,
) -> (Arc<SharedPso>, bool) {
    let shard = &shared_pso_shards()[blob_key[0] as usize & 15];
    let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = map.get(&(device_raw, blob_key)).and_then(std::sync::Weak::upgrade) {
        return (existing, true);
    }
    // Periodically prune dead weak entries so the dedup table stays compact under LRU churn.
    if map.len() > 256 && map.len().is_multiple_of(128) {
        map.retain(|_, w| w.strong_count() > 0);
    }
    let arc = Arc::new(SharedPso(pso));
    map.insert((device_raw, blob_key), Arc::downgrade(&arc));
    (arc, false)
}

/// Borrowed (legacy `OnceLock` fast path) or ref-counted (`Arc`, when
/// evictable LRU mode is active) handle to a live [`HostPipeline`].
pub(crate) enum HostPipelineRef<'a> {
    Borrowed(&'a HostPipeline),
    Owned(Arc<HostPipeline>),
}

impl std::ops::Deref for HostPipelineRef<'_> {
    type Target = HostPipeline;
    #[inline(always)]
    fn deref(&self) -> &HostPipeline {
        match self {
            Self::Borrowed(p) => p,
            Self::Owned(p) => p,
        }
    }
}

/// Static compute/mesh dispatch metadata precomputed once when a [`HostPipeline`]
/// is constructed (`XIAOHU_PIPELINE_STATIC_META`), eliminating per-call TLS
/// cache hashes, shader-hash scans, and stage loops in `dispatch` and
/// `execute_indirect_with_sig`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StaticDispatchMeta {
    pub(crate) is_rt_shadow: bool,
    pub(crate) ambient_role: Option<crate::ambient::Role>,
    pub(crate) group_base: Option<(u32, u32)>,
    pub(crate) bounded_indirect: Option<crate::indirect::Bound>,
    pub(crate) tess_domain_mesh: bool,
    pub(crate) needs_exposure_check: bool,
    pub(crate) window_mask: bool,
    /// Each draw waits for the one before it ([`drawn_in_turn`]).
    pub(crate) in_turn: bool,
    pub(crate) hair_resolve: bool,
    /// The title's lights, counted for the log (`crate::picturewatch`).
    pub(crate) lights: Option<crate::picturewatch::Lights>,
}

impl StaticDispatchMeta {
    pub(crate) fn of(compute: bool, mesh: bool, stages: &[Stage]) -> Self {
        let first_compute = stages.first().filter(|_| compute);
        let group_base = first_compute.and_then(|stage| {
            let (param, _) = stage.user_data?;
            let base = xiaohu_shader::RootType::Other(xiaohu_shader::emit::USER_GROUP_BASE);
            let word = stage.translated().host.user_data.iter().find(|u| u.root == base)?;
            Some((param, word.index))
        });
        let (is_rt_shadow, ambient_role, bounded_indirect, hair_resolve) = match first_compute {
            Some(stage) => (
                crate::ambient::is_rt_shadow_hash(&stage.shader.hash),
                crate::ambient::role_by_hash(&stage.shader.hash),
                group_base.and_then(|_| crate::indirect::bounded(stage.shader.hash.as_str())),
                crate::hairtables::is_hair_resolve(&stage.shader.hash),
            ),
            None => (false, None, None, false),
        };
        let tess_domain_mesh = mesh && stages.iter().any(|s| s.shader.is_tess_domain_mesh());
        let needs_exposure_check = compute
            && stages.iter().any(|s| {
                s.shader.hash.eq_ignore_ascii_case(crate::barriers::EXPOSURE_SUMS)
                    || s.shader.hash.eq_ignore_ascii_case(crate::barriers::EXPOSURE_METERS)
            });
        let window_mask = !compute
            && stages
                .iter()
                .any(|s| s.shader.stage == "pixel" && s.shader.hash == "a09dcf112c9345a7");
        let lights = stages
            .iter()
            .filter(|_| !compute && !mesh)
            .find_map(|s| crate::picturewatch::Lights::of(s.shader.stage, &s.shader.hash));
        Self {
            is_rt_shadow,
            ambient_role,
            group_base,
            bounded_indirect,
            tess_domain_mesh,
            needs_exposure_check,
            window_mask,
            in_turn: mesh
                && stages.first().is_some_and(|s| drawn_in_turn(&s.shader.hash, crate::perf_flags::mesh_order())),
            hair_resolve,
            lights,
        }
    }
}

/// Serializes the first `SetPipelineState` call of each host PSO across
/// threads so concurrent deferred/recording threads cannot trigger a driver
/// race inside `nvwgf2umx.dll` on first bind.
///
/// Opt-in, default OFF (`XIAOHU_PSO_FIRST_BIND_LOCK=1` /
/// `VICTORY_PSO_FIRST_BIND_LOCK=1`). Kept opt-in because holding a 64-stripe
/// lock across a background `warm_mesh` first-bind can stall an unrelated PSO's
/// first bind on a recording thread if their pointers share a stripe, and the
/// underlying race is specific to NVIDIA's driver. When enabled, after a PSO's
/// first bind finishes, every subsequent bind checks a single `Acquire` load
/// with no mutex and no atomic RMW.
#[derive(Default)]
pub(crate) struct FirstBind(AtomicBool);

const FIRST_BIND_STRIPES: usize = 64;

static FIRST_BIND_LOCKS: [Mutex<()>; FIRST_BIND_STRIPES] =
    [const { Mutex::new(()) }; FIRST_BIND_STRIPES];
static FIRST_BIND_SERIALIZED: AtomicU64 = AtomicU64::new(0);
static FIRST_BIND_CONTENDED: AtomicU64 = AtomicU64::new(0);
/// True while the background thread of `XIAOHU_ENTRY_BINDS` and
/// `XIAOHU_ENTRY_BINDS_COMPUTE` is active so its
/// dummy first `SetPipelineState` calls cannot race a title recording thread
/// on the same PSO, without leaving first-bind locking on during steady play.
static ENTRY_BINDS_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Keeps [`ENTRY_BINDS_ACTIVE`] raised for the lifetime of the background
/// `XIAOHU_ENTRY_BINDS` pass.
pub(super) struct EntryBindsGuard;

impl EntryBindsGuard {
    pub(super) fn enter() -> Self {
        ENTRY_BINDS_ACTIVE.store(true, Ordering::Release);
        Self
    }
}

impl Drop for EntryBindsGuard {
    fn drop(&mut self) {
        ENTRY_BINDS_ACTIVE.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindLockMode {
    Off,
    DuringEntryBinds,
    Always,
}

const fn bind_lock_mode_of(explicit: bool, entry_binds: bool) -> BindLockMode {
    if explicit {
        BindLockMode::Always
    } else if entry_binds {
        BindLockMode::DuringEntryBinds
    } else {
        BindLockMode::Off
    }
}

fn parse_first_bind_lock(primary: Option<&str>, alias: Option<&str>) -> bool {
    let raw = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    raw.is_some_and(|v| {
        let v = v.trim_matches('"').trim();
        ["1", "on", "true", "yes"]
            .iter()
            .any(|on| v.eq_ignore_ascii_case(on))
    })
}

fn first_bind_lock_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let p = std::env::var("XIAOHU_PSO_FIRST_BIND_LOCK").ok();
        let a = std::env::var("VICTORY_PSO_FIRST_BIND_LOCK").ok();
        parse_first_bind_lock(p.as_deref(), a.as_deref())
    })
}

#[inline]
fn bind_lock_mode() -> BindLockMode {
    static MODE: OnceLock<BindLockMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        bind_lock_mode_of(
            first_bind_lock_enabled(),
            crate::perf_flags::entry_binds() || crate::perf_flags::entry_binds_compute(),
        )
    })
}

#[inline]
fn first_bind_lock_active() -> bool {
    match bind_lock_mode() {
        BindLockMode::Off => false,
        BindLockMode::Always => true,
        BindLockMode::DuringEntryBinds => ENTRY_BINDS_ACTIVE.load(Ordering::Acquire),
    }
}

fn first_bind_stripe(key: usize) -> usize {
    let mixed = ((key as u64) >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((mixed >> 58) as usize) & (FIRST_BIND_STRIPES - 1)
}

impl FirstBind {
    /// Runs `bind` under the PSO's stripe lock until its first bind completes
    /// (when `XIAOHU_PSO_FIRST_BIND_LOCK=1`, or while `XIAOHU_ENTRY_BINDS` is
    /// actively binding in the background), then locklessly on all subsequent
    /// binds. When both are off, runs `bind` directly without touching per-PSO
    /// atomic state.
    #[inline]
    pub(crate) fn run<R>(&self, key: usize, bind: impl FnOnce() -> R) -> R {
        if !first_bind_lock_active() || self.0.load(Ordering::Acquire) {
            return bind();
        }
        self.run_slow(key, bind)
    }

    #[cfg(test)]
    pub(crate) fn run_when_enabled<R>(&self, key: usize, bind: impl FnOnce() -> R) -> R {
        if self.0.load(Ordering::Acquire) {
            return bind();
        }
        self.run_slow(key, bind)
    }

    #[cold]
    fn run_slow<R>(&self, key: usize, bind: impl FnOnce() -> R) -> R {
        let stripe = &FIRST_BIND_LOCKS[first_bind_stripe(key)];
        let guard = match stripe.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::WouldBlock) => {
                FIRST_BIND_CONTENDED.fetch_add(1, Ordering::Relaxed);
                stripe.lock().unwrap_or_else(|e| e.into_inner())
            }
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        };
        if self.0.load(Ordering::Acquire) {
            drop(guard);
            return bind();
        }
        let out = bind();
        self.0.store(true, Ordering::Release);
        FIRST_BIND_SERIALIZED.fetch_add(1, Ordering::Relaxed);
        drop(guard);
        out
    }

    #[cfg(test)]
    pub(crate) fn done(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

fn serialize_pso_bind_if<R>(active: bool, key: usize, bind: impl FnOnce() -> R) -> R {
    if !active {
        return bind();
    }
    let stripe = &FIRST_BIND_LOCKS[first_bind_stripe(key)];
    let _guard = match stripe.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::WouldBlock) => {
            FIRST_BIND_CONTENDED.fetch_add(1, Ordering::Relaxed);
            stripe.lock().unwrap_or_else(|e| e.into_inner())
        }
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
    };
    bind()
}

/// Runs `bind` under the stripe lock for `key` (when `XIAOHU_PSO_FIRST_BIND_LOCK`
/// is active, or while `XIAOHU_ENTRY_BINDS` is running), used by off-path
/// pre-warmers that hold a cloned `ID3D12PipelineState` without a reference to
/// its owning [`HostPipeline`].
pub(crate) fn serialize_pso_bind<R>(key: usize, bind: impl FnOnce() -> R) -> R {
    serialize_pso_bind_if(first_bind_lock_active(), key, bind)
}

/// Emits one INFO line summarizing `XIAOHU_PSO_FIRST_BIND_LOCK` status and
/// first-bind serialization counts once per run when enabled.
pub(crate) fn log_first_bind_once() {
    if !first_bind_lock_enabled() {
        return;
    }
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::info!(
        enabled = true,
        first_binds = FIRST_BIND_SERIALIZED.load(Ordering::Relaxed),
        contended = FIRST_BIND_CONTENDED.load(Ordering::Relaxed),
        "pipelines (XIAOHU_PSO_FIRST_BIND_LOCK): per-PSO first SetPipelineState serialization"
    );
}

/// Opt-in switch for marking list-scratch table SRV ranges
/// `DATA_STATIC_WHILE_SET_AT_EXECUTE` (`XIAOHU_STATIC_SCRATCH_SRV`, default OFF).
pub(super) fn static_scratch_srv() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        xiaohu_core::switch::on_either("XIAOHU_STATIC_SCRATCH_SRV", "VICTORY_STATIC_SCRATCH_SRV")
    })
}

pub(crate) struct HostPipeline {
    pub(crate) pair_shader_ok: bool,
    /// A compute pipeline (else graphics).
    pub(crate) compute: bool,
    /// A mesh pipeline (graphics without vertex input).
    pub(crate) mesh: bool,
    /// Precomputed immutable compute/mesh dispatch metadata.
    pub(crate) static_meta: StaticDispatchMeta,
    pub(crate) pso: ID3D12PipelineState,
    /// Serializes concurrent first `SetPipelineState` calls for this PSO.
    pub(crate) first_bind: FirstBind,
    /// Keeps the `blob_key`-deduplicated `SharedPso` alive while this
    /// `HostPipeline` is resident (`None` when dedup is off).
    _shared_pso: Option<Arc<SharedPso>>,
    pub(crate) root: ID3D12RootSignature,
    /// Vertex, then pixel stage, or the compute stage.
    pub(crate) stages: Vec<Stage>,
    /// Immutable record-time classification of the first final bound stage.
    pub(crate) first_stage_facts: Option<crate::indirect::FirstStageFacts>,
    /// The vertex buffer slots it reads (bit per slot).
    pub(crate) slots: u32,
    pub(crate) inputs: Vec<Input>,
    /// Has the geometry stage that completes the console's rectangles
    /// (`xiaohu_shader::emit::rect_list_gs`): its rectangle draws go out
    /// as the title gives them, three vertices a rectangle.
    pub(crate) rects: bool,
    /// Its shaders, for reports of slow submissions.
    pub(crate) name: std::sync::Arc<str>,
    /// Lazily formatted depth, stencil, cull and blend summary (empty for compute/mesh).
    state_info: Option<StateSummary>,
    state_cache: std::sync::OnceLock<String>,
    /// The title's sample count and sample mask for it (1 and all enabled for
    /// compute): what the quad sample mask is compared with
    /// (`crate::draw::State::quad_class`).
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    /// A quad mask variant (`super::quad_pipeline`) of a title pipeline with
    /// no pixel stage, which it was given (`super::quad_mask_stage`).
    pub(crate) quad_stage: bool,
    /// What the card's time spent in it goes under (`crate::cardzones::pipeline`): made at its
    /// first mark and kept for the run.
    pub(crate) card_name: std::sync::OnceLock<&'static str>,
    /// Representative program metadata for `XIAOHU_CARD_TIMES=full` per-phase
    /// reporting (`crate::cardzones::pipeline_program`), filled lazily on first
    /// mark only when `XIAOHU_CARD_TIMES=full`.
    pub(crate) card_program: std::sync::OnceLock<Option<crate::cardzones::ProgramTag>>,
    /// Telemetry: true for mesh pipelines made by a background worker during play
    /// until their first real `SetPipelineState` on a recording thread. With
    /// `XIAOHU_HITCH_EXPLAIN` for pipelines of every kind, whenever made.
    pub(crate) first_mesh_bind_pending: std::sync::atomic::AtomicBool,
    /// Telemetry: true for mesh pipelines made by a background worker during play
    /// until their first real mesh dispatch (`DispatchMesh` / indirect mesh) on a
    /// recording thread.
    pub(crate) first_mesh_draw_pending: std::sync::atomic::AtomicBool,
    /// Optional runtime compute root-constant specialization state
    /// (`XIAOHU_COMPUTE_SPEC`, `None` when off or ineligible).
    pub(crate) compute_spec: Option<Arc<super::spec::ComputeSpec>>,
    /// 1-based ID in `crate::devloss` for lock-free last-16 bind tracking.
    pub(crate) bind_id: u32,
    /// When it was made and how often bound, for the hitch explainer.
    pub(crate) watch: crate::bind_watch::Mark,
}

fn register_devloss_pipeline(stages: &[Stage], compute: bool, mesh: bool) -> u32 {
    let primary_stage = if compute {
        crate::devloss::StageKind::Cs
    } else if mesh {
        crate::devloss::StageKind::Ms
    } else {
        crate::devloss::StageKind::Vs
    };
    let primary_hash = stages
        .iter()
        .find(|s| {
            if compute {
                s.shader.stage == "compute"
            } else if mesh {
                s.shader.stage == "mesh"
            } else {
                s.shader.stage == "vertex"
            }
        })
        .or_else(|| stages.first())
        .map_or(0, |s| s.shader.hash_u64);
    let secondary_hash = if compute {
        0
    } else {
        stages
            .iter()
            .find(|s| s.shader.stage == "pixel")
            .map_or(0, |s| s.shader.hash_u64)
    };
    let replaced = stages
        .iter()
        .any(|s| !s.fallback && s.shader.translated().is_some_and(|t| t.replaced));
    crate::devloss::register_pipeline(crate::devloss::PipelineEntry {
        primary_hash,
        secondary_hash,
        primary_stage,
        replaced,
    })
}

impl HostPipeline {
    pub(crate) fn mark_first_mesh_pending(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        self.first_mesh_bind_pending.store(true, Relaxed);
        self.first_mesh_draw_pending.store(true, Relaxed);
    }

    pub(crate) fn mark_first_mesh_bind_pending(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        self.first_mesh_bind_pending.store(true, Relaxed);
    }

    pub(crate) fn state_str(&self) -> &str {
        let Some(info) = self.state_info else {
            return "";
        };
        self.state_cache.get_or_init(|| info.format()).as_str()
    }

    #[cfg(all(test, feature = "diagnostics"))]
    pub(super) fn for_compute_test(
        pso: ID3D12PipelineState,
        root: ID3D12RootSignature,
        shader: Arc<Shader>,
        name: &str,
    ) -> Self {
        let plan = Arc::new(Plan {
            lists: false,
            words: false,
            packed_shifts: false,
            memory: false,
            structures: false,
            has_strides: false,
            stores: true,
            stores_by_address: false,
            stores_images: false,
            picks_views: false,
            has_half_views: false,
            replaced: false,
            biased: [0; 4],
            structure_user: [None; xiaohu_shader::emit::sites::RTAS_VIEWS as usize],
            table_used: Vec::new(),
            tables: Vec::new(),
            user_data_ops: Vec::new(),
            user_data_ops_runs: Vec::new(),
        });
        let stages = vec![Stage {
            shader,
            user_data: None,
            root_cbvs: Vec::new(),
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            walks_listed: false,
            heap_structures: false,
            quad: false,
            fallback: false,
            lean: false,
            plan,
        }];
        let static_meta = StaticDispatchMeta::of(true, false, &stages);
        let bind_id = register_devloss_pipeline(&stages, true, false);
        HostPipeline {
            pair_shader_ok: false,
            compute: true,
            mesh: false,
            static_meta,
            pso,
            first_bind: FirstBind::default(),
            _shared_pso: None,
            root,
            first_stage_facts: stages.first().map(crate::indirect::FirstStageFacts::new),
            stages,
            slots: 0,
            inputs: Vec::new(),
            rects: false,
            name: Arc::from(name),
            state_info: None,
            state_cache: std::sync::OnceLock::new(),
            samples: 1,
            sample_mask: u32::MAX,
            quad_stage: false,
            card_name: std::sync::OnceLock::new(),
            card_program: std::sync::OnceLock::new(),
            first_mesh_bind_pending: std::sync::atomic::AtomicBool::new(false),
            first_mesh_draw_pending: std::sync::atomic::AtomicBool::new(false),
            compute_spec: None,
            bind_id,
            watch: crate::bind_watch::Mark::new(),
        }
    }
}

/// How [`with_rect_fallback`] ended.
#[derive(Debug)]
enum Fallback<T> {
    /// Made, with the rectangle geometry stage if the `bool`.
    Made(T, bool),
    /// Its blob is on disk: not made now (`super::blobs::unless_on_disk`),
    /// and not refused.
    PassedOver,
    /// The host refused it.
    Refused(windows::core::Error),
}

/// A graphics pipeline by `make(with_gs)`: with the rectangle geometry
/// stage if `gs`, once more without it (after `retrying`) if the host
/// refused that. A creation `passed_over` says was passed over, the first
/// or the one without the geometry stage, is neither tried again nor
/// refused. The twin of a creation whose compiler crashed
/// (`super::blobs::TWIN_LOST`) is not tried without the stage: the host
/// refused nothing, and its rectangles would be drawn as single triangles.
fn with_rect_fallback<T>(
    gs: bool,
    mut make: impl FnMut(bool) -> windows::core::Result<T>,
    passed_over: impl Fn() -> bool,
    retrying: impl FnOnce(),
) -> Fallback<T> {
    let made = make(gs);
    if made.is_err() && passed_over() {
        return Fallback::PassedOver;
    }
    let (made, gs) = match made {
        Err(ref e) if gs && !super::blobs::device_lost(e.code()) && e.code() != super::blobs::TWIN_LOST => {
            retrying();
            (make(false), false)
        }
        made => (made, gs),
    };
    match made {
        Ok(pso) => Fallback::Made(pso, gs),
        Err(_) if passed_over() => Fallback::PassedOver,
        Err(e) => Fallback::Refused(e),
    }
}
/// Logs a pipeline that gets no host pipeline, once per reason.
fn refuse(reason: &'static str, shaders: &[Arc<Shader>]) -> Option<HostPipeline> {
    static SEEN: std::sync::Mutex<Vec<&str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&reason) {
        seen.push(reason);
        tracing::warn!(?shaders, "host pipeline: none for this pipeline, {reason}");
    }
    None
}

/// Per-stage root parameter indices derived deterministically from the
/// stage's [`Translated`] bindings (cached alongside the root signature).
#[derive(Clone)]
struct StageBindings {
    user_data: Option<(u32, u32)>,
    root_cbvs: Vec<(u8, u32)>,
    promoted_cbvs: Vec<(u8, u32, u32)>,
    promoted_srvs: Vec<(u8, u32, u8, u8, u8, u32)>,
    root_srvs: Vec<(u8, u32)>,
    root_uavs: Vec<(u8, u32)>,
}

/// Cached root signature + serialized blob + stage bindings + pre-hashed
/// BLAKE3 blob-name prefix keyed by the stages' translations so repeated
/// shader pairs across thousands of state permutations skip param/range/sampler
/// building, root-signature hashing, and re-hashing full DXIL bytecodes.
#[derive(Clone)]
struct CachedStageRoot {
    sig: CachedRootSig,
    blob: Arc<[u8]>,
    bindings: Arc<[StageBindings]>,
    /// Reusable BLAKE3 prefix covering `(kind, root_blob, stage_dxils...)`.
    blob_prefix: blake3::Hasher,
    /// True if any static sampler place in `blob` is this run's own (not in
    /// `samplers::TITLE`), so the pipeline must never be recorded in `warm-map.bin`.
    run_own: bool,
}

/// Pipeline kind tag for [`root_for_stages`] prefix caching.
const STAGE_KIND_COMPUTE: u8 = 0;
const STAGE_KIND_GRAPHICS: u8 = 1;
const STAGE_KIND_MESH: u8 = 2;

fn host_is_amd(host: &crate::host::Host) -> bool {
    // The adapter does not change for the process: ask DXGI once, not
    // once per pipeline.
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    *IS_AMD.get_or_init(|| host.is_amd())
}

/// What every pipeline with this stage declares under `XIAOHU_INTEL_SHARED_ROOTS`: the stage's
/// user-data dwords, then these root SRVs and UAVs.
struct SharedRoot {
    words: u32,
    srvs: &'static [u8],
    uavs: &'static [u8],
}

/// The shared root layout of a stage, if all it binds is in it: a program with constant views,
/// static samplers or promoted views of its own keeps a root signature of its own. The largest
/// pair takes 56 dwords and compute 49 (`the_largest_root_signatures_stay_within_their_budget`).
fn shared_root(
    visibility: D3D12_SHADER_VISIBILITY,
    host: &xiaohu_shader::emit::HostShader,
) -> Option<&'static SharedRoot> {
    use crate::rt::{SLOT_INSTANCES, SLOT_POOL};
    use xiaohu_shader::emit::{
        SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES,
        sites::{SLOT_RT_COUNTS, SLOT_RTAS},
    };
    static COMPUTE: SharedRoot = SharedRoot {
        words: 24,
        srvs: &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES, SLOT_MEMORY, 3, SLOT_RTAS, SLOT_RTAS + 1, SLOT_RTAS + 2],
        uavs: &[SLOT_FAULTS, SLOT_INSTANCES, SLOT_INSTANCES + 1, SLOT_RT_COUNTS, SLOT_POOL],
    };
    static VERTEX: SharedRoot =
        SharedRoot { words: 20, srvs: &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES, 2, 3, 0], uavs: &[] };
    static MESH: SharedRoot =
        SharedRoot { words: 20, srvs: &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES, 2, 3], uavs: &[] };
    static PIXEL: SharedRoot =
        SharedRoot { words: 20, srvs: &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES], uavs: &[] };
    let shared = match visibility {
        D3D12_SHADER_VISIBILITY_ALL => &COMPUTE,
        D3D12_SHADER_VISIBILITY_VERTEX => &VERTEX,
        D3D12_SHADER_VISIBILITY_MESH => &MESH,
        D3D12_SHADER_VISIBILITY_PIXEL => &PIXEL,
        _ => return None,
    };
    let own = !host.root_cbvs.is_empty()
        || !host.promoted_cbvs.is_empty()
        || !host.promoted_srvs.is_empty()
        || !host.static_samplers.is_empty()
        || host.user_data_dwords() > shared.words
        || host.root_srvs.iter().any(|s| !shared.srvs.contains(s))
        || host.root_uavs.iter().any(|s| !shared.uavs.contains(s));
    (!own).then_some(shared)
}

/// The shared root layouts of a pipeline's stages: all of them (a compute stage, or a vertex or
/// mesh stage with a pixel stage) or none.
fn shared_roots(
    compute: bool,
    stages: &[(D3D12_SHADER_VISIBILITY, &xiaohu_shader::emit::HostShader)],
) -> Option<Vec<&'static SharedRoot>> {
    if stages.len() != if compute { 1 } else { 2 } {
        return None;
    }
    stages.iter().map(|&(visibility, host)| shared_root(visibility, host)).collect()
}

thread_local! {
    /// The programs this thread makes pipelines of are let go soon ([`with_programs_let_go`]).
    static PROGRAMS_LET_GO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f`, which makes pipelines of programs that are let go after it: what is kept for a
/// program for the whole run ([`root_for_stages`], [`cached_rect_list_gs`]) is read there and
/// not added to, for nothing would ever ask for it again.
pub(super) fn with_programs_let_go<R>(f: impl FnOnce() -> R) -> R {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            PROGRAMS_LET_GO.set(self.0);
        }
    }
    let _back = Back(PROGRAMS_LET_GO.replace(true));
    f()
}

/// The numbers of the first two stages' translations (0: no such stage). Not their addresses:
/// a translation made after one was let go can lie in its place.
fn translation_ids(
    stages: &[(&Arc<Shader>, D3D12_SHADER_VISIBILITY, bool, &Translated)],
) -> (u64, u64) {
    let id = |i: usize| stages.get(i).map_or(0, |s| s.3.code.id());
    (id(0), id(1))
}

fn root_for_stages(
    device: &ID3D12Device,
    stages: &[(&Arc<Shader>, D3D12_SHADER_VISIBILITY, bool, &Translated)],
    leans: &[bool],
    stage_kind: u8,
    is_amd: bool,
    slot_shaders: &[ShaderRef],
) -> windows::core::Result<CachedStageRoot> {
    use std::collections::HashMap;
    use std::sync::{OnceLock, RwLock};
    use windows::core::Interface;

    const SHARDS: usize = 16;
    type StageKey = (usize, u8, u64, u64);
    static STAGE_ROOTS: OnceLock<[RwLock<HashMap<StageKey, CachedStageRoot>>; SHARDS]> =
        OnceLock::new();
    let shards =
        STAGE_ROOTS.get_or_init(|| std::array::from_fn(|_| RwLock::new(HashMap::new())));

    let compute = stage_kind == STAGE_KIND_COMPUTE;
    let (t0, t1) = translation_ids(stages);
    let key: StageKey = (device.as_raw() as usize, stage_kind, t0, t1);
    // (Two stages are often translated one after the other: `t0 ^ t1` would be 1 for most.)
    let shard_idx = (t0 ^ (t1 >> 1) ^ u64::from(stage_kind)) as usize & (SHARDS - 1);
    let shard = &shards[shard_idx];
    if let Some(hit) = shard.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok(hit.clone());
    }

    let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::with_capacity(16);
    // Flat range storage + (param_idx, range_idx) fixups to avoid `Box::new` per range.
    let mut ranges: Vec<D3D12_DESCRIPTOR_RANGE1> = Vec::with_capacity(8);
    let mut range_fixups: Vec<(usize, usize)> = Vec::with_capacity(8);
    let mut samplers: Vec<D3D12_STATIC_SAMPLER_DESC> = Vec::new();
    // Where the driver keeps the static samplers (`super::samplers`).
    let mut places: Vec<u8> = Vec::new();
    let mut bindings: Vec<StageBindings> = Vec::with_capacity(stages.len());

    // Clear any stale thread-local run-own flag before probing static samplers.
    let _ = super::samplers::take_run_own();
    let mut run_own = false;
    // On AMD, place every stage's user-data root constants ahead of all
    // root views so hot per-draw constants stay in the first user-data
    // SGPRs instead of spilling behind another stage's descriptors.
    let user_data = if constants_first(is_amd) {
        let wanted: Vec<(u32, D3D12_SHADER_VISIBILITY)> = stages
            .iter()
            .map(|&(_, visibility, _, translated)| {
                (translated.host.user_data_dwords(), visibility)
            })
            .collect();
        hoist_user_data(&mut params, &wanted)
    } else {
        vec![None; stages.len()]
    };
    let shared = if !is_amd && crate::intelgen::intel_shared_roots() {
        let hosts: Vec<_> = stages.iter().map(|&(_, vis, _, t)| (vis, &t.host)).collect();
        shared_roots(compute, &hosts)
    } else {
        None
    };
    for (k, &(_, visibility, _, translated)) in stages.iter().enumerate() {
        let t = &translated.host;
        let layout = shared.as_ref().map(|s| s[k]);
        // Log only: immediate samplers' secondary bias words (`crate::sampler`).
        crate::sampler::note_immediate(&t.samplers);
        let mut stage_b = StageBindings {
            user_data: user_data[k],
            root_cbvs: Vec::new(),
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
        };
        let dwords = t.user_data_dwords();
        if (dwords > 0 || layout.is_some()) && stage_b.user_data.is_none() {
            // (a shared layout keeps the parameter's place where a program has no user data)
            stage_b.user_data = (dwords > 0).then_some((params.len() as u32, dwords));
            params.push(user_data_param(layout.map_or(dwords, |l| l.words), visibility));
        }
        for (slots, kind, out) in [
            (&t.root_cbvs, D3D12_ROOT_PARAMETER_TYPE_CBV, &mut stage_b.root_cbvs),
            (&t.root_srvs, D3D12_ROOT_PARAMETER_TYPE_SRV, &mut stage_b.root_srvs),
            (&t.root_uavs, D3D12_ROOT_PARAMETER_TYPE_UAV, &mut stage_b.root_uavs),
        ] {
            // The views declared: the program's, or all of its shared layout's. What is bound
            // stays the program's, in its order; the others are never read.
            let declared: &[u8] = match (layout, kind) {
                (Some(l), D3D12_ROOT_PARAMETER_TYPE_SRV) => l.srvs,
                (Some(l), D3D12_ROOT_PARAMETER_TYPE_UAV) => l.uavs,
                _ => slots,
            };
            let first = params.len() as u32;
            out.extend(slots.iter().enumerate().map(|(i, &slot)| {
                let at = match layout {
                    Some(_) => declared.iter().position(|&d| d == slot).unwrap_or(i),
                    None => i,
                };
                (slot, first + at as u32)
            }));
            for &slot in declared {
                let uav = kind == D3D12_ROOT_PARAMETER_TYPE_UAV;
                if tabled(kind, slot) {
                    let static_scratch = !uav
                        && slot == xiaohu_shader::emit::SLOT_TABLES
                        && static_scratch_srv();
                    let range_idx = ranges.len();
                    ranges.push(D3D12_DESCRIPTOR_RANGE1 {
                        RangeType: if uav {
                            D3D12_DESCRIPTOR_RANGE_TYPE_UAV
                        } else {
                            D3D12_DESCRIPTOR_RANGE_TYPE_SRV
                        },
                        NumDescriptors: 1,
                        BaseShaderRegister: u32::from(slot),
                        RegisterSpace: ROOT_CBV_SPACE,
                        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                            | if static_scratch {
                                D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
                            } else {
                                D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
                            },
                        OffsetInDescriptorsFromTableStart: 0,
                    });
                    let param_idx = params.len();
                    range_fixups.push((param_idx, range_idx));
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                                NumDescriptorRanges: 1,
                                pDescriptorRanges: std::ptr::null(),
                            },
                        },
                        ShaderVisibility: visibility,
                    });
                    continue;
                }
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: kind,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                            ShaderRegister: u32::from(slot),
                            RegisterSpace: ROOT_CBV_SPACE,
                            Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                        },
                    },
                    ShaderVisibility: visibility,
                });
            }
        }
        for cbv in &t.promoted_cbvs {
            stage_b
                .promoted_cbvs
                .push((cbv.table_slot, cbv.table_dword / 8, params.len() as u32));
            params.push(D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: u32::from(cbv.reg),
                        RegisterSpace: PROMOTED_SPACE,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                    },
                },
                ShaderVisibility: visibility,
            });
        }
        for srv in &t.promoted_srvs {
            let range_idx = ranges.len();
            ranges.push(D3D12_DESCRIPTOR_RANGE1 {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: 1,
                BaseShaderRegister: u32::from(srv.reg),
                RegisterSpace: PROMOTED_SPACE,
                Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                    | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                OffsetInDescriptorsFromTableStart: 0,
            });
            let param_idx = params.len();
            stage_b.promoted_srvs.push((
                srv.table_slot,
                srv.table_dword / 8,
                srv.dxil_kind,
                srv.elem_type,
                srv.shift_slot,
                param_idx as u32,
            ));
            range_fixups.push((param_idx, range_idx));
            params.push(D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: std::ptr::null(),
                    },
                },
                ShaderVisibility: visibility,
            });
        }
        let (stage_samplers, used_sec_bias) =
            crate::sampler::effective_static_samplers(&t.static_samplers, &t.samplers);
        if used_sec_bias
            && crate::sampler::sec_bias_mode() == crate::sampler::SecBiasMode::Upscaler
        {
            run_own = true;
        }
        if !stage_samplers.is_empty() {
            places.extend(track_root_call(slot_shaders, || {
                super::samplers::places(device, &stage_samplers)
            }));
            if super::samplers::take_run_own() {
                run_own = true;
            }
        }
        for (n, s) in stage_samplers.iter().enumerate() {
            samplers.push(D3D12_STATIC_SAMPLER_DESC {
                Filter: D3D12_FILTER(s.filter as i32),
                AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                MipLODBias: s.mip_lod_bias,
                MaxAnisotropy: s.max_anisotropy,
                ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
                BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
                MinLOD: s.min_lod,
                MaxLOD: s.max_lod,
                ShaderRegister: n as u32,
                RegisterSpace: SAMPLER_SPACE,
                ShaderVisibility: visibility,
            });
        }
        bindings.push(stage_b);
    }

    // Bind descriptor range pointers now that `ranges` will no longer reallocate.
    for (param_idx, range_idx) in range_fixups {
        // SAFETY: `range_idx < ranges.len()` and `ranges` lives across `root_signature`.
        params[param_idx].Anonymous.DescriptorTable.pDescriptorRanges =
            unsafe { ranges.as_ptr().add(range_idx) };
    }

    if is_amd {
        note_root_cost(&params);
    }
    note_root_total(&params);
    let deny = if compute || !deny_unused_stages(is_amd) {
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    } else {
        let visible: Vec<D3D12_SHADER_VISIBILITY> = stages.iter().map(|&(_, v, _, _)| v).collect();
        denied_stages(&visible)
    };
    let (sig, blob) = root_signature(device, &params, &samplers, compute, deny, slot_shaders)?;
    // Only names the cached blobs from here on.
    let blob: Arc<[u8]> = if places.is_empty() {
        blob
    } else {
        let mut combined = Vec::with_capacity(blob.len() + places.len());
        combined.extend_from_slice(&blob);
        combined.extend_from_slice(&places);
        Arc::from(combined)
    };
    let code0 = match stages.first() {
        Some(s) => match s.0.dxil(s.3, s.2, leans.first().copied().unwrap_or(false)) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::info!(error = %e, stage = s.0.stage, hash = %s.0.hash, "host pipeline: refused, stage 0 code could not be made again");
                return Err(windows::core::Error::empty());
            }
        },
        None => None,
    };
    let code1 = match stages.get(1) {
        Some(s) => match s.0.dxil(s.3, s.2, leans.get(1).copied().unwrap_or(false)) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::info!(error = %e, stage = s.0.stage, hash = %s.0.hash, "host pipeline: refused, stage 1 code could not be made again");
                return Err(windows::core::Error::empty());
            }
        },
        None => None,
    };
    // (Named by the codes `HostPipeline::build_once` takes.)
    let pair = match (stage_kind, stages, &code0, &code1) {
        (STAGE_KIND_MESH, [ms, ps], Some(mc), Some(pc)) => {
            crate::shader_replace::pair_halves((&*ms.0.hash, &mc[..]), (&*ps.0.hash, &pc[..]))
        }
        _ => None,
    };
    let (code0, code1) = match pair {
        Some([mc, pc]) => (Some(mc), Some(pc)),
        None => (code0, code1),
    };
    let c0: &[u8] = code0.as_deref().unwrap_or(&[]);
    let c1: &[u8] = code1.as_deref().unwrap_or(&[]);
    let blob_prefix = match stage_kind {
        STAGE_KIND_COMPUTE => super::blobs::name_prefix("compute", &blob, &[c0]),
        STAGE_KIND_MESH => super::blobs::name_prefix("mesh triangles", &blob, &[c0, c1]),
        _ => super::blobs::name_prefix("graphics", &blob, &[c0, c1]),
    };
    let entry = CachedStageRoot {
        sig: CachedRootSig(sig),
        blob,
        bindings: Arc::from(bindings),
        blob_prefix,
        run_own,
    };
    if PROGRAMS_LET_GO.get() {
        return Ok(entry);
    }
    let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
    Ok(map.entry(key).or_insert_with(|| entry.clone()).clone())
}

/// Memoized rectangle-list geometry shader synthesis keyed by the numbers of the two
/// translations (as [`translation_ids`]).
fn cached_rect_list_gs(
    vs: &Translated,
    vs_dxil: &[u8],
    ps: Option<&Translated>,
    ps_dxil: Option<&[u8]>,
    shaders: &[Arc<Shader>],
) -> Option<Arc<[u8]>> {
    use std::collections::HashMap;
    use std::sync::{OnceLock, RwLock};
    static CACHE: OnceLock<RwLock<HashMap<(u64, u64), Option<Arc<[u8]>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    let key = (vs.code.id(), ps.map_or(0, |p| p.code.id()));
    if let Some(hit) = cache.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return hit.clone();
    }
    let made = match xiaohu_shader::emit::rect_list_gs(vs_dxil, ps_dxil) {
        Ok(gs) => Some(Arc::<[u8]>::from(gs)),
        Err(e) => {
            tracing::warn!(error = %e, ?shaders, "rectangle geometry stage: not made, the draws fall back");
            None
        }
    };
    if PROGRAMS_LET_GO.get() {
        return made;
    }
    let mut map = cache.write().unwrap_or_else(|e| e.into_inner());
    map.entry(key).or_insert_with(|| made.clone()).clone()
}

/// Exact D3D12 root-signature DWORD cost contributed by one stage in
/// [`root_for_stages`].
pub(crate) fn stage_root_dwords(host: &xiaohu_shader::emit::HostShader) -> u32 {
    let mut dwords = host.user_data_dwords();
    dwords = dwords.saturating_add((host.root_cbvs.len() as u32).saturating_mul(2));
    dwords = dwords.saturating_add((host.promoted_cbvs.len() as u32).saturating_mul(2));
    dwords = dwords.saturating_add(host.promoted_srvs.len() as u32);
    for &slot in &host.root_srvs {
        dwords = dwords.saturating_add(if slot == xiaohu_shader::emit::SLOT_TABLES { 1 } else { 2 });
    }
    for &slot in &host.root_uavs {
        let root_desc = slot == xiaohu_shader::emit::SLOT_FAULTS
            || slot == xiaohu_shader::emit::sites::SLOT_RT_COUNTS
            || crate::rt::is_positions_slot(slot);
        dwords = dwords.saturating_add(if root_desc { 2 } else { 1 });
    }
    dwords
}

/// Whether `stages` would exceed D3D12's 64-DWORD root-signature budget while
/// at least one stage carries promoted direct bindings (`XIAOHU_DIRECT_BINDINGS`).
pub(crate) fn needs_lean_root_fallback(stages: &[&xiaohu_shader::emit::HostShader]) -> bool {
    let any_promoted = stages
        .iter()
        .any(|h| !h.promoted_cbvs.is_empty() || !h.promoted_srvs.is_empty());
    if !any_promoted {
        return false;
    }
    let total: u32 = stages.iter().map(|h| stage_root_dwords(h)).sum();
    total > MAX_ROOT_SIGNATURE_DWORDS
}

/// Switches promoted stages in `stages` to their quad-indexed unpromoted
/// ("lean") translations when the combined root signature would exceed 64
/// DWORDs (or when `force` is true after a root-signature refusal). Returns
/// `true` if at least one stage switched to lean.
fn apply_lean_root_fallback<'a>(
    stages: &mut [(&'a Arc<Shader>, D3D12_SHADER_VISIBILITY, bool, &'a Translated)],
    leans: &mut Vec<bool>,
    force: bool,
) -> bool {
    let hosts: Vec<&xiaohu_shader::emit::HostShader> =
        stages.iter().map(|s| &s.3.host).collect();
    let any_candidate = hosts.iter().any(|h| {
        !h.promoted_cbvs.is_empty()
            || !h.promoted_srvs.is_empty()
            || (force && h.packed_shifts)
    });
    if !any_candidate {
        return false;
    }
    if !force && !needs_lean_root_fallback(&hosts) {
        return false;
    }
    let total: u32 = hosts.iter().map(|h| stage_root_dwords(h)).sum();
    let mut swapped = false;
    leans.resize(stages.len(), false);
    for (k, stage) in stages.iter_mut().enumerate() {
        let has_promoted = !stage.3.host.promoted_cbvs.is_empty()
            || !stage.3.host.promoted_srvs.is_empty();
        if has_promoted || (force && stage.3.host.packed_shifts) {
            if let Some(lean) = stage.0.lean_translated(stage.2) {
                stage.3 = lean;
                leans[k] = true;
                swapped = true;
            }
        }
    }
    if swapped {
        tracing::debug!(
            total_dwords = total,
            limit = MAX_ROOT_SIGNATURE_DWORDS,
            force,
            "direct bindings: root signature exceeded 64-DWORD budget, fell back to lean unpromoted layout"
        );
    }
    swapped
}

/// `fallbacks[k]`: stage `k` runs its shader's unreplaced translation
/// ([`Stage::fallback`]); `leans[k]`: stage `k` runs its shader's unpromoted
/// ("lean") translation ([`Stage::lean`]); empty when no stage does.
fn build_stages(
    stages: &[(&Arc<Shader>, D3D12_SHADER_VISIBILITY, bool, &Translated)],
    bindings: &[StageBindings],
    fallbacks: &[bool],
    leans: &[bool],
) -> Vec<Stage> {
    stages
        .iter()
        .zip(bindings)
        .enumerate()
        .map(|(k, (&(shader, _, quad, translated), b))| {
            let fallback = fallbacks.get(k).copied().unwrap_or(false);
            let lean = leans.get(k).copied().unwrap_or(false);
            let t = &translated.host;
            Stage {
                shader: shader.clone(),
                user_data: b.user_data,
                root_cbvs: b.root_cbvs.clone(),
                promoted_cbvs: b.promoted_cbvs.clone(),
                promoted_srvs: b.promoted_srvs.clone(),
                root_srvs: b.root_srvs.clone(),
                root_uavs: b.root_uavs.clone(),
                walks_listed: !t
                    .root_srvs
                    .iter()
                    .any(|&s| xiaohu_shader::emit::sites::is_rtas_slot(s))
                    && u64::from_str_radix(&shader.hash, 16)
                        .is_ok_and(xiaohu_shader::emit::sites::listed),
                // A fallback stage runs the translation, not the replacement
                // that picks structures from the heap.
                heap_structures: (!fallback && crate::shader_replace::heap_structures(&shader.hash))
                    || t.user_data.iter().any(|u| {
                        u.root
                            == xiaohu_shader::RootType::Other(
                                xiaohu_shader::emit::sites::USER_RTAS_HEAP,
                            )
                    }),
                quad,
                fallback,
                lean,
                plan: translated.plan(shader),
            }
        })
        .collect()
}

/// Pre-Phase-1 filter: whether `HostPipeline::build` can ever accept a pipeline
/// with these stages on a host with `mesh_shaders` support (skips impossible
/// pipelines before Phase 1 translation and Phase 2 driver compilation).
pub(crate) fn host_supports_pipeline(
    shaders: &[Arc<Shader>],
    has_graphics: bool,
    quad: bool,
    mesh_shaders: bool,
) -> bool {
    let compute = matches!(shaders, [cs] if cs.stage == "compute");
    if compute {
        return !quad;
    }
    if !has_graphics {
        return false;
    }
    if shaders
        .iter()
        .any(|s| !matches!(s.stage, "vertex" | "pixel" | "mesh"))
    {
        return false;
    }
    let has_mesh = shaders.iter().any(|s| s.stage == "mesh");
    if has_mesh {
        mesh_shaders
    } else {
        shaders.iter().any(|s| s.stage == "vertex")
    }
}

/// Pre-Phase-2 metadata resolved without compiling a PSO: compact 16-byte blob
/// key, run-own static sampler flag, and translated stage pointer identities
/// for shared-shader wave scheduling and duplicate blob-key deduplication.
pub(crate) struct PreloadMeta {
    pub(crate) blob_key: Option<[u8; 16]>,
    pub(crate) run_own: bool,
    pub(crate) stage_ids: [usize; 2],
    pub(crate) stage_count: u8,
}

impl HostPipeline {
    /// A host pipeline for vertex and pixel shaders with the graphics
    /// state `g`, or for one compute shader. With `quad`, the quad mask
    /// variant of the graphics one (`super::quad_pipeline`).
    #[allow(dead_code)]
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&GraphicsState>, quad: bool) -> Option<HostPipeline> {
        let made = Self::build(shaders, g, quad, None, false, false).0;
        if made.is_some() {
            // The NVIDIA driver maps and reads its shader cache as pipelines are made.
            crate::drivercache::pipeline_made();
        }
        made
    }

    /// Like [`Self::new`], also recording `pending_key -> blob_name` into the
    /// warm-skip manifest when the blob exists or is compiled.
    pub(crate) fn new_for_pending(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
        pending_key: &str,
    ) -> Option<HostPipeline> {
        let made = Self::build(shaders, g, quad, Some(pending_key), false, false).0;
        if made.is_some() {
            crate::drivercache::pipeline_made();
        }
        made
    }

    /// Offline preload fast-path: compiles/caches the driver PSO blob and drops
    /// `ID3D12PipelineState` immediately without constructing CPU-side `Stage`,
    /// `Plan`, `NativeMeta`, input elements, or diagnostic strings. Returns
    /// `true` if the pipeline was compiled/loaded (or passed over on disk).
    #[allow(dead_code)]
    pub(crate) fn preload_one(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
        pending_key: &str,
    ) -> bool {
        let ok = Self::build(shaders, g, quad, Some(pending_key), true, false).1;
        if ok {
            crate::drivercache::pipeline_made();
        }
        ok
    }

    /// Like [`Self::preload_one`], optionally returning the newly created
    /// `ID3D12PipelineState` when `keep_pso` is `true` so offline preload can
    /// keep compiled shader stages hot in the driver's in-memory shader cache
    /// across sibling state permutations and shared-stage tuples.
    pub(crate) fn preload_one_pinned(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
        pending_key: &str,
        keep_pso: bool,
    ) -> (bool, Option<ID3D12PipelineState>) {
        let (_, ok, pso) = Self::build(shaders, g, quad, Some(pending_key), true, keep_pso);
        if ok {
            crate::drivercache::pipeline_made();
        }
        (ok, pso)
    }

    /// Resolves pre-compile metadata (blob key, root-signature warmup, and
    /// translated stage pointers) for offline preload deduplication and
    /// shared-stage scheduling without invoking `Create*PipelineState`.
    pub(crate) fn preload_meta(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
    ) -> Option<PreloadMeta> {
        let host = host()?;
        if !host_supports_pipeline(shaders, g.is_some(), quad, host.mesh_shaders()) {
            return None;
        }
        let find = |stage| shaders.iter().find(|s| s.stage == stage);
        let compute = match shaders {
            [cs] if cs.stage == "compute" => Some(cs),
            _ => None,
        };
        let mesh = find("mesh");
        let quad_stage = match (quad, find("pixel"), mesh.or(find("vertex"))) {
            (true, None, Some(first)) => Some(super::quad_mask_stage(first, false)?),
            _ => None,
        };
        let stage_refs: Vec<(&Arc<Shader>, D3D12_SHADER_VISIBILITY, bool)> =
            if let Some(cs) = compute {
                vec![(cs, D3D12_SHADER_VISIBILITY_ALL, false)]
            } else {
                let first = match (mesh, find("vertex")) {
                    (Some(ms), _) => (ms, D3D12_SHADER_VISIBILITY_MESH, false),
                    (None, Some(vs)) => (vs, D3D12_SHADER_VISIBILITY_VERTEX, false),
                    (None, None) => return None,
                };
                let mut v = Vec::with_capacity(2);
                v.push(first);
                if let Some(ps) = find("pixel") {
                    v.push((ps, D3D12_SHADER_VISIBILITY_PIXEL, quad));
                }
                if let Some(ps) = quad_stage.as_ref() {
                    v.push((ps, D3D12_SHADER_VISIBILITY_PIXEL, false));
                }
                v
            };
        let mut stages: Vec<(&Arc<Shader>, D3D12_SHADER_VISIBILITY, bool, &Translated)> =
            Vec::with_capacity(stage_refs.len());
        for (s, vis, q) in stage_refs {
            let t = if q { s.quad_translated()? } else { s.translated()? };
            stages.push((s, vis, q, t));
        }
        let mut leans = Vec::new();
        apply_lean_root_fallback(&mut stages, &mut leans, false);
        let mut slot_shaders = [ShaderRef::EMPTY; IN_FLIGHT_MAX_SHADERS];
        let mut slot_count = 0usize;
        for &(s, _, _, t) in &stages {
            if slot_count < IN_FLIGHT_MAX_SHADERS {
                slot_shaders[slot_count] = ShaderRef {
                    stage: InFlightStage::from_name(s.stage),
                    hash: s.hash_u64,
                    replaced: t.replaced,
                };
                slot_count += 1;
            }
        }
        let stage_kind = if compute.is_some() {
            STAGE_KIND_COMPUTE
        } else if mesh.is_some() {
            STAGE_KIND_MESH
        } else {
            STAGE_KIND_GRAPHICS
        };
        let cached_root = match root_for_stages(
            &host.device,
            &stages,
            &leans,
            stage_kind,
            host_is_amd(host),
            &slot_shaders[..slot_count],
        ) {
            Ok(root) => root,
            Err(_) if apply_lean_root_fallback(&mut stages, &mut leans, true) => root_for_stages(
                &host.device,
                &stages,
                &leans,
                stage_kind,
                host_is_amd(host),
                &slot_shaders[..slot_count],
            )
            .ok()?,
            Err(_) => return None,
        };
        let (stage_ids, stage_count) = if compute.is_some() {
            ([0, 0], 0u8)
        } else {
            let mut ids = [0usize; 2];
            let mut n = 0u8;
            for &(_, _, _, t) in stages.iter().take(2) {
                ids[usize::from(n)] = std::ptr::from_ref(t) as usize;
                n += 1;
            }
            (ids, n)
        };
        if compute.is_some() {
            let bk = super::blobs::finish_name_key(cached_root.blob_prefix, "");
            return Some(PreloadMeta {
                blob_key: Some(bk),
                run_own: cached_root.run_own,
                stage_ids,
                stage_count,
            });
        }
        let g = g?;
        if mesh.is_none() && g.topology.0 == RECTANGLES {
            // Rectangle-list pipelines can fall back without their synthesized GS;
            // skip pre-dedup so `HostPipeline::build` handles the fallback path.
            return Some(PreloadMeta {
                blob_key: None,
                run_own: cached_root.run_own,
                stage_ids,
                stage_count,
            });
        }
        // As `build_once` names it. Switched off, without what was not known here before: a
        // conservative rasterization left out, and the barycentric geometry stage.
        let same_names = crate::perf_flags::prepare_same_names();
        let bk = if let Some(ms) = mesh {
            let mut rules = MeshRules::of_this_run();
            if !same_names {
                rules.conservative = Some(true);
            }
            let state = mesh_state(g, quad, &ms.hash, stages.len(), rules);
            super::blobs::finish_name_key(cached_root.blob_prefix, &state.text)
        } else {
            // The code is asked for only where it can take that stage.
            let mut codes: Vec<Arc<[u8]>> = Vec::new();
            if same_names
                && g.topology == D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE
                && xiaohu_shader::emit::barycentrics_emulated()
            {
                for (i, &(s, _, q, t)) in stages.iter().enumerate() {
                    codes.push(s.dxil(t, q, leans.get(i).copied().unwrap_or(false)).ok()?);
                }
            }
            let gs = barycentric_stage(g.topology, &codes, shaders);
            graphics_name(
                &cached_root.blob_prefix,
                &cached_root.blob,
                &codes,
                gs.as_deref().map(|gs| (BARYCENTRIC_KIND, gs)),
                &state_text(g, quad),
            )
        };
        Some(PreloadMeta {
            blob_key: Some(bk),
            run_own: cached_root.run_own,
            stage_ids,
            stage_count,
        })
    }

    /// [`Self::build_once`]; when the host refuses the pipeline (root
    /// signature or pipeline creation) on a healthy device and a stage runs a
    /// shader replacement, once more with those stages on their programs' own
    /// translations (made once per shader and kept, shared by every pipeline
    /// that falls back).
    fn build(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
        pending_key: Option<&str>,
        preload_drop: bool,
        keep_pso: bool,
    ) -> (Option<HostPipeline>, bool, Option<ID3D12PipelineState>) {
        let mut refused = false;
        let made = Self::build_once(shaders, g, quad, pending_key, preload_drop, keep_pso, false, &mut refused);
        if !refused {
            return made;
        }
        let any_replaced = shaders.iter().any(|s| s.translated().is_some_and(|t| t.replaced));
        // SAFETY: plain COM query on a live device.
        let healthy = any_replaced && host().is_some_and(|h| unsafe { h.device.GetDeviceRemovedReason() }.is_ok());
        if !should_retry_without_replacement(healthy, any_replaced) {
            return made;
        }
        Self::build_once(shaders, g, quad, pending_key, preload_drop, keep_pso, true, &mut refused)
    }

    /// One attempt of [`Self::build`]. `refused` is set when the host refused
    /// the root signature or the pipeline; with `retry`, stages that run a
    /// replacement run their program's own translation ([`Stage::fallback`])
    /// and nothing is made when no stage does.
    #[allow(clippy::too_many_arguments)]
    fn build_once(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
        pending_key: Option<&str>,
        preload_drop: bool,
        keep_pso: bool,
        retry: bool,
        refused: &mut bool,
    ) -> (Option<HostPipeline>, bool, Option<ID3D12PipelineState>) {
        let _zone = xiaohu_tracy::zone!("host pipeline", "{shaders:?}");
        // Avoid formatting `shaders` on every warm-skipped / preload pipeline.
        if !preload_drop && !super::blobs::is_warming() {
            super::blobs::label(format!("{shaders:?}"));
        }
        let find = |stage| shaders.iter().find(|s| s.stage == stage);
        let compute = match shaders {
            [cs] if cs.stage == "compute" => Some(cs),
            _ => None,
        };
        if compute.is_none()
            && shaders
                .iter()
                .any(|s| !matches!(s.stage, "vertex" | "pixel" | "mesh"))
        {
            return (
                refuse("only vertex, mesh, pixel and compute stages are translated", shaders),
                false,
                None,
            );
        }
        let mesh = find("mesh");
        if quad && compute.is_some() {
            return (refuse("a quad mask variant of a compute pipeline", shaders), false, None);
        }
        // On `retry`, a stage whose replacement made the host refuse the
        // pipeline runs its program's own translation instead.
        let fallback_of = |s: &Shader, q: bool| {
            retry && translation(s, q).is_some_and(|t| t.replaced) && s.translate_unreplaced(q).is_some()
        };
        // The variant's pixel stage where the pipeline has none (its input
        // signature from the translation its first stage runs).
        let quad_stage = match (quad, find("pixel"), mesh.or(find("vertex"))) {
            (true, None, Some(first)) => match super::quad_mask_stage(first, fallback_of(first, false)) {
                Some(s) => Some(s),
                None => return (None, false, None),
            },
            _ => None,
        };
        let stage_refs: Vec<(&Arc<Shader>, D3D12_SHADER_VISIBILITY, bool)> =
            if let Some(cs) = compute {
                vec![(cs, D3D12_SHADER_VISIBILITY_ALL, false)]
            } else {
                let first = match (mesh, find("vertex")) {
                    (Some(ms), _) => (ms, D3D12_SHADER_VISIBILITY_MESH, false),
                    (None, Some(vs)) => (vs, D3D12_SHADER_VISIBILITY_VERTEX, false),
                    (None, None) => return (refuse("no vertex or mesh shader", shaders), false, None),
                };
                let mut v = Vec::with_capacity(2);
                v.push(first);
                if let Some(ps) = find("pixel") {
                    v.push((ps, D3D12_SHADER_VISIBILITY_PIXEL, quad));
                }
                if let Some(ps) = quad_stage.as_ref() {
                    v.push((ps, D3D12_SHADER_VISIBILITY_PIXEL, false));
                }
                v
            };
        let Some(host) = host() else {
            return (None, false, None);
        };
        if mesh.is_some() && !host.mesh_shaders() {
            return (
                refuse("the host GPU has no mesh shaders (or no shader model 6.6)", shaders),
                false,
                None,
            );
        }
        let mut stages: Vec<(&Arc<Shader>, D3D12_SHADER_VISIBILITY, bool, &Translated)> =
            Vec::with_capacity(stage_refs.len());
        if !retry && !preload_drop {
            pretranslate_pair_if_cold(&stage_refs);
        }
        // Per stage, whether it runs its fallback (only filled on `retry`), or
        // its unpromoted ("lean") translation under the 64-DWORD root guard.
        let mut fallbacks: Vec<bool> = Vec::new();
        let mut leans: Vec<bool> = Vec::new();
        for (s, vis, q) in stage_refs {
            let fallback = fallback_of(s, q);
            let t = if fallback { s.translate_unreplaced(q) } else { translation(s, q) };
            let Some(t) = t else {
                return (None, false, None);
            };
            if retry {
                fallbacks.push(fallback);
            }
            stages.push((s, vis, q, t));
        }
        apply_lean_root_fallback(&mut stages, &mut leans, false);
        if retry {
            if !fallbacks.contains(&true) {
                return (None, false, None);
            }
            tracing::warn!(
                ?shaders,
                "host pipeline: refused with shader replacement on healthy device, retrying with translated stages"
            );
        }

        let mut slot_shaders = [ShaderRef::EMPTY; IN_FLIGHT_MAX_SHADERS];
        let mut slot_count = 0usize;
        for &(s, _, _, t) in &stages {
            if slot_count < IN_FLIGHT_MAX_SHADERS {
                slot_shaders[slot_count] = ShaderRef {
                    stage: InFlightStage::from_name(s.stage),
                    hash: s.hash_u64,
                    replaced: t.replaced,
                };
                slot_count += 1;
            }
        }
        let slot_slice = &slot_shaders[..slot_count];

        let stage_kind = if compute.is_some() {
            STAGE_KIND_COMPUTE
        } else if mesh.is_some() {
            STAGE_KIND_MESH
        } else {
            STAGE_KIND_GRAPHICS
        };
        let cached_root = match root_for_stages(
            &host.device,
            &stages,
            &leans,
            stage_kind,
            host_is_amd(host),
            slot_slice,
        ) {
            Ok(root) => root,
            Err(e) => {
                if apply_lean_root_fallback(&mut stages, &mut leans, true) {
                    match root_for_stages(
                        &host.device,
                        &stages,
                        &leans,
                        stage_kind,
                        host_is_amd(host),
                        slot_slice,
                    ) {
                        Ok(root) => root,
                        Err(e2) => {
                            tracing::warn!(error = %e2, ?shaders, "host root signature: refused even after lean fallback");
                            *refused = true;
                            return (None, false, None);
                        }
                    }
                } else {
                    tracing::warn!(error = %e, ?shaders, "host root signature: refused");
                    *refused = true;
                    return (None, false, None);
                }
            }
        };
        let root = cached_root.sig.0;
        let root_blob = cached_root.blob;
        let bindings = cached_root.bindings;
        let blob_prefix = cached_root.blob_prefix;
        let run_own = cached_root.run_own;
        let record_warm_map = |blob_key: [u8; 16]| {
            if let Some(pk) = pending_key {
                if run_own {
                    super::blobs::forget_warm_map(pk);
                } else {
                    super::blobs::note_warm_map_key(pk, blob_key);
                }
            }
        };

        // Hold each stage's DXIL until the pipeline is created: `evict_dxil`
        // may release the shader table's reference concurrently.
        let mut codes: Vec<Arc<[u8]>> = Vec::with_capacity(stages.len());
        for (i, &(s, _, quad, t)) in stages.iter().enumerate() {
            let lean = leans.get(i).copied().unwrap_or(false);
            match s.dxil(t, quad, lean) {
                Ok(c) => codes.push(c),
                Err(e) => {
                    tracing::info!(error = %e, ?shaders, "host pipeline: refused, a stage's code could not be made again");
                    *refused = true;
                    return (None, false, None);
                }
            }
        }
        // Two programs with builds that go together take both of them (as `root_for_stages` names them).
        if let (STAGE_KIND_MESH, [ms, ps], [mc, pc]) = (stage_kind, &stages[..], &codes[..])
            && let Some(pair) = crate::shader_replace::pair_halves((&*ms.0.hash, &mc[..]), (&*ps.0.hash, &pc[..]))
        {
            codes = pair.into();
        }
        let code = |i: usize| {
            codes.get(i).map_or(
                D3D12_SHADER_BYTECODE::default(),
                |c| D3D12_SHADER_BYTECODE {
                    pShaderBytecode: c.as_ptr().cast(),
                    BytecodeLength: c.len(),
                },
            )
        };
        let dedup_live = !preload_drop && !super::blobs::is_warming() && super::make::pipeline_dedup();
        let device_raw = {
            use windows::core::Interface;
            host.device.as_raw() as usize
        };
        if compute.is_some() {
            let c0 = code(0);
            let max_cs_kb = crate::intelgen::intel_max_cs_dxil_kb();
            if max_cs_kb > 0 && c0.BytecodeLength > max_cs_kb * 1024 {
                tracing::warn!(
                    bytes = c0.BytecodeLength,
                    limit_kb = max_cs_kb,
                    ?shaders,
                    "host pipeline: compute DXIL exceeds XIAOHU_INTEL_MAX_CS_DXIL_KB; skipped to avoid Intel IGC hang/crash"
                );
                return (None, false, None);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                // SAFETY: a borrowed pointer the description never releases.
                pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                CS: c0,
                ..Default::default()
            };
            let blob_key = super::blobs::finish_name_key(blob_prefix, "");
            // Before the host compiles it: a crash in the driver's compiler
            // leaves this line without the "made" line after it.
            tracing::trace!(?shaders, "host pipeline: creating");
            let (pso, shared_pso) = if dedup_live
                && let Some(existing) = shared_pso_get(device_raw, blob_key)
            {
                PSO_DEDUP_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if super::blobs::on_disk_key_now(&blob_key) {
                    super::blobs::note_resolved_from_blob();
                }
                (existing.0.clone(), Some(existing))
            } else {
                let made = super::blobs::pipeline_key_with_ir(
                    &host.device,
                    blob_key,
                    "compute",
                    c0.BytecodeLength,
                    // SAFETY: the description points at live data; the cached
                    // blob outlives the call.
                    |cached| {
                        create_pso_with_oom_retry(cached.is_some(), || {
                            track_pipeline_call("compute", cached.is_some(), &blob_key, slot_slice, || unsafe {
                                host.device.CreateComputePipelineState(&*with_cached(
                                    &desc,
                                    cached,
                                    |d, c| d.CachedPSO = c,
                                ))
                            })
                        })
                    },
                );
                let pso = match made {
                    Ok(pso) => pso,
                    Err(_) if super::blobs::passed_over() => {
                        record_warm_map(blob_key);
                        return (None, true, None);
                    }
                    Err(_) if super::blobs::blob_only_missed() => {
                        return (None, false, None);
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                        *refused = true;
                        note_pipeline_refused(&e);
                        host.log_messages();
                        return (None, false, None);
                    }
                };
                if dedup_live {
                    let (arc, hit) = shared_pso_insert(device_raw, blob_key, pso);
                    if hit {
                        PSO_DEDUP_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    (arc.0.clone(), Some(arc))
                } else {
                    (pso, None)
                }
            };
            record_warm_map(blob_key);
            if preload_drop {
                return (None, true, keep_pso.then_some(pso));
            }
            tracing::trace!(?shaders, "host pipeline: made");
            crate::host::name(&pso, || format!("{shaders:?}"));
            let bound = build_stages(&stages, &bindings, &fallbacks, &leans);
            if let [stage] = &bound[..]
                && !stage.lean
                && !stage.fallback
            {
                crate::fuse_groups::prepare(&host.device, &stage.shader, &root, &pso);
            }
            let static_meta = StaticDispatchMeta::of(true, false, &bound);
            let bind_id = register_devloss_pipeline(&bound, true, false);
            let compute_spec = if crate::perf_flags::compute_spec_active() {
                let lean = bound.first().is_some_and(|s| s.lean);
                let fallback = bound.first().is_some_and(|s| s.fallback);
                compute.and_then(|cs| {
                    super::spec::ComputeSpec::for_compute(
                        Arc::clone(cs),
                        lean,
                        fallback,
                        root.clone(),
                        Arc::clone(&root_blob),
                    )
                })
            } else {
                None
            };
            return (
                Some(HostPipeline {
                    compute: true,
                    mesh: false,
                    static_meta,
                    pso,
                    first_bind: FirstBind::default(),
                    _shared_pso: shared_pso,
                    root,
                    first_stage_facts: bound.first().map(crate::indirect::FirstStageFacts::new),
                    stages: bound,
                    name: std::sync::Arc::from(format!("{shaders:?}")),
                    slots: 0,
                    inputs: Vec::new(),
                    pair_shader_ok: false,
                    rects: false,
                    state_info: None,
                    state_cache: std::sync::OnceLock::new(),
                    samples: 1,
                    sample_mask: u32::MAX,
                    quad_stage: false,
                    card_name: std::sync::OnceLock::new(),
            card_program: std::sync::OnceLock::new(),
                    first_mesh_bind_pending: std::sync::atomic::AtomicBool::new(false),
                    first_mesh_draw_pending: std::sync::atomic::AtomicBool::new(false),
                    compute_spec,
                    bind_id,
                    watch: crate::bind_watch::Mark::new(),
                }),
                true,
                None,
            );
        }
        let Some(g) = g else {
            return (refuse("graphics state not kept (plain description)", shaders), false, None);
        };
        let depth_bounds = if g.depth_bounds {
            if host.depth_bounds() {
                true
            } else {
                static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
                    tracing::warn!(
                        "depth bounds test: a pipeline enables it and the host GPU does not support it, its draws pass \
                         at every depth"
                    );
                }
                false
            }
        } else {
            false
        };
        // The variant's sample mask: all enabled, the quad mask in its place.
        let sample_mask = if quad { u32::MAX } else { g.sample_mask };
        if let Some(ms) = mesh {
            let MeshState { raster, text: state, empty_pixels, conservative_off } =
                mesh_state(g, quad, &ms.hash, stages.len(), MeshRules::of_this_run());
            if conservative_off {
                tracing::info!(
                    ?shaders,
                    "host mesh pipeline: made without conservative rasterization (XIAOHU_MESH_CONSERVATIVE=1 keeps it)"
                );
            }
            // "triangles": the stream names its topology (`mesh_pipeline`).
            let (c0, c1) = (code(0), if empty_pixels { crate::depth_pixel::code() } else { code(1) });
            let blob_key = super::blobs::finish_name_key(blob_prefix, &state);
            // Before the host compiles it: a crash in the driver's compiler
            // leaves this line without the "made" line after it.
            tracing::trace!(?shaders, "host pipeline: creating");
            let (pso, shared_pso) = if dedup_live
                && let Some(existing) = shared_pso_get(device_raw, blob_key)
            {
                PSO_DEDUP_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if super::blobs::on_disk_key_now(&blob_key) {
                    super::blobs::note_resolved_from_blob();
                }
                (existing.0.clone(), Some(existing))
            } else {
                let pso = match mesh_pipeline(host, &root, c0, c1, g, raster, sample_mask, depth_bounds, blob_key, slot_slice) {
                    Ok(pso) => pso,
                    // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
                    Err(_) if super::blobs::passed_over() => {
                        record_warm_map(blob_key);
                        return (None, true, None);
                    }
                    Err(_) if super::blobs::blob_only_missed() => {
                        return (None, false, None);
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, ?shaders, "host mesh pipeline: refused");
                        *refused = true;
                        note_pipeline_refused(&e);
                        host.log_messages();
                        return (None, false, None);
                    }
                };
                if dedup_live {
                    let (arc, hit) = shared_pso_insert(device_raw, blob_key, pso);
                    if hit {
                        PSO_DEDUP_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    (arc.0.clone(), Some(arc))
                } else {
                    (pso, None)
                }
            };
            record_warm_map(blob_key);
            if preload_drop {
                return (None, true, keep_pso.then_some(pso));
            }
            tracing::trace!(?shaders, "host mesh pipeline: made");
            crate::host::name(&pso, || format!("{shaders:?}"));
            let bound = build_stages(&stages, &bindings, &fallbacks, &leans);
            let static_meta = StaticDispatchMeta::of(false, true, &bound);
            let bind_id = register_devloss_pipeline(&bound, false, true);
            return (
                Some(HostPipeline {
                    compute: false,
                    mesh: true,
                    static_meta,
                    pso,
                    first_bind: FirstBind::default(),
                    _shared_pso: shared_pso,
                    root,
                    first_stage_facts: bound.first().map(crate::indirect::FirstStageFacts::new),
                    stages: bound,
                    name: std::sync::Arc::from(format!("{shaders:?}")),
                    slots: 0,
                    inputs: Vec::new(),
                    pair_shader_ok: false,
                    rects: false,
                    state_info: None,
                    state_cache: std::sync::OnceLock::new(),
                    samples: g.samples.Count.max(1),
                    sample_mask: g.sample_mask,
                    quad_stage: quad_stage.is_some(),
                    card_name: std::sync::OnceLock::new(),
            card_program: std::sync::OnceLock::new(),
                    first_mesh_bind_pending: std::sync::atomic::AtomicBool::new(false),
                    first_mesh_draw_pending: std::sync::atomic::AtomicBool::new(false),
                    compute_spec: None,
                    bind_id,
                    watch: crate::bind_watch::Mark::new(),
                }),
                true,
                None,
            );
        }

        let state = state_text(g, quad);
        // A pipeline the title makes for rectangles gets a geometry stage
        // that completes each one from the three vertices the vertex
        // shader made. Without it (refused here or by the host) the draws
        // fall back on what `draw` does for rectangles.
        let mut rect_gs = if g.topology.0 == RECTANGLES {
            let ps = stages.get(1).map(|&(_, _, _, t)| t);
            cached_rect_list_gs(stages[0].3, &codes[0], ps, codes.get(1).map(|c| &c[..]), shaders)
        } else {
            None
        };
        // (Triangles only, so never beside the one for rectangles.)
        let bary_gs = barycentric_stage(g.topology, &codes, shaders);
        let stage_gs = rect_gs.as_ref().or(bary_gs.as_ref());
        let (c0, c1) = (code(0), code(1));
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: c0,
            PS: c1,
            GS: stage_gs.map_or(D3D12_SHADER_BYTECODE::default(), |gs| {
                D3D12_SHADER_BYTECODE {
                    pShaderBytecode: gs.as_ptr().cast(),
                    BytecodeLength: gs.len(),
                }
            }),
            BlendState: host_blend(&g.blend, &g.targets),
            SampleMask: sample_mask,
            RasterizerState: g.rasterizer,
            DepthStencilState: g.depth,
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: g.inputs.as_ptr(),
                NumElements: g.inputs.len() as u32,
            },
            IBStripCutValue: g.strip_cut,
            // The console's rectangle and quad types draw as triangles on
            // the host (see `draw`).
            PrimitiveTopologyType: match g.topology.0 {
                RECTANGLES | QUADS => D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                _ => g.topology,
            },
            NumRenderTargets: g.targets.NumRenderTargets,
            RTVFormats: g.targets.RTFormats,
            DSVFormat: g.depth_format,
            SampleDesc: g.samples,
            ..Default::default()
        };
        // A pipeline with the geometry stage has a name of its own on
        // disk; the others keep theirs.
        let gs_kind = if bary_gs.is_some() { BARYCENTRIC_KIND } else { RECTANGLE_KIND };
        let key_for = |gs: Option<&Arc<[u8]>>| {
            graphics_name(&blob_prefix, &root_blob, &codes, gs.map(|gs| (gs_kind, &gs[..])), &state)
        };
        let make = |desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, blob_key: [u8; 16]| {
            if depth_bounds {
                return graphics_depth_bounds_pipeline(host, &root, desc, g.depth1(), blob_key, slot_slice);
            }
            let ir_bytes = desc
                .VS
                .BytecodeLength
                .saturating_add(desc.PS.BytecodeLength)
                .saturating_add(desc.GS.BytecodeLength);
            super::blobs::pipeline_key_with_ir(
                &host.device,
                blob_key,
                "graphics",
                ir_bytes,
                // SAFETY: the description points at live data; the cached
                // blob outlives the call.
                |cached| {
                    create_pso_with_oom_retry(cached.is_some(), || {
                        track_pipeline_call("graphics", cached.is_some(), &blob_key, slot_slice, || unsafe {
                            host.device.CreateGraphicsPipelineState(&*with_cached(
                                desc,
                                cached,
                                |d, c| d.CachedPSO = c,
                            ))
                        })
                    })
                },
            )
        };
        // Before the host compiles it: a crash in the driver's compiler
        // leaves this line without the "made" line after it.
        tracing::trace!(?shaders, "host pipeline: creating");
        let mut blob_key = [0u8; 16];
        let initial_key = key_for(stage_gs);
        let (pso, shared_pso) = if dedup_live
            && let Some(existing) = shared_pso_get(device_raw, initial_key)
        {
            blob_key = initial_key;
            PSO_DEDUP_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if super::blobs::on_disk_key_now(&blob_key) {
                super::blobs::note_resolved_from_blob();
            }
            (existing.0.clone(), Some(existing))
        } else {
            let rect = rect_gs.is_some();
            let made = with_rect_fallback(
                rect,
                |with_gs| {
                    // Without the rectangle stage: no geometry stage at all; the barycentric one
                    // (never with a rectangle stage) always stays.
                    if rect && !with_gs {
                        desc.GS = D3D12_SHADER_BYTECODE::default();
                    }
                    blob_key = key_for(if rect && !with_gs { None } else { stage_gs });
                    make(&desc, blob_key)
                },
                || super::blobs::passed_over() || super::blobs::blob_only_missed(),
                || {
                    tracing::warn!(?shaders, "host pipeline: refused with the rectangle geometry stage, made again without it");
                    host.log_messages();
                },
            );
            let pso = match made {
                Fallback::Made(pso, with_gs) => {
                    if !with_gs {
                        rect_gs = None;
                    }
                    pso
                }
                // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
                Fallback::PassedOver => {
                    if super::blobs::blob_only_missed() {
                        return (None, false, None);
                    }
                    record_warm_map(blob_key);
                    return (None, true, None);
                }
                Fallback::Refused(e) => {
                    tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                    *refused = true;
                    note_pipeline_refused(&e);
                    host.log_messages();
                    return (None, false, None);
                }
            };
            if dedup_live {
                let (arc, hit) = shared_pso_insert(device_raw, blob_key, pso);
                if hit {
                    PSO_DEDUP_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                (arc.0.clone(), Some(arc))
            } else {
                (pso, None)
            }
        };
        record_warm_map(blob_key);
        if preload_drop {
            return (None, true, keep_pso.then_some(pso));
        }
        tracing::trace!(?shaders, "host pipeline: made");
        crate::host::name(&pso, || format!("{shaders:?}"));
        tracing::trace!(
            ?shaders,
            depth = ?g.depth,
            depth_bounds,
            dsv = g.depth_format.0,
            targets = ?&g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize],
            blend = ?g.blend.RenderTarget[0],
            cull = g.rasterizer.CullMode.0,
            "host pipeline: graphics state"
        );
        let bound = build_stages(&stages, &bindings, &fallbacks, &leans);
        let static_meta = StaticDispatchMeta::of(false, false, &bound);
        let bind_id = register_devloss_pipeline(&bound, false, false);
        (
            Some(HostPipeline {
                compute: false,
                mesh: false,
                static_meta,
                pso,
                first_bind: FirstBind::default(),
                _shared_pso: shared_pso,
                root,
                first_stage_facts: bound.first().map(crate::indirect::FirstStageFacts::new),
                stages: bound,
                name: std::sync::Arc::from(format!("{shaders:?}")),
                slots: g.slots(),
                inputs: g.elements(),
                pair_shader_ok: crate::drawpairs::enabled() && rect_gs.is_none() && bary_gs.is_none()
                    && codes.iter().all(|c| crate::drawpairs::shader_ok(c)),
                rects: rect_gs.is_some(),
                samples: g.samples.Count.max(1),
                sample_mask: g.sample_mask,
                quad_stage: quad_stage.is_some(),
                card_name: std::sync::OnceLock::new(),
            card_program: std::sync::OnceLock::new(),
                first_mesh_bind_pending: std::sync::atomic::AtomicBool::new(false),
                first_mesh_draw_pending: std::sync::atomic::AtomicBool::new(false),
                compute_spec: None,
                bind_id,
                watch: crate::bind_watch::Mark::new(),
                state_info: Some(StateSummary {
                    depth: g.depth,
                    rasterizer: g.rasterizer,
                    blend0: g.blend.RenderTarget[0],
                    depth_bounds,
                }),
                state_cache: std::sync::OnceLock::new(),
            }),
            true,
            None,
        )
    }
}

/// The host's cached pipeline in `cached` (none: an empty one), as a
/// description or a stream gives it at creation (`pipeline::blobs`).
fn cached_pso(cached: Option<&[u8]>) -> D3D12_CACHED_PIPELINE_STATE {
    cached.map_or(D3D12_CACHED_PIPELINE_STATE::default(), |bytes| D3D12_CACHED_PIPELINE_STATE {
        pCachedBlob: bytes.as_ptr().cast(),
        CachedBlobSizeInBytes: bytes.len(),
    })
}

/// A copy of `desc` with `cached` set in it by `set` (`pipeline::blobs`).
/// Bit for bit, and never dropped: the description's root signature is a
/// borrowed pointer that neither copy releases.
fn with_cached<D>(
    desc: &D,
    cached: Option<&[u8]>,
    set: impl FnOnce(&mut D, D3D12_CACHED_PIPELINE_STATE),
) -> std::mem::ManuallyDrop<D> {
    // SAFETY: a plain description; the copy is never dropped (above).
    let mut copy = std::mem::ManuallyDrop::new(unsafe { std::ptr::read(desc) });
    set(&mut copy, cached_pso(cached));
    copy
}

/// A stream subobject: its type, then its description, pointer-aligned.
#[repr(C, align(8))]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

fn stream_pipeline<S>(
    host: &crate::host::Host,
    stream: &mut S,
    blob_key: [u8; 16],
    kind: &str,
    ir_bytes: usize,
    slot_shaders: &[ShaderRef],
) -> windows::core::Result<ID3D12PipelineState> {
    /// The stream with a cached pipeline after its subobjects
    /// (`pipeline::blobs`).
    #[repr(C)]
    struct Cached<S> {
        stream: std::mem::ManuallyDrop<S>,
        cached: Sub<D3D12_CACHED_PIPELINE_STATE>,
    }
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of::<S>(),
        pPipelineStateSubobjectStream: std::ptr::from_mut(stream).cast(),
    };
    let device = host
        .device2()
        .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_NOINTERFACE))?;
    super::blobs::pipeline_key_with_ir(
        &host.device,
        blob_key,
        kind,
        ir_bytes,
        |cached| {
            create_pso_with_oom_retry(cached.is_some(), || match cached {
                // SAFETY: the stream holds whole subobjects pointing at live data.
                None => track_pipeline_call(kind, false, &blob_key, slot_shaders, || unsafe {
                    device.CreatePipelineState(&desc)
                }),
                Some(_) => {
                    let mut with = Cached {
                        // SAFETY: subobjects of plain data and borrowed
                        // pointers, copied bit for bit and never dropped.
                        stream: std::mem::ManuallyDrop::new(unsafe { std::ptr::read(&*stream) }),
                        cached: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO, cached_pso(cached)),
                    };
                    let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
                        SizeInBytes: size_of::<Cached<S>>(),
                        pPipelineStateSubobjectStream: std::ptr::from_mut(&mut with).cast(),
                    };
                    // SAFETY: as above; the cached blob outlives the call.
                    track_pipeline_call(kind, true, &blob_key, slot_shaders, || unsafe {
                        device.CreatePipelineState(&desc)
                    })
                }
            })
        },
    )
}

/// A graphics pipeline enabling the depth bounds test: `D3D12_GRAPHICS_PIPELINE_STATE_DESC`
/// has no field for `DepthBoundsTestEnable`, so it is created and loaded as a
/// pipeline-state stream with `DEPTH_STENCIL1`.
fn graphics_depth_bounds_pipeline(
    host: &crate::host::Host,
    root: &ID3D12RootSignature,
    d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC1,
    blob_key: [u8; 16],
    slot_shaders: &[ShaderRef],
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream {
        root: Sub<*mut std::ffi::c_void>,
        vs: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D3D12_DEPTH_STENCIL_DESC1>,
        input: Sub<D3D12_INPUT_LAYOUT_DESC>,
        strip_cut: Sub<D3D12_INDEX_BUFFER_STRIP_CUT_VALUE>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
    }
    #[repr(C)]
    struct StreamGs {
        base: Stream,
        gs: Sub<D3D12_SHADER_BYTECODE>,
    }
    let targets = D3D12_RT_FORMAT_ARRAY {
        RTFormats: d.RTVFormats,
        NumRenderTargets: d.NumRenderTargets,
    };
    let base = Stream {
        root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
        vs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, d.VS),
        ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, d.PS),
        blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, d.BlendState),
        mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, d.SampleMask),
        raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, d.RasterizerState),
        depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth),
        input: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, d.InputLayout),
        strip_cut: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE, d.IBStripCutValue),
        topology: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, d.PrimitiveTopologyType),
        targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets),
        dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, d.DSVFormat),
        samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, d.SampleDesc),
    };
    let ir_bytes = d
        .VS
        .BytecodeLength
        .saturating_add(d.PS.BytecodeLength)
        .saturating_add(d.GS.BytecodeLength);
    if d.GS.pShaderBytecode.is_null() {
        let mut stream = base;
        stream_pipeline(host, &mut stream, blob_key, "graphics", ir_bytes, slot_shaders)
    } else {
        let mut stream = StreamGs {
            base,
            gs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, d.GS),
        };
        stream_pipeline(host, &mut stream, blob_key, "graphics", ir_bytes, slot_shaders)
    }
}

/// A mesh pipeline from the title's graphics state: the pipeline-state
/// stream form (no input layout).
///
/// The stream names a triangle topology, which D3D12 does not need for a
/// mesh shader but the debug layer wants to agree with the shader (1323).
/// The translation makes triangle mesh shaders only (`mesh_prologue`
/// refuses others). `raster` stands for the state's own ([`mesh_raster`]).
#[allow(clippy::too_many_arguments)]
fn mesh_pipeline(
    host: &crate::host::Host,
    root: &ID3D12RootSignature,
    ms: D3D12_SHADER_BYTECODE,
    ps: D3D12_SHADER_BYTECODE,
    g: &GraphicsState,
    raster: D3D12_RASTERIZER_DESC,
    sample_mask: u32,
    depth_bounds: bool,
    blob_key: [u8; 16],
    slot_shaders: &[ShaderRef],
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream<D> {
        root: Sub<*mut std::ffi::c_void>,
        ms: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
    }
    let ir_bytes = ms.BytecodeLength.saturating_add(ps.BytecodeLength);
    let build = |depth: Sub<_>| {
        let mut stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, raster),
            depth,
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        stream_pipeline(host, &mut stream, blob_key, "mesh", ir_bytes, slot_shaders)
    };
    if depth_bounds {
        let mut stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, raster),
            depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, g.depth1()),
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        stream_pipeline(host, &mut stream, blob_key, "mesh", ir_bytes, slot_shaders)
    } else {
        build(Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth))
    }
}

/// Ensures the very first pipeline creation on this card is logged once before
/// invoking the driver.
static FIRST_PIPELINE_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Which creations get a log line of their own, written to the drive before the driver is
/// called. It is for the ways Intel's compiler ends the process past every handler of ours
/// (`0xC0000409`): the last line names what it was at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum PipelineTrace {
    Off = 1,
    /// Those the compiler is asked for, which take far longer than the line. Loads from a blob
    /// and root signatures never reach it: thousands at a start, and in play on the title's own
    /// threads. The crash record has the last of them ([`RECENT`]).
    Compiles = 2,
    All = 3,
}

impl PipelineTrace {
    fn writes(self, compiles: bool) -> bool {
        match self {
            PipelineTrace::Off => false,
            PipelineTrace::Compiles => compiles,
            PipelineTrace::All => true,
        }
    }
}

/// Parses `XIAOHU_PIPELINE_TRACE` / `VICTORY_PIPELINE_TRACE` (`1`/`on`/`true`/`yes`
/// writes every creation on any card, `compiles` those that are compiled;
/// `0`/`off`/`false`/`no` turns off even on Intel; unset: `compiles` on Intel
/// adapters only).
pub(crate) fn parse_pipeline_trace(raw: Option<&str>, is_intel: bool) -> PipelineTrace {
    match raw
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("1" | "true" | "on" | "yes") => PipelineTrace::All,
        Some("0" | "false" | "off" | "no") => PipelineTrace::Off,
        Some("compiles") => PipelineTrace::Compiles,
        _ if is_intel => PipelineTrace::Compiles,
        _ => PipelineTrace::Off,
    }
}

/// Cached [`PipelineTrace`] (`0` = uninitialized).
static PIPELINE_TRACE_STATE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

/// Which creations are traced (Intel adapters by default; `XIAOHU_PIPELINE_TRACE=1`
/// forces on for any card, `=0` disables).
#[inline]
fn pipeline_trace() -> PipelineTrace {
    match PIPELINE_TRACE_STATE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => PipelineTrace::Off,
        2 => PipelineTrace::Compiles,
        3 => PipelineTrace::All,
        _ => init_pipeline_trace(),
    }
}

/// Whether creations are traced at all, and the startup diagnostics logged.
#[inline]
pub(crate) fn pipeline_trace_enabled() -> bool {
    pipeline_trace() != PipelineTrace::Off
}

/// `shaders` go to the driver now: remembered for a crash record, and a line in the log where
/// [`PipelineTrace`] says so.
#[inline]
fn trace_creation(kind: InFlightKind, pipeline_kind: &str, cached_blob: bool, tid: u32, shaders: &[ShaderRef], now_us: u64) {
    let trace = pipeline_trace();
    if trace == PipelineTrace::Off {
        return;
    }
    RECENT.note(tid, kind, cached_blob, shaders, now_us);
    if trace.writes(kind == InFlightKind::Pipeline && !cached_blob) {
        tracing::info!("{}", format_pipeline_trace_line(kind, pipeline_kind, cached_blob, tid, shaders));
        xiaohu_core::logging::flush_pipeline_breadcrumb();
    }
}

#[cold]
fn init_pipeline_trace() -> PipelineTrace {
    let raw = std::env::var("XIAOHU_PIPELINE_TRACE")
        .or_else(|_| std::env::var("VICTORY_PIPELINE_TRACE"))
        .ok();
    let trace = parse_pipeline_trace(raw.as_deref(), crate::intelgen::is_intel_host());
    // Only cache once the host adapter vendor ID is known (or an explicit env
    // override was given) so an early call before device creation cannot latch
    // `is_intel = false`.
    if raw.is_some()
        || crate::intelgen::test_vendor_intel()
        || crate::device::adapter_vendor_id() != 0
    {
        PIPELINE_TRACE_STATE.store(trace as u8, std::sync::atomic::Ordering::Release);
    }
    trace
}

/// Formats a shader slice with explicit `(replacement)` or `(translated)` origin
/// for every stage.
fn format_trace_shaders(shaders: &[ShaderRef]) -> String {
    use std::fmt::Write as _;
    if shaders.is_empty() {
        return "none".to_owned();
    }
    let mut out = String::with_capacity(shaders.len() * 38);
    for (i, s) in shaders.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let origin = if s.replaced { "replacement" } else { "translated" };
        let _ = write!(out, "{} {:016x} ({origin})", s.stage.as_str(), s.hash);
    }
    out
}

/// Formats the single flushed log line emitted before every D3D12
/// `Create*PipelineState` or `CreateRootSignature` call that
/// [`trace_creation`] writes one for.
pub(crate) fn format_pipeline_trace_line(
    kind: InFlightKind,
    pipeline_kind: &str,
    cached_blob: bool,
    tid: u32,
    shaders: &[ShaderRef],
) -> String {
    let list = format_trace_shaders(shaders);
    match kind {
        InFlightKind::Pipeline => {
            let blob = if cached_blob { "cached blob" } else { "no blob" };
            format!("pipelines: trace: creating {pipeline_kind} pipeline ({blob}): thread {tid} [{list}]")
        }
        InFlightKind::RootSignature => {
            format!("pipelines: trace: creating root signature: thread {tid} [{list}]")
        }
    }
}

/// Formats the one-line startup diagnostic summary emitted on Intel cards (or
/// when `XIAOHU_PIPELINE_TRACE=1`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn format_startup_diag_line(
    adapter: &str,
    device_id: u32,
    driver_version: &str,
    wave_min: u32,
    wave_max: u32,
    shader_model: &str,
    mesh_shaders: bool,
    view_heap: u32,
    serialized: bool,
    amd_switches: &str,
    intel_switches: &str,
) -> String {
    format!(
        "pipelines: diag: adapter=\"{adapter}\" device_id={device_id:#06x} driver={driver_version} \
         wave_lanes={wave_min}..{wave_max} shader_model={shader_model} mesh_shaders={mesh_shaders} \
         view_heap={view_heap} serialized={serialized} amd_switches={amd_switches} intel_switches={intel_switches}"
    )
}

/// Logs the startup diagnostic line once when [`pipeline_trace_enabled`] is
/// active (Intel by default, or forced via `XIAOHU_PIPELINE_TRACE=1`).
pub(crate) fn log_pipeline_trace_startup(host: &crate::host::Host, view_heap: u32) {
    if !pipeline_trace_enabled() {
        return;
    }
    let adapter = host.adapter_name();
    let device_id = crate::device::adapter_device_id();
    let driver = host.driver_version_string();
    let (wave_min, wave_max) = host.wave_lane_counts();
    let shader_model = host.highest_shader_model_string();
    let mesh = host.mesh_shaders();
    let serialized = super::pipelines_serialized();
    let amd_switches = crate::amdgen::active_amd_switches_summary();
    let intel_switches = crate::intelgen::active_intel_switches_summary();
    let line = format_startup_diag_line(
        &adapter,
        device_id,
        &driver,
        wave_min,
        wave_max,
        &shader_model,
        mesh,
        view_heap,
        serialized,
        &amd_switches,
        &intel_switches,
    );
    tracing::info!("{line}");
    xiaohu_core::logging::flush_pipeline_breadcrumb();
}

fn shader_translation_cached(s: &Shader, quad: bool) -> bool {
    if quad {
        s.quad.get().is_some()
    } else {
        s.translated.get().is_some()
    }
}

/// When `XIAOHU_PIPELINE_AHEAD` is on and a two-stage pipeline encounters two
/// untranslated shaders on first use, translate both concurrently so the slower
/// stage overlaps the faster one instead of running serially.
fn pretranslate_pair_if_cold(stage_refs: &[(&Arc<Shader>, D3D12_SHADER_VISIBILITY, bool)]) {
    if !crate::perf_flags::pipeline_ahead() || stage_refs.len() != 2 {
        return;
    }
    let (s0, _, q0) = stage_refs[0];
    let (s1, _, q1) = stage_refs[1];
    if Arc::ptr_eq(s0, s1) && q0 == q1 {
        return;
    }
    if shader_translation_cached(s0, q0) || shader_translation_cached(s1, q1) {
        return;
    }
    std::thread::scope(|scope| {
        let handle = scope.spawn(move || {
            let _ = translation(s1, q1);
        });
        let _ = translation(s0, q0);
        let _ = handle.join();
    });
}

/// Records the active shaders in [`IN_FLIGHT`] right before a D3D12
/// `Create*PipelineState` call and clears the slot right after. Logs the very
/// first creation on this card before calling the driver, logs and flushes
/// those [`trace_creation`] writes a line for, and logs any
/// creation taking 2 seconds or longer (if not already logged by the progress
/// thread), so even a fail-fast (`0xC0000409`) exit leaves the shader names in
/// the log.
#[inline]
pub(super) fn track_pipeline_call<T>(
    pipeline_kind: &str,
    cached_blob: bool,
    blob_key: &[u8; 16],
    shaders: &[ShaderRef],
    f: impl FnOnce() -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    let tid = crate::host::thread_id();
    let started = crate::host::now_us();
    let _hitch = crate::hitch::Kind::Pipeline.enter();
    let _hitch_detail = super::hitch_detail::enter_pso(super::make::is_pipeline_worker(), !cached_blob);
    let _trace = crate::slowtrace::Kind::Pipeline.enter();
    if !FIRST_PIPELINE_LOGGED.load(std::sync::atomic::Ordering::Relaxed)
        && !FIRST_PIPELINE_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        let desc = xiaohu_core::pipeline_in_flight::format_shaders(shaders);
        tracing::info!(
            "pipelines: the first creation on this card: thread {tid} [{desc}]"
        );
    }
    trace_creation(InFlightKind::Pipeline, pipeline_kind, cached_blob, tid, shaders, started);
    let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreatePipelineState);
    if !cached_blob {
        super::make::crash_journal::prepare();
    }
    // Never both locks. Which one a load from a blob takes changes once, when
    // the start's pipelines are made.
    let one_call = cached_blob && super::make::first_start::one_driver_call();
    let _igc = (!cached_blob || one_call).then(crate::intelgen::igc_lock).flatten();
    let _blob = (cached_blob && !one_call).then(crate::intelgen::blob_load_lock).flatten();
    // After Intel's lock: what waits for it is not in the compiler yet.
    let compiling = if cached_blob {
        None
    } else {
        match super::make::crash_journal::ask(blob_key, shaders) {
            super::make::crash_journal::Asked::Go(compiling) => compiling,
            super::make::crash_journal::Asked::LeftOut => {
                return Err(windows::core::Error::from(super::blobs::TWIN_LOST));
            }
        }
    };
    let child_trace = super::make::preload_process::child_active() && pipeline_trace_enabled();
    if child_trace {
        tracing::info!(pid = std::process::id(), tid, pipeline_kind, cached_blob,
            time_us = crate::host::now_us(), "offline native pipeline create entered");
    }
    let guard = IN_FLIGHT.enter(tid, InFlightKind::Pipeline, shaders, started);
    let result = f();
    if let Some(compiling) = compiling
        && result.as_ref().is_err_and(device_gone)
    {
        compiling.lost();
    }
    if child_trace {
        tracing::info!(pid = std::process::id(), tid, pipeline_kind,
            hr = result.as_ref().err().map_or(0, |e| e.code().0),
            time_us = crate::host::now_us(), "offline native pipeline create returned");
    }
    let elapsed_us = crate::host::now_us().saturating_sub(started);
    if elapsed_us >= IN_FLIGHT_SLOW_US && guard.mark_slow_logged() {
        let desc = xiaohu_core::pipeline_in_flight::format_shaders(shaders);
        let created = IN_FLIGHT.created_count();
        tracing::info!(
            ms = elapsed_us / 1000,
            "pipelines: being made: thread {tid} [{desc}] (pipelines created: {created}) (took {:.1}s)",
            elapsed_us as f64 / 1_000_000.0
        );
    }
    drop(guard);
    if result.is_ok() {
        IN_FLIGHT.note_created();
    }
    result
}

/// Whether a creation failed because the device is gone, whatever it says.
fn device_gone(error: &windows::core::Error) -> bool {
    super::blobs::device_lost(error.code())
        // SAFETY: a plain query.
        || host().is_some_and(|h| unsafe { h.device.GetDeviceRemovedReason() }.is_err())
}

/// Records the active shaders in [`IN_FLIGHT`] across a D3D12
/// `CreateRootSignature` call and clears the slot right after. Logs and flushes
/// the creation beforehand with `XIAOHU_PIPELINE_TRACE=1` ([`trace_creation`]).
#[inline]
fn track_root_call<T>(shaders: &[ShaderRef], f: impl FnOnce() -> T) -> T {
    let tid = crate::host::thread_id();
    let started = crate::host::now_us();
    trace_creation(InFlightKind::RootSignature, "root", false, tid, shaders, started);
    let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateRootSignature);
    let _guard = IN_FLIGHT.enter(tid, InFlightKind::RootSignature, shaders, started);
    f()
}

/// `HRESULT` value for `E_OUTOFMEMORY` (`0x8007000E`).
const E_OUTOFMEMORY_HR: i32 = 0x8007_000E_u32 as i32;

/// Number of D3D12 pipeline creations retried after transient `E_OUTOFMEMORY`.
static PSO_OOM_RETRY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Number of D3D12 pipelines refused for want of memory (`E_OUTOFMEMORY` / `0x8007000E`).
static PSO_REFUSED_OOM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Pure formatter for the runtime warning when a pipeline is refused for want
/// of memory while hardware ray tracing is on by default on this card.
pub(crate) fn rt_default_oom_refusal_message(
    decision: crate::hwrt_policy::HwRtDecision,
    refused_count: u64,
) -> Option<String> {
    if !decision.is_default_on() || refused_count == 0 {
        return None;
    }
    Some(format!(
        "ray tracing was on by default on this card and {refused_count} pipelines were refused: turn it off in the F1 menu"
    ))
}

fn note_pipeline_refused(err: &windows::core::Error) {
    if err.code().0 != E_OUTOFMEMORY_HR {
        return;
    }
    let count = PSO_REFUSED_OOM.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if let Some(msg) = rt_default_oom_refusal_message(crate::hwrt_policy::decision(), count)
        && (count == 1 || count.is_power_of_two() || count.is_multiple_of(10))
    {
        tracing::warn!(refused = count, "{msg}");
    }
}

/// Logs the final OOM pipeline-refusal warning at shutdown when ray tracing
/// was on by default on this card and at least one pipeline was refused.
pub(super) fn log_oom_refused_summary() {
    let count = PSO_REFUSED_OOM.load(std::sync::atomic::Ordering::Relaxed);
    if let Some(msg) = rt_default_oom_refusal_message(crate::hwrt_policy::decision(), count) {
        tracing::warn!(refused = count, "{msg}");
    }
}

/// What all the longer waits of [`oom_waits`] may take in a run. A PC that
/// stays out of memory waits no more after it.
static OOM_PATIENCE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(30_000);

/// The pauses, in ms, before each new try of a creation that ran out of
/// memory. A pipeline given up is given up for the run, and what is drawn
/// with it stays missing, while the memory comes back as soon as the other
/// compilers finish: a worker nobody waits for gives that seconds
/// ([`oom_pause`]).
fn oom_waits(patience_ms: u64) -> &'static [u64] {
    const LONG: &[u64] = &[20, 250, 1000, 2000];
    if patience_ms >= LONG.iter().sum::<u64>() { LONG } else { &LONG[..1] }
}

/// One pause of `ms` by `sleep`, in steps of 20 ms, ended after the first step
/// a thread of the title is `held_up` by the creation at: a frame stands 80 ms
/// for all the pauses of a creation, not seconds. How long it was.
fn oom_pause(ms: u64, held_up: impl Fn() -> bool, mut sleep: impl FnMut(u64)) -> u64 {
    let mut slept = 0;
    while slept < ms && (slept == 0 || !held_up()) {
        let step = (ms - slept).min(20);
        sleep(step);
        slept += step;
    }
    slept
}

/// Tries a D3D12 `Create*PipelineState` call again when the driver returns
/// `E_OUTOFMEMORY` (`0x8007000E`), after each pause of [`oom_waits`]. When
/// `cached` is true and the last try still fails with it, returns the error so
/// `super::blobs::pipeline` drops the cached blob and retries without one.
fn create_pso_with_oom_retry(
    cached: bool,
    create: impl FnMut() -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    use std::sync::atomic::Ordering::Relaxed;
    let waits = oom_waits(OOM_PATIENCE_MS.load(Relaxed));
    retry_on_oom(waits, create, |ms| {
        let retries = PSO_OOM_RETRY.fetch_add(1, Relaxed) + 1;
        tracing::warn!(
            retries,
            cached,
            ms,
            "host pipeline: Create*PipelineState returned E_OUTOFMEMORY, sleeping and retrying"
        );
        crate::heaps::give_back_kept_uploads(0);
        let slept = oom_pause(ms, super::make::holds_up_the_title, |ms| {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        });
        let _ = OOM_PATIENCE_MS.fetch_update(Relaxed, Relaxed, |left| Some(left.saturating_sub(slept)));
    })
}

/// `create`, and again after each of `waits` while it fails for want of memory.
fn retry_on_oom<T>(
    waits: &[u64],
    mut create: impl FnMut() -> windows::core::Result<T>,
    mut pause: impl FnMut(u64),
) -> windows::core::Result<T> {
    let mut made = create();
    for &ms in waits {
        if !made.as_ref().is_err_and(|e| e.code().0 == E_OUTOFMEMORY_HR) {
            break;
        }
        pause(ms);
        made = create();
    }
    made
}

/// Wrapper for caching immutable D3D12 root signatures across threads.
/// Per D3D12 specification, `ID3D12RootSignature` is immutable and free-threaded after creation.
#[derive(Clone)]
struct CachedRootSig(ID3D12RootSignature);
// SAFETY: `ID3D12RootSignature` is an immutable COM interface with thread-safe AddRef/Release.
unsafe impl Send for CachedRootSig {}
// SAFETY: as above.
unsafe impl Sync for CachedRootSig {}

/// Deterministic 32-byte BLAKE3 digest of a canonical root signature description
/// so pipelines sharing an identical root layout reuse one `ID3D12RootSignature`
/// instead of calling `D3D12SerializeVersionedRootSignature` + `CreateRootSignature`
/// tens of thousands of times.
fn root_signature_hash(
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    compute: bool,
    deny: D3D12_ROOT_SIGNATURE_FLAGS,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&[u8::from(compute)]);
    h.update(&deny.0.to_le_bytes());
    h.update(&(params.len() as u32).to_le_bytes());
    for p in params {
        h.update(&p.ParameterType.0.to_le_bytes());
        h.update(&p.ShaderVisibility.0.to_le_bytes());
        // SAFETY: reading the active union member corresponding to `p.ParameterType`.
        unsafe {
            match p.ParameterType {
                D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => {
                    let c = p.Anonymous.Constants;
                    h.update(&c.ShaderRegister.to_le_bytes());
                    h.update(&c.RegisterSpace.to_le_bytes());
                    h.update(&c.Num32BitValues.to_le_bytes());
                }
                D3D12_ROOT_PARAMETER_TYPE_CBV
                | D3D12_ROOT_PARAMETER_TYPE_SRV
                | D3D12_ROOT_PARAMETER_TYPE_UAV => {
                    let d = p.Anonymous.Descriptor;
                    h.update(&d.ShaderRegister.to_le_bytes());
                    h.update(&d.RegisterSpace.to_le_bytes());
                    h.update(&d.Flags.0.to_le_bytes());
                }
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => {
                    let t = p.Anonymous.DescriptorTable;
                    h.update(&t.NumDescriptorRanges.to_le_bytes());
                    if !t.pDescriptorRanges.is_null() && t.NumDescriptorRanges > 0 {
                        let ranges = std::slice::from_raw_parts(
                            t.pDescriptorRanges,
                            t.NumDescriptorRanges as usize,
                        );
                        for r in ranges {
                            h.update(&r.RangeType.0.to_le_bytes());
                            h.update(&r.NumDescriptors.to_le_bytes());
                            h.update(&r.BaseShaderRegister.to_le_bytes());
                            h.update(&r.RegisterSpace.to_le_bytes());
                            h.update(&r.Flags.0.to_le_bytes());
                            h.update(&r.OffsetInDescriptorsFromTableStart.to_le_bytes());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    h.update(&(samplers.len() as u32).to_le_bytes());
    for s in samplers {
        h.update(&s.Filter.0.to_le_bytes());
        h.update(&s.AddressU.0.to_le_bytes());
        h.update(&s.AddressV.0.to_le_bytes());
        h.update(&s.AddressW.0.to_le_bytes());
        h.update(&s.MipLODBias.to_bits().to_le_bytes());
        h.update(&s.MaxAnisotropy.to_le_bytes());
        h.update(&s.ComparisonFunc.0.to_le_bytes());
        h.update(&s.BorderColor.0.to_le_bytes());
        h.update(&s.MinLOD.to_bits().to_le_bytes());
        h.update(&s.MaxLOD.to_bits().to_le_bytes());
        h.update(&s.ShaderRegister.to_le_bytes());
        h.update(&s.RegisterSpace.to_le_bytes());
        h.update(&s.ShaderVisibility.0.to_le_bytes());
    }
    *h.finalize().as_bytes()
}

fn user_data_param(dwords: u32, visibility: D3D12_SHADER_VISIBILITY) -> D3D12_ROOT_PARAMETER1 {
    D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: USER_DATA_SPACE,
                Num32BitValues: dwords,
            },
        },
        ShaderVisibility: visibility,
    }
}

/// Pushes one user-data root constants parameter per stage of `stages`
/// (`(dwords, visibility)`, none where `dwords == 0`) onto `params`, before
/// any root view, and returns each stage's `(root index, dwords)`.
pub(crate) fn hoist_user_data(
    params: &mut Vec<D3D12_ROOT_PARAMETER1>,
    stages: &[(u32, D3D12_SHADER_VISIBILITY)],
) -> Vec<Option<(u32, u32)>> {
    stages
        .iter()
        .map(|&(dwords, visibility)| {
            (dwords > 0).then(|| {
                let at = params.len() as u32;
                params.push(user_data_param(dwords, visibility));
                (at, dwords)
            })
        })
        .collect()
}

/// On AMD (`is_amd()`), place every stage's user-data root constants ahead of
/// any stage's root views. Temporary A/B kill-switch `XIAOHU_ROOT_CONSTANTS_FIRST=0`
/// (or `VICTORY_ROOT_CONSTANTS_FIRST=0`) disables this for comparison; remove the
/// env var once RX 9070 XT A/B confirms the win. Never enabled when `!is_amd`.
fn constants_first(is_amd: bool) -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    is_amd
        && !*DISABLED.get_or_init(|| {
            std::env::var_os("XIAOHU_ROOT_CONSTANTS_FIRST")
                .or_else(|| std::env::var_os("VICTORY_ROOT_CONSTANTS_FIRST"))
                .is_some_and(|v| v == "0")
        })
}

/// On AMD (`is_amd()`), set `D3D12_ROOT_SIGNATURE_FLAG_DENY_*_SHADER_ROOT_ACCESS`
/// for graphics stages absent from the pipeline. Temporary A/B kill-switch
/// `XIAOHU_ROOT_DENY_UNUSED=0` (or `VICTORY_ROOT_DENY_UNUSED=0`) disables this for
/// comparison; remove the env var once RX 9070 XT A/B confirms the win. Never
/// enabled when `!is_amd`.
fn deny_unused_stages(is_amd: bool) -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    is_amd
        && !*DISABLED.get_or_init(|| {
            std::env::var_os("XIAOHU_ROOT_DENY_UNUSED")
                .or_else(|| std::env::var_os("VICTORY_ROOT_DENY_UNUSED"))
                .is_some_and(|v| v == "0")
        })
}

/// Root dwords one AMD graphics stage can take before the driver spills the
/// rest of its root arguments to memory: an estimate of the user-data SGPRs
/// left after the ones the driver keeps for itself (heap bases, spill table
/// pointer), not a documented limit. It only drives the debug note in
/// `note_root_cost`.
const ROOT_DWORD_BUDGET: u32 = 13;

/// `(total_dwords, max_stage_dwords)` across `params` using D3D12 root cost
/// rules (constants = `Num32BitValues`, descriptor table = 1, root view = 2).
pub(crate) fn root_cost(params: &[D3D12_ROOT_PARAMETER1]) -> (u32, u32) {
    let mut total = 0u32;
    let mut all = 0u32;
    let mut vs = 0u32;
    let mut ms = 0u32;
    let mut ps = 0u32;
    for p in params {
        // SAFETY: `ParameterType` selects the active union field.
        let cost = unsafe {
            match p.ParameterType {
                D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => p.Anonymous.Constants.Num32BitValues,
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => 1,
                _ => 2,
            }
        };
        total += cost;
        match p.ShaderVisibility {
            D3D12_SHADER_VISIBILITY_ALL => all += cost,
            D3D12_SHADER_VISIBILITY_VERTEX => vs += cost,
            D3D12_SHADER_VISIBILITY_MESH => ms += cost,
            D3D12_SHADER_VISIBILITY_PIXEL => ps += cost,
            // Translated pipelines give geometry, hull, domain and
            // amplification no root parameter of their own, so the
            // per-stage maximum leaves them out; they still count in `total`.
            _ => {}
        }
    }
    let most = all + vs.max(ms).max(ps);
    (total, most)
}

/// Whether a stage's root view `slot` of `kind` is a one-view table (one root
/// dword) rather than a root descriptor (two). A table: the title's root UAVs,
/// a view of the buffer's host copy whose size bounds the shader's writes, and
/// our table lists (`SLOT_TABLES`), which the view of the scratch chunk bounds.
/// Everything else is a root descriptor: the title's root SRVs and constant
/// views, at their bytes in the host copy (`crate::draw`), and ours (the tables
/// of strides and of raw view shifts, the directory of title memory by address
/// and its fault notes, ray tracing's).
fn tabled(kind: D3D12_ROOT_PARAMETER_TYPE, slot: u8) -> bool {
    if kind == D3D12_ROOT_PARAMETER_TYPE_UAV {
        !(slot == xiaohu_shader::emit::SLOT_FAULTS
            || slot == xiaohu_shader::emit::sites::SLOT_RT_COUNTS
            || crate::rt::is_positions_slot(slot))
    } else {
        kind == D3D12_ROOT_PARAMETER_TYPE_SRV && slot == xiaohu_shader::emit::SLOT_TABLES
    }
}

/// The largest root signature made, in dwords, said when it grows past 48;
/// one past the 64 D3D12 allows (the pipeline then fails) is a warning. The
/// translator keeps each stage's user data under a cap (`user_words_cap`)
/// chosen so that this does not happen.
fn note_root_total(params: &[D3D12_ROOT_PARAMETER1]) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static MOST: AtomicU32 = AtomicU32::new(48);
    let (total, _) = root_cost(params);
    if total > MOST.fetch_max(total, Ordering::Relaxed) {
        if total > 64 {
            tracing::warn!(total, "root signature: past the 64 dwords D3D12 allows, the pipeline fails");
        } else {
            tracing::info!(total, "root signature: the largest so far, in dwords of 64");
        }
    }
}

fn note_root_cost(params: &[D3D12_ROOT_PARAMETER1]) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static PIPELINES: AtomicU64 = AtomicU64::new(0);
    static OVER_BUDGET: AtomicU64 = AtomicU64::new(0);
    let n = PIPELINES.fetch_add(1, Ordering::Relaxed) + 1;
    let (total, most) = root_cost(params);
    if most > ROOT_DWORD_BUDGET {
        let over = OVER_BUDGET.fetch_add(1, Ordering::Relaxed) + 1;
        if over.is_power_of_two() {
            tracing::debug!(
                total_dwords = total,
                max_stage_dwords = most,
                budget = ROOT_DWORD_BUDGET,
                over_budget = over,
                pipelines = n,
                "amd root signature exceeds 13-dword user-data budget"
            );
        }
    }
}

/// The stages a graphics root signature denies root access to: those no
/// translated pipeline runs (hull, domain, amplification), plus any of vertex,
/// mesh, and pixel absent from `visible`. Geometry access is kept because
/// `rect_list_gs` may be attached after the root signature is created.
pub(crate) fn denied_stages(visible: &[D3D12_SHADER_VISIBILITY]) -> D3D12_ROOT_SIGNATURE_FLAGS {
    let mut deny = D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS;
    for (stage, flag) in [
        (D3D12_SHADER_VISIBILITY_VERTEX, D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS),
        (D3D12_SHADER_VISIBILITY_MESH, D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS),
        (D3D12_SHADER_VISIBILITY_PIXEL, D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS),
    ] {
        if !visible.contains(&stage) {
            deny |= flag;
        }
    }
    deny
}

fn root_signature(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    compute: bool,
    deny: D3D12_ROOT_SIGNATURE_FLAGS,
    slot_shaders: &[ShaderRef],
) -> windows::core::Result<(ID3D12RootSignature, Arc<[u8]>)> {
    use std::collections::HashMap;
    use std::sync::{OnceLock, RwLock};
    use windows::core::Interface;

    type CacheKey = (usize, [u8; 32]);
    static CACHE: OnceLock<RwLock<HashMap<CacheKey, (CachedRootSig, Arc<[u8]>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    let key = (
        device.as_raw() as usize,
        root_signature_hash(params, samplers, compute, deny),
    );
    if let Some((sig, blob)) = cache.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Ok((sig.0.clone(), blob.clone()));
    }
    let input = if compute {
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    } else {
        D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: windows::Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: input
                    | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED
                    | deny,
            },
        },
    };
    // SAFETY: the description points at live arrays; the blob is read in
    // full before it is released.
    let (sig, bytes): (ID3D12RootSignature, Arc<[u8]>) = track_root_call(slot_shaders, || unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!("host root signature: not serialized: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let raw =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        Ok((device.CreateRootSignature(0, raw)?, Arc::<[u8]>::from(raw)))
    })?;
    let mut map = cache.write().unwrap_or_else(|e| e.into_inner());
    let (entry_sig, entry_blob) = map
        .entry(key)
        .or_insert_with(|| (CachedRootSig(sig.clone()), bytes.clone()));
    Ok((entry_sig.0.clone(), entry_blob.clone()))
}

#[cfg(test)]
mod quad_mask_tests {
    use super::*;

    /// A state that takes the quad mask: depth test on, depth format 20
    /// (`DXGI_FORMAT_D32_FLOAT_S8X24_UINT`), triangles, one sample.
    fn eligible() -> GraphicsState {
        let mut g = GraphicsState::default();
        g.depth.DepthEnable = true.into();
        g.depth_format = DXGI_FORMAT(20);
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE(3);
        g.samples.Count = 1;
        g
    }

    #[test]
    fn takes_quad_mask_accepts_depth_tested_single_sample_triangles() {
        assert!(eligible().takes_quad_mask());
    }

    #[test]
    fn takes_quad_mask_rejects_each_other_case() {
        let mut g = eligible();
        g.depth.DepthEnable = false.into();
        assert!(!g.takes_quad_mask(), "depth test off");

        let mut g = eligible();
        g.depth_format = DXGI_FORMAT(40); // D32_FLOAT
        assert!(!g.takes_quad_mask(), "other depth format");
        g.depth_format = DXGI_FORMAT(0);
        assert!(!g.takes_quad_mask(), "no depth format");

        for topology in [0, 1, 2, 4] {
            let mut g = eligible();
            g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE(topology);
            assert!(!g.takes_quad_mask(), "topology type {topology}");
        }

        for count in [2, 4, 8] {
            let mut g = eligible();
            g.samples.Count = count;
            assert!(!g.takes_quad_mask(), "{count} samples");
        }
    }

    #[test]
    fn the_default_state_does_not_take_the_quad_mask() {
        // Topology undefined and no depth format: not prewarmed.
        assert!(!GraphicsState::default().takes_quad_mask());
    }
}

#[cfg(test)]
mod pipeline_trace_tests {
    use super::*;

    #[test]
    fn parse_pipeline_trace_defaults_to_intel_and_honors_overrides() {
        assert_eq!(parse_pipeline_trace(None, true), PipelineTrace::Compiles);
        assert_eq!(parse_pipeline_trace(None, false), PipelineTrace::Off);
        for on in ["1", " on ", "TRUE", "yes"] {
            assert_eq!(parse_pipeline_trace(Some(on), false), PipelineTrace::All, "{on:?}");
            assert_eq!(parse_pipeline_trace(Some(on), true), PipelineTrace::All, "{on:?}");
        }
        for off in ["0", " off ", "FALSE", "no"] {
            assert_eq!(parse_pipeline_trace(Some(off), true), PipelineTrace::Off, "{off:?}");
        }
        assert_eq!(parse_pipeline_trace(Some("compiles"), false), PipelineTrace::Compiles);
        assert_eq!(parse_pipeline_trace(Some("invalid"), true), PipelineTrace::Compiles);
        assert_eq!(parse_pipeline_trace(Some("invalid"), false), PipelineTrace::Off);
    }

    #[test]
    fn a_line_is_written_for_what_the_compiler_is_asked_for() {
        for compiles in [false, true] {
            assert!(!PipelineTrace::Off.writes(compiles));
            assert_eq!(PipelineTrace::Compiles.writes(compiles), compiles);
            assert!(PipelineTrace::All.writes(compiles));
        }
    }

    #[test]
    fn pipeline_trace_line_formats_all_stages_and_origins() {
        let cs = [ShaderRef {
            stage: InFlightStage::Compute,
            hash: 0x0238_4a60_fda6_f2d0,
            replaced: false,
        }];
        assert_eq!(
            format_pipeline_trace_line(InFlightKind::Pipeline, "compute", false, 4216, &cs),
            "pipelines: trace: creating compute pipeline (no blob): thread 4216 [compute 02384a60fda6f2d0 (translated)]"
        );
        let mp = [
            ShaderRef {
                stage: InFlightStage::Mesh,
                hash: 0x1a2b_3c4d_5e6f_7081,
                replaced: false,
            },
            ShaderRef {
                stage: InFlightStage::Pixel,
                hash: 0x0000_0000_0000_00ff,
                replaced: true,
            },
        ];
        assert_eq!(
            format_pipeline_trace_line(InFlightKind::Pipeline, "mesh", true, 99, &mp),
            "pipelines: trace: creating mesh pipeline (cached blob): thread 99 [mesh 1a2b3c4d5e6f7081 (translated), pixel 00000000000000ff (replacement)]"
        );
        assert_eq!(
            format_pipeline_trace_line(InFlightKind::RootSignature, "root", false, 7, &cs),
            "pipelines: trace: creating root signature: thread 7 [compute 02384a60fda6f2d0 (translated)]"
        );
        assert_eq!(
            format_pipeline_trace_line(InFlightKind::Pipeline, "graphics", false, 1, &[]),
            "pipelines: trace: creating graphics pipeline (no blob): thread 1 [none]"
        );
    }

    #[test]
    fn startup_diag_line_and_driver_version_format_all_fields() {
        let ver = (32u64 << 48) | (0u64 << 32) | (101u64 << 16) | 9175u64;
        assert_eq!(crate::host::format_driver_version(ver), "32.0.101.9175");
        let line = format_startup_diag_line(
            "Intel(R) Arc(TM) B580 Graphics",
            0xe20b,
            "32.0.101.9175",
            16,
            32,
            "6.8",
            true,
            1_000_000,
            true,
            "heap_index_split=1,heap_first_lane=1",
            "no_background_work=1,igc_lock=1,max_cs_dxil_kb=1536,single_submit=auto,copy_guard=1,cmd_sig_unlock=1",
        );
        assert_eq!(
            line,
            "pipelines: diag: adapter=\"Intel(R) Arc(TM) B580 Graphics\" device_id=0xe20b driver=32.0.101.9175 wave_lanes=16..32 shader_model=6.8 mesh_shaders=true view_heap=1000000 serialized=true amd_switches=heap_index_split=1,heap_first_lane=1 intel_switches=no_background_work=1,igc_lock=1,max_cs_dxil_kb=1536,single_submit=auto,copy_guard=1,cmd_sig_unlock=1"
        );
    }
}

#[cfg(test)]
mod host_blend_tests {
    use super::*;

    const ALL: u8 = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;

    /// A target's blend as plain values, to compare two descriptions.
    fn target(t: &D3D12_RENDER_TARGET_BLEND_DESC) -> (bool, bool, [i32; 7], u8) {
        (
            t.BlendEnable.as_bool(),
            t.LogicOpEnable.as_bool(),
            [
                t.SrcBlend.0,
                t.DestBlend.0,
                t.BlendOp.0,
                t.SrcBlendAlpha.0,
                t.DestBlendAlpha.0,
                t.BlendOpAlpha.0,
                t.LogicOp.0,
            ],
            t.RenderTargetWriteMask,
        )
    }

    fn same(a: &D3D12_BLEND_DESC, b: &D3D12_BLEND_DESC) -> bool {
        a.AlphaToCoverageEnable.as_bool() == b.AlphaToCoverageEnable.as_bool()
            && a.IndependentBlendEnable.as_bool() == b.IndependentBlendEnable.as_bool()
            && (0..8).all(|i| target(&a.RenderTarget[i]) == target(&b.RenderTarget[i]))
    }

    fn targets(formats: &[DXGI_FORMAT]) -> D3D12_RT_FORMAT_ARRAY {
        let mut t = D3D12_RT_FORMAT_ARRAY { NumRenderTargets: formats.len() as u32, ..Default::default() };
        t.RTFormats[..formats.len()].copy_from_slice(formats);
        t
    }

    /// The blend [`host_blend_for`] gives a masked target on Intel: on, `0 * source + 1 *
    /// destination` for colour and alpha, every channel written.
    fn is_noop(t: &D3D12_RENDER_TARGET_BLEND_DESC) -> bool {
        t.BlendEnable.as_bool()
            && !t.LogicOpEnable.as_bool()
            && t.SrcBlend == D3D12_BLEND_ZERO
            && t.DestBlend == D3D12_BLEND_ONE
            && t.BlendOp == D3D12_BLEND_OP_ADD
            && t.SrcBlendAlpha == D3D12_BLEND_ZERO
            && t.DestBlendAlpha == D3D12_BLEND_ONE
            && t.BlendOpAlpha == D3D12_BLEND_OP_ADD
            && t.RenderTargetWriteMask == ALL
    }

    /// An unbound slot (`DXGI_FORMAT_UNKNOWN`) with write mask 0 is left alone: it blends nothing.
    #[test]
    fn intel_unbound_slot_keeps_its_blend() {
        let mut blend = D3D12_BLEND_DESC::default();
        blend.IndependentBlendEnable = true.into();
        blend.RenderTarget[0].RenderTargetWriteMask = ALL;
        blend.RenderTarget[1].RenderTargetWriteMask = 0;
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN]);
        assert!(same(&host_blend_for(&blend, &t, true), &blend));
    }

    /// #3990's case: one description per target, the first masked.
    #[test]
    fn intel_zero_write_mask_uses_noop_blend() {
        let mut blend = D3D12_BLEND_DESC::default();
        blend.IndependentBlendEnable = true.into();
        blend.RenderTarget[0].RenderTargetWriteMask = 0;
        blend.RenderTarget[1].RenderTargetWriteMask = ALL;
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM]);

        let intel = host_blend_for(&blend, &t, true);
        assert!(is_noop(&intel.RenderTarget[0]));
        // The target that is written keeps its own blend.
        assert_eq!(target(&intel.RenderTarget[1]), target(&blend.RenderTarget[1]));
        assert!(intel.IndependentBlendEnable.as_bool());

        let other = host_blend_for(&blend, &t, false);
        assert!(same(&other, &blend));
    }

    /// One description for every target, masked: each target gets its own copy, and only
    /// those that are no integer targets (and are targets of the pipeline) get the blend.
    #[test]
    fn intel_shared_description_is_split_per_target() {
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0].RenderTargetWriteMask = 0;
        let t = targets(&[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R8_UINT, DXGI_FORMAT_R11G11B10_FLOAT]);

        let intel = host_blend_for(&blend, &t, true);
        assert!(intel.IndependentBlendEnable.as_bool());
        assert!(is_noop(&intel.RenderTarget[0]));
        assert!(is_noop(&intel.RenderTarget[2]));
        // The integer target stays masked, with no blend (D3D12 allows none there).
        assert_eq!(intel.RenderTarget[1].RenderTargetWriteMask, 0);
        assert!(!intel.RenderTarget[1].BlendEnable.as_bool());
        // Past the pipeline's targets: the title's description, as copied.
        for i in 3..8 {
            assert_eq!(target(&intel.RenderTarget[i]), target(&blend.RenderTarget[0]), "target {i}");
        }

        assert!(same(&host_blend_for(&blend, &t, false), &blend));
    }

    /// Without a masked target that is no integer one, an Intel host's description is the
    /// one every host gets.
    #[test]
    fn intel_without_a_masked_target_is_as_any_host() {
        // Every target written.
        let mut written = D3D12_BLEND_DESC::default();
        written.RenderTarget[0].RenderTargetWriteMask = ALL;
        written.RenderTarget[0].BlendEnable = true.into();
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT]);
        assert!(same(&host_blend_for(&written, &t, true), &written));
        assert!(same(&host_blend_for(&written, &t, false), &written));

        // A masked integer target only.
        let mut masked = D3D12_BLEND_DESC::default();
        masked.IndependentBlendEnable = true.into();
        masked.RenderTarget[0].RenderTargetWriteMask = ALL;
        masked.RenderTarget[1].RenderTargetWriteMask = 0;
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8_UINT]);
        assert!(same(&host_blend_for(&masked, &t, true), &masked));

        // A masked description beyond the pipeline's targets.
        let mut beyond = D3D12_BLEND_DESC::default();
        beyond.IndependentBlendEnable = true.into();
        beyond.RenderTarget[0].RenderTargetWriteMask = ALL;
        beyond.RenderTarget[1].RenderTargetWriteMask = 0;
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM]);
        assert!(same(&host_blend_for(&beyond, &t, true), &beyond));

        // No targets at all (a depth-only pipeline).
        let none = D3D12_BLEND_DESC::default();
        assert!(same(&host_blend_for(&none, &targets(&[]), true), &none));
    }

    /// What every host got before the Intel flag: blending off on integer targets, and
    /// nothing else changed, whatever the write masks; with the flag both rules apply.
    #[test]
    fn integer_targets_lose_blending_on_every_host() {
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0].BlendEnable = true.into();
        blend.RenderTarget[0].SrcBlend = D3D12_BLEND_SRC_ALPHA;
        blend.RenderTarget[0].DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
        blend.RenderTarget[0].RenderTargetWriteMask = ALL;
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8_UINT]);

        for intel in [false, true] {
            let host = host_blend_for(&blend, &t, intel);
            assert!(host.IndependentBlendEnable.as_bool(), "intel={intel}");
            assert_eq!(target(&host.RenderTarget[0]), target(&blend.RenderTarget[0]), "intel={intel}");
            assert!(!host.RenderTarget[1].BlendEnable.as_bool(), "intel={intel}");
            assert_eq!(host.RenderTarget[1].RenderTargetWriteMask, ALL, "intel={intel}");
        }

        // Both at once on Intel: a masked colour target beside a blended integer one.
        let mut both = D3D12_BLEND_DESC::default();
        both.IndependentBlendEnable = true.into();
        both.RenderTarget[0].RenderTargetWriteMask = 0;
        both.RenderTarget[1].BlendEnable = true.into();
        both.RenderTarget[1].RenderTargetWriteMask = ALL;
        let host = host_blend_for(&both, &t, true);
        assert!(is_noop(&host.RenderTarget[0]));
        assert!(!host.RenderTarget[1].BlendEnable.as_bool());
        let host = host_blend_for(&both, &t, false);
        assert_eq!(target(&host.RenderTarget[0]), target(&both.RenderTarget[0]));
        assert!(!host.RenderTarget[1].BlendEnable.as_bool());
    }

    #[test]
    fn only_the_plants_of_the_fields_are_drawn_in_turn_and_only_when_asked() {
        assert!(drawn_in_turn(FIELD_PLANTS, true));
        assert!(drawn_in_turn("B09233175CB86373", true));
        assert!(!drawn_in_turn(FIELD_PLANTS, false));
        assert!(!drawn_in_turn(CABLE_MESH, true) && !drawn_in_turn("", true));
    }

    #[test]
    fn the_cables_lose_conservative_raster_on_rdna3_alone() {
        use super::conservative_left_out;
        const CABLE: &str = "38ad582f523fd7cf";
        const OTHER: &str = "8f690b0f5dbbce02";
        assert!(conservative_left_out(None, true, CABLE));
        assert!(!conservative_left_out(None, false, CABLE));
        assert!(!conservative_left_out(None, true, OTHER));
        for rdna3 in [false, true] {
            for mesh in [CABLE, OTHER] {
                assert!(!conservative_left_out(Some(true), rdna3, mesh));
                assert!(conservative_left_out(Some(false), rdna3, mesh));
            }
        }
    }

    #[test]
    fn a_mesh_pipeline_without_conservative_raster_has_a_blob_of_its_own() {
        use std::borrow::Cow;
        use super::mesh_raster;
        let mut g = super::GraphicsState::default();
        g.rasterizer.ConservativeRaster = D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON;
        g.rasterizer.DepthBias = 7;
        g.rasterizer.CullMode = D3D12_CULL_MODE_NONE;
        let asked = g.describe();
        let name = |state: &str| {
            super::super::blobs::name("mesh triangles", b"root", &[b"ms", b"ps"], state)
        };

        let (kept, state, changed) = mesh_raster(g.rasterizer, Cow::Borrowed(asked.as_str()), false);
        assert_eq!(kept.ConservativeRaster, D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON);
        assert_eq!((state.as_ref(), changed), (asked.as_str(), false));

        let (off, state, changed) = mesh_raster(g.rasterizer, Cow::Borrowed(asked.as_str()), true);
        assert!(changed);
        assert_eq!(off.ConservativeRaster, D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF);
        assert_ne!(name(&state), name(&asked));
        // Nothing else of the rasterizer state moves.
        let back = D3D12_RASTERIZER_DESC {
            ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON,
            ..off
        };
        assert_eq!(back, g.rasterizer);

        // A pipeline that never asked for it keeps its state and its blob.
        g.rasterizer.ConservativeRaster = D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF;
        let plain = g.describe();
        let (same, state, changed) = mesh_raster(g.rasterizer, Cow::Borrowed(plain.as_str()), true);
        assert_eq!((same, state.as_ref(), changed), (g.rasterizer, plain.as_str(), false));
    }

    #[test]
    fn a_key_names_the_depth_format_asked_for_and_a_blob_the_one_made() {
        // D16_UNORM, as the title's shadow maps have it.
        let state = |format: u32, as_32: bool| {
            let mut g = super::GraphicsState::default();
            g.set_depth_format(format, as_32, true);
            g
        };
        let (kept, wide) = (state(55, false), state(55, true));
        assert_eq!(wide.depth_format, DXGI_FORMAT_D32_FLOAT);
        assert_eq!(wide.key_str(), kept.key_str());
        assert_ne!(wide.describe_str(), kept.describe_str());
        assert_eq!(wide.describe_str(), state(40, false).describe_str());
        assert_eq!(wide.earlier_key_str(), Some(wide.describe_str()));
        // One text, and no second one, where the format is made as it is.
        for g in [kept, state(40, true), state(20, true), state(45, true), state(0, true)] {
            assert_eq!(g.key_str().as_ptr(), g.describe_str().as_ptr());
            assert_eq!(g.earlier_key_str(), None);
        }
        // XIAOHU_TITLE_DEPTH_KEYS=0: the key says what the card makes, as before.
        let mut before = super::GraphicsState::default();
        before.set_depth_format(55, true, false);
        assert_eq!(before.key_str(), before.describe_str());
        // A change after the text was made takes both texts along.
        let mut later = state(55, true);
        let was = later.key_str().to_owned();
        // SAFETY: subobject 9 is its type and the sample mask.
        assert!(unsafe { later.read(9, [9u32, 5].as_ptr().cast()) });
        assert_ne!(later.key_str(), was);
        assert!(later.key_str().contains("} 5 D3D12_RASTERIZER_DESC"));
    }

    #[test]
    fn d16_s8_depth_bias_scales_by_256_in_either_subobject_order() {
        #[repr(C)]
        struct RasterSub {
            kind: u32,
            desc: D3D12_RASTERIZER_DESC,
        }
        #[repr(C)]
        struct DsvSub {
            kind: u32,
            format: u32,
        }
        let read_raster = |g: &mut super::GraphicsState, bias: i32, scale: bool| {
            let sub = RasterSub {
                kind: 10,
                desc: D3D12_RASTERIZER_DESC {
                    DepthBias: bias,
                    DepthBiasClamp: 0.25,
                    SlopeScaledDepthBias: -1.5,
                    ..Default::default()
                },
            };
            // SAFETY: valid subobject 10 layout.
            assert!(unsafe { g.read_with_d16_bias_scale(10, (&sub as *const RasterSub).cast(), scale) });
        };
        let read_dsv = |g: &mut super::GraphicsState, format: u32, scale: bool| {
            let sub = DsvSub { kind: 16, format };
            // SAFETY: valid subobject 16 layout.
            assert!(unsafe { g.read_with_d16_bias_scale(16, (&sub as *const DsvSub).cast(), scale) });
        };

        // Opt-in OFF keeps the title bias unchanged.
        let mut g_off = super::GraphicsState::default();
        read_raster(&mut g_off, -12, false);
        read_dsv(&mut g_off, 118, false);
        assert_eq!(g_off.depth_format, DXGI_FORMAT_D24_UNORM_S8_UINT);
        assert_eq!(g_off.rasterizer.DepthBias, -12);

        // Order A: rasterizer (10) before DSV format (16) with console D16_S8 (118).
        let mut g = super::GraphicsState::default();
        read_raster(&mut g, -12, true);
        assert_eq!(g.rasterizer.DepthBias, -12);
        read_dsv(&mut g, 118, true);
        assert_eq!(g.depth_format, DXGI_FORMAT_D24_UNORM_S8_UINT);
        assert_eq!(g.rasterizer.DepthBias, -12 * 256);
        assert_eq!(g.rasterizer.DepthBiasClamp, 0.25);
        assert_eq!(g.rasterizer.SlopeScaledDepthBias, -1.5);
        let scaled_key = g.describe();
        read_dsv(&mut g, 118, true);
        assert_eq!(scaled_key, g.describe());

        // Switching away from 118 restores the unscaled title bias.
        read_dsv(&mut g, 45, true);
        assert_eq!(g.rasterizer.DepthBias, -12);

        assert_ne!(scaled_key, g.describe());
        read_raster(&mut g, -12 * 256, true);
        assert_eq!(scaled_key, g.describe());

        // Order B: DSV format (16) before rasterizer (10).
        let mut g2 = super::GraphicsState::default();
        read_dsv(&mut g2, 118, true);
        read_raster(&mut g2, 7, true);
        assert_eq!(g2.rasterizer.DepthBias, 7 * 256);

        // Zero and saturation bounds.
        read_raster(&mut g2, 0, true);
        assert_eq!(g2.rasterizer.DepthBias, 0);
        read_raster(&mut g2, i32::MAX / 256 + 10, true);
        assert_eq!(g2.rasterizer.DepthBias, i32::MAX);
        read_raster(&mut g2, i32::MIN / 256 - 10, true);
        assert_eq!(g2.rasterizer.DepthBias, i32::MIN);

        // Native PC depth formats (D32_FLOAT=40, D16_UNORM=55, D24_S8=45) are untouched.
        for fmt in [40u32, 45, 55] {
            let mut g3 = super::GraphicsState::default();
            read_dsv(&mut g3, fmt, true);
            read_raster(&mut g3, 15, true);
            assert_eq!(g3.rasterizer.DepthBias, 15, "format {fmt} must not scale");
        }
    }
}

#[cfg(test)]
mod replacement_fallback_tests {
    use super::*;
    use std::sync::OnceLock;
    use xiaohu_shader::HwStage;
    use xiaohu_shader::emit::HostShader;

    fn translated(stage: HwStage, dxil: Vec<u8>, replaced: bool) -> Translated {
        let mut host = HostShader {
                stage,
                dxil,
                user_data: Vec::new(),
                samplers: Vec::new(),
                static_samplers: Vec::new(),
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                root_indexed_views: Vec::new(),
                half_views: Vec::new(),
                half_accesses: 0,
                lds_meetings: [0; 2],
                constant_reads: Vec::new(),
                slot_views: Vec::new(),
                packed_shifts: false,
                promoted_cbvs: Vec::new(),
                promoted_srvs: Vec::new(),
            };
        Translated {
            code: super::super::Code::take(&mut host),
            host,
            replaced,
            plan: OnceLock::new(),
        }
    }

    #[test]
    fn quad_mask_without_pixel_uses_fallback_vertex_translation() {
        let replaced_dxil = vec![1, 2, 3];
        let fallback_dxil = vec![4, 5, 6];
        // With no title pixel shader, the quad mask variant makes one from the
        // first (vertex/mesh) stage. Its source must follow that stage on retry.
        let vertex = Shader::for_test(
            "vertex",
            "0000000000000001",
            translated(HwStage::Vs, replaced_dxil.clone(), true),
            Some(translated(HwStage::Vs, fallback_dxil.clone(), false)),
        );
        let code = |fallback| {
            let source = super::super::quad_mask_source(&vertex, fallback).unwrap();
            assert!(source.host.dxil.is_empty());
            vertex.dxil(source, false, false).unwrap().to_vec()
        };
        assert_eq!(code(false), replaced_dxil);
        assert_eq!(code(true), fallback_dxil);
    }

    #[test]
    fn fallback_stage_runs_the_cached_unreplaced_translation() {
        let ps = Shader::for_test(
            "pixel",
            "0000000000000002",
            translated(HwStage::Ps, vec![1], true),
            Some(translated(HwStage::Ps, vec![2], false)),
        );
        let replaced = ps.translated().unwrap();
        let fallback = ps.translate_unreplaced(false).unwrap();
        let bindings = || StageBindings {
            user_data: None,
            root_cbvs: Vec::new(),
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
        };
        // First attempt: no fallbacks, the stage runs the replacement.
        let stages = [(&ps, D3D12_SHADER_VISIBILITY_PIXEL, false, replaced)];
        let bound = build_stages(&stages, &[bindings()], &[], &[]);
        assert!(!bound[0].fallback);
        assert!(!bound[0].lean);
        assert!(bound[0].translated().replaced);
        // Retry: the stage runs the translation kept on the shader, shared by
        // every pipeline that falls back.
        let stages = [(&ps, D3D12_SHADER_VISIBILITY_PIXEL, false, fallback)];
        let bound = build_stages(&stages, &[bindings()], &[true], &[]);
        assert!(bound[0].fallback);
        assert!(!bound[0].translated().replaced);
        assert_eq!(bound[0].dxil().unwrap().to_vec(), vec![2]);
        assert!(std::ptr::eq(bound[0].translated(), ps.translate_unreplaced(false).unwrap()));
    }

    #[test]
    fn retry_only_on_a_healthy_device_with_a_replacement() {
        assert!(!should_retry_without_replacement(false, true));
        assert!(!should_retry_without_replacement(true, false));
        assert!(should_retry_without_replacement(true, true));
    }

    #[test]
    fn root_budget_guard_falls_back_to_lean_and_isolates_quad_variant() {
        let make = |stage: HwStage, dxil: Vec<u8>, user_dwords: u32, n_promoted: u8, packed: bool| {
            let mut t = translated(stage, dxil, false);
            if user_dwords > 0 {
                t.host.user_data.push(xiaohu_shader::emit::UserData {
                    index: user_dwords - 1,
                    slot: 0,
                    root: xiaohu_shader::RootType::Constants,
                    dword: 0,
                });
            }
            t.host.packed_shifts = packed;
            t.host.promoted_cbvs = (0..n_promoted)
                .map(|r| xiaohu_shader::emit::PromotedCbv {
                    reg: r,
                    table_slot: 1,
                    table_dword: u32::from(r) * 8,
                })
                .collect();
            t
        };

        // VS promoted = 16 user + 10*2 promoted = 36 DW; lean = 16 DW.
        let vs = Shader::for_test_with_lean(
            "vertex",
            "0000000000000010",
            make(HwStage::Vs, vec![1], 16, 10, true),
            None,
            Some(make(HwStage::Vs, vec![2], 16, 0, false)),
            None,
        );
        // PS promoted = 16 user + 9*2 promoted = 34 DW; normal lean = [10], quad lean = [11].
        let ps = Shader::for_test_with_lean(
            "pixel",
            "0000000000000011",
            make(HwStage::Ps, vec![3], 16, 9, true),
            None,
            Some(make(HwStage::Ps, vec![10], 16, 0, false)),
            Some(make(HwStage::Ps, vec![11], 17, 0, false)),
        );

        let vs_prom = vs.translated().unwrap();
        let ps_prom = ps.translated().unwrap();
        assert_eq!(stage_root_dwords(&vs_prom.host), 36);
        assert_eq!(stage_root_dwords(&ps_prom.host), 34);
        assert!(needs_lean_root_fallback(&[&vs_prom.host, &ps_prom.host]));

        // Normal (quad = false) selects lean[0] (dxil=[10]).
        let mut stages = [
            (&vs, D3D12_SHADER_VISIBILITY_VERTEX, false, vs_prom),
            (&ps, D3D12_SHADER_VISIBILITY_PIXEL, false, ps_prom),
        ];
        let mut leans = Vec::new();
        assert!(apply_lean_root_fallback(&mut stages, &mut leans, false));
        assert_eq!(leans, vec![true, true]);
        assert_eq!(stages[0].3.code.resident().unwrap().to_vec(), vec![2]);
        assert_eq!(stages[1].3.code.resident().unwrap().to_vec(), vec![10]);
        assert!(
            stage_root_dwords(&stages[0].3.host) + stage_root_dwords(&stages[1].3.host)
                <= MAX_ROOT_SIGNATURE_DWORDS
        );

        // Quad-masked (quad = true) selects lean[1] (dxil=[11]), never colliding with lean[0].
        let mut quad_stages = [
            (&vs, D3D12_SHADER_VISIBILITY_VERTEX, false, vs_prom),
            (&ps, D3D12_SHADER_VISIBILITY_PIXEL, true, ps_prom),
        ];
        let mut quad_leans = Vec::new();
        assert!(apply_lean_root_fallback(&mut quad_stages, &mut quad_leans, false));
        assert_eq!(quad_leans, vec![true, true]);
        assert_eq!(quad_stages[1].3.code.resident().unwrap().to_vec(), vec![11]);
        let bindings = || StageBindings {
            user_data: None,
            root_cbvs: Vec::new(),
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
        };
        let bound = build_stages(&quad_stages, &[bindings(), bindings()], &[], &quad_leans);
        assert!(bound[1].lean && bound[1].quad);
        assert_eq!(bound[1].dxil().unwrap().to_vec(), vec![11]);

        // Partner stage with 0 promoted CBVs + packed_shifts=true is preserved on proactive guard,
        // and only swapped when `force == true`.
        let ps_packed_only = Shader::for_test_with_lean(
            "pixel",
            "0000000000000012",
            make(HwStage::Ps, vec![20], 30, 0, true),
            None,
            Some(make(HwStage::Ps, vec![21], 30, 0, false)),
            None,
        );
        let mut mixed = [
            (&vs, D3D12_SHADER_VISIBILITY_VERTEX, false, vs_prom),
            (&ps_packed_only, D3D12_SHADER_VISIBILITY_PIXEL, false, ps_packed_only.translated().unwrap()),
        ];
        let mut mixed_leans = Vec::new();
        assert!(apply_lean_root_fallback(&mut mixed, &mut mixed_leans, false));
        assert_eq!(mixed_leans, vec![true, false]);
        assert_eq!(mixed[1].3.code.resident().unwrap().to_vec(), vec![20]);
        assert!(apply_lean_root_fallback(&mut mixed, &mut mixed_leans, true));
        assert_eq!(mixed_leans, vec![true, true]);
        assert_eq!(mixed[1].3.code.resident().unwrap().to_vec(), vec![21]);
    }

    #[test]
    fn an_ended_view_is_a_slot_of_its_own_in_the_plan() {
        let table = |kind, table_offset_dwords| xiaohu_shader::UsedResource {
            kind,
            root: xiaohu_shader::RootType::Table,
            table_offset_dwords,
            lower_bound: 0,
            stride: 8,
            dwords: 4,
            user_data: 8,
            slot: 0,
        };
        let meta = super::super::NativeMeta {
            used: vec![table(xiaohu_shader::ResourceType::Srv, 0), table(xiaohu_shader::ResourceType::Cbv, 16)],
            stores: false,
            stores_by_address: false,
            stores_images: false,
            picks_views: false,
            threads: None,
        };
        let t = translated(HwStage::Ps, vec![1], false);
        let plain = Plan::of(&t, &meta);
        assert!(!plain.tables[0].has_slot_views);
        // PS_GaussianSeparableHorizontalRGBA: its weights are entry 0 of table 0.
        let ended = ended_views(0xfd67_a8f1_ed9d_bd52);
        assert_eq!(ended, Some((0, 0)));
        let plan = Plan::with_ended(&t, &meta, ended);
        assert!(plan.tables[0].has_slot_views && !plan.tables[0].every_slot);
        assert_eq!(plan.tables[0].slot_and_named_mask0, 1);
        assert_eq!(plan.tables[0].slot_bits, [1]);
        assert_eq!(ended_views(0xfd67_a8f1_ed9d_bd53), None);
    }

    /// The twins of depth textures count as written by a program whose store may go to a
    /// view its bind does not name; by one that names all of its views they do not.
    #[test]
    fn a_store_at_a_computed_place_is_one_the_bind_does_not_see() {
        let mut meta = super::super::NativeMeta {
            used: vec![xiaohu_shader::UsedResource {
                kind: xiaohu_shader::ResourceType::Uav,
                root: xiaohu_shader::RootType::Table,
                table_offset_dwords: 8,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 4,
                slot: 1,
            }],
            stores: false,
            stores_by_address: false,
            stores_images: true,
            picks_views: false,
            threads: None,
        };
        let mut t = translated(HwStage::Cs, vec![1], false);
        assert!(Plan::of(&t, &meta).stores_unseen(), "no lists: what the table names is not looked at");
        t.host.root_srvs.push(xiaohu_shader::emit::SLOT_TABLES);
        t.host.slot_views.push((1, 1));
        assert!(!Plan::of(&t, &meta).stores_unseen());
        assert!(!Plan::of(&t, &meta).stores_images_unseen());
        // One that takes views from the heap itself, whatever its tables name.
        meta.picks_views = true;
        assert!(Plan::of(&t, &meta).stores_images_unseen());
        meta.stores_images = false;
        assert!(!Plan::of(&t, &meta).stores_images_unseen());
        (meta.stores_images, meta.picks_views) = (true, false);
        t.host.slot_views.push((1, xiaohu_shader::emit::EVERY_ENTRY));
        assert!(Plan::of(&t, &meta).stores_unseen());
        t.host.slot_views.pop();
        t.host.root_srvs.push(xiaohu_shader::emit::SLOT_MEMORY);
        assert!(Plan::of(&t, &meta).stores_unseen());
    }

    #[test]
    fn plan_omits_promoted_cbvs_and_disables_packed_shifts_on_replaced() {
        let meta_with = |used| super::super::NativeMeta {
            used,
            stores: false,
            stores_by_address: false,
            stores_images: false,
            picks_views: false,
            threads: None,
        };
        let mut t = translated(HwStage::Ps, vec![1], false);
        let meta = meta_with(vec![
            xiaohu_shader::UsedResource {
                kind: xiaohu_shader::ResourceType::Cbv,
                root: xiaohu_shader::RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            },
            xiaohu_shader::UsedResource {
                kind: xiaohu_shader::ResourceType::Srv,
                root: xiaohu_shader::RootType::Table,
                table_offset_dwords: 8,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            },
        ]);
        t.host.root_srvs.push(xiaohu_shader::emit::SLOT_TABLES);
        t.host.packed_shifts = true;
        t.host.promoted_cbvs.push(xiaohu_shader::emit::PromotedCbv {
            reg: 0,
            table_slot: 1,
            table_dword: 0,
        });
        let plan = Plan::of(&t, &meta);
        assert!(plan.lists);
        assert!(plan.packed_shifts);
        assert_eq!(plan.table_used.len(), 1);
        assert_eq!(plan.table_used[0].kind, xiaohu_shader::ResourceType::Srv);
        assert_eq!(plan.tables.len(), 1);
        assert_eq!(plan.tables[0].named[0], None);
        assert_eq!(plan.tables[0].named[1], Some(xiaohu_shader::ResourceType::Srv));

        // Replaced shader must never enable packed_shifts in Plan.
        let mut rep = translated(HwStage::Ps, vec![2], true);
        rep.host.packed_shifts = true;
        let rep_plan = Plan::of(&rep, &meta_with(Vec::new()));
        assert!(!rep_plan.packed_shifts);

        // CBV-only table with all CBVs promoted drops `plan.lists` and `plan.tables`.
        let mut cbv_only = translated(HwStage::Ps, vec![3], false);
        let cbv_meta = meta_with(vec![xiaohu_shader::UsedResource {
            kind: xiaohu_shader::ResourceType::Cbv,
            root: xiaohu_shader::RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }]);
        cbv_only.host.packed_shifts = true;
        cbv_only.host.promoted_cbvs.push(xiaohu_shader::emit::PromotedCbv {
            reg: 0,
            table_slot: 1,
            table_dword: 0,
        });
        let cbv_plan = Plan::of(&cbv_only, &cbv_meta);
        assert!(!cbv_plan.lists);
        assert!(cbv_plan.tables.is_empty());

        // Phase B: promoting both CBV and SRV entries omits them from `table_used`,
        // maps `USER_PROMOTED_SHIFTS`, and drops `plan.lists` when no table entry remains.
        let mut phase_b = translated(HwStage::Ps, vec![4], false);
        phase_b.host.packed_shifts = true;
        phase_b.host.user_data.push(xiaohu_shader::emit::UserData {
            index: 0,
            slot: 0,
            root: xiaohu_shader::RootType::Other(xiaohu_shader::emit::USER_PROMOTED_SHIFTS),
            dword: 0,
        });
        phase_b.host.promoted_cbvs.push(xiaohu_shader::emit::PromotedCbv {
            reg: 0,
            table_slot: 1,
            table_dword: 0,
        });
        phase_b.host.promoted_srvs.push(xiaohu_shader::emit::PromotedSrv {
            reg: 0,
            table_slot: 1,
            table_dword: 8,
            dxil_kind: 11,
            elem_type: 0,
            shift_slot: 0,
        });
        let phase_b_plan = Plan::of(&phase_b, &meta);
        assert!(!phase_b_plan.lists);
        assert!(phase_b_plan.table_used.is_empty());
        assert!(phase_b_plan.tables.is_empty());
        assert!(
            phase_b_plan
                .user_data_ops
                .contains(&UserDataOp::PromotedShifts { index: 0 })
        );
        // 4 user-data dwords (rounded) + 2 (CBV) + 1 (SRV) = 7 DWORDs.
        assert_eq!(stage_root_dwords(&phase_b.host), 7);
        // Promoted SRVs alone trigger lean fallback when combined stages exceed 64 DW.
        let mut srv_heavy = translated(HwStage::Ps, vec![5], false);
        srv_heavy.host.user_data.push(xiaohu_shader::emit::UserData {
            index: 27, // 28 user-data dwords
            slot: 0,
            root: xiaohu_shader::RootType::Constants,
            dword: 0,
        });
        for r in 0..10u8 {
            srv_heavy.host.promoted_srvs.push(xiaohu_shader::emit::PromotedSrv {
                reg: r,
                table_slot: 1,
                table_dword: u32::from(r) * 8,
                dxil_kind: 2,
                elem_type: 9,
                shift_slot: u8::MAX,
            });
        }
        assert_eq!(stage_root_dwords(&srv_heavy.host), 38);
        assert!(needs_lean_root_fallback(&[&srv_heavy.host, &srv_heavy.host]));
    }
}
