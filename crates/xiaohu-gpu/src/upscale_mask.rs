//! A mask for FSR and XeSS of the pixels whose past tells nothing: FSR's
//! reactive mask, XeSS's responsive pixel mask. The title names none in its
//! upscaler dispatch, so both blend smoke, dust, fire and rain with where
//! they stood a frame ago.
//!
//! # The particles (`XIAOHU_UPSCALER_MASK`)
//!
//! The title draws this mask in every frame all the same, for its own
//! temporal upscaler. Ahead of its transparent objects it binds three
//! targets at the render size, R32_FLOAT, R8_UNORM and R8_UNORM
//! (`PS_AlphaPrepass*`), blended by maximum. Into the second one particles
//! write 0.9 of their alpha, rain and snow half of it, and everything that
//! has motion vectors and a depth of its own (glass, lamps, hair) zero: what
//! AMD's document asks for, its upper bound included. Behind the pass the
//! city's distant lights (`PS_DistantLights`) add 1/255 each where they stand,
//! which takes that much of FSR's history: nothing to see. It is cleared at
//! the pass's start and left in the layout shaders read before the upscaler
//! runs. (Drawn with the frame's jitter, as the picture is.)
//!
//! DLSS is not given it: NVIDIA's guide (3.15) says of its input for such a
//! mask that preset F alone reads it and that it is not to be used.
//!
//! [`note_targets`] sees it bound, [`title_mask`] hands it on, without a copy.
//!
//! # What was hidden a frame ago (`XIAOHU_XESS_UNCOVERED`)
//!
//! FSR keeps the last frame's depth and finds the ground a car has just
//! uncovered; XeSS is given this frame's alone. A small pass marks it: a
//! pixel all of whose surroundings, where the title's motion vector says it
//! was, were nearer to the camera a frame ago. All nine, not one: along every
//! edge the jitter swaps near and far from frame to frame, and marking those
//! would take the anti-aliasing away. A camera that backs off fast marks the
//! ground right before it too ([`NEARER`]): at a metre a frame up to eight
//! metres away.
//!
//! XeSS takes the mask as a property of its context, so it is given one in
//! every frame once a switch is on: a black one where there is nothing.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::descriptor::RtvRecord;
use crate::host::HostList;
use crate::object::This;
use crate::resource::Held;

/// `XIAOHU_UPSCALER_MASK` (off): FSR and XeSS get the title's particle mask.
fn particles_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_UPSCALER_MASK",
        "VICTORY_UPSCALER_MASK",
        "the title's particle mask for FSR and XeSS",
    )
}

/// `XIAOHU_XESS_UNCOVERED` (off): XeSS is told what the last frame hid.
fn uncovered_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_XESS_UNCOVERED",
        "VICTORY_XESS_UNCOVERED",
        "XeSS is told which pixels were hidden a frame ago",
    )
}

/// Whether FSR's dispatches may be given a mask.
pub(crate) fn for_fsr() -> bool {
    particles_on()
}

static GIVEN_UP: AtomicBool = AtomicBool::new(false);

/// Whether XeSS's contexts are made to take a mask.
pub(crate) fn for_xess() -> bool {
    (particles_on() || uncovered_on()) && !GIVEN_UP.load(Relaxed)
}

fn give_up(why: &str) {
    if !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!("upscaler mask: XeSS gets none for the rest of the run: {why}");
    }
}

// ---------------------------------------------------------------------------
// The title's own mask
// ---------------------------------------------------------------------------

/// The formats of the three targets of the pass ahead of the transparent
/// objects: their depth, the particles' mask, a mask for the depth of field.
const PREPASS: [i32; 3] = [DXGI_FORMAT_R32_FLOAT.0, DXGI_FORMAT_R8_UNORM.0, DXGI_FORMAT_R8_UNORM.0];
/// Which of them is the particles' mask.
const PARTICLES: usize = 1;

fn is_prepass(formats: &[i32]) -> bool {
    formats == PREPASS
}

/// The mask as it was bound last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    resource: usize,
    serial: u64,
    size: [u32; 2],
    frame: u64,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

/// Whether a mask bound at frame `bound` holds this frame's particles at a
/// dispatch recorded at `now`. The title's threads record the two side by
/// side, and the count moves meanwhile, so a frame's difference is none.
fn fresh(bound: u64, now: u64) -> bool {
    now.saturating_sub(bound) <= 1
}

/// The title set render targets (`crate::draw`).
#[inline]
pub(crate) fn note_targets(views: &[RtvRecord]) {
    if views.len() != PREPASS.len() || !particles_on() {
        return;
    }
    let formats: [i32; 3] = std::array::from_fn(|i| views[i].desc().map_or(0, |d| d.Format.0));
    if !is_prepass(&formats) {
        return;
    }
    let resource = views[PARTICLES].resource;
    let frame = crate::frame::current();
    {
        let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(seen) = seen.as_ref()
            && seen.resource == resource as usize
            && seen.frame == frame
        {
            return;
        }
    }
    let Some(copy) = crate::resource::host_copy(resource) else { return };
    // SAFETY: a live host texture, held by `copy`.
    let desc = unsafe { copy.texture.GetDesc() };
    *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Seen {
        resource: resource as usize,
        serial: copy.serial,
        size: [desc.Width as u32, desc.Height],
        frame,
    });
}

/// A mask for an upscaler, in a layout compute shaders read. The title's
/// texture is held while the dispatch is recorded; its list keeps the host's.
pub(crate) struct Mask {
    texture: ID3D12Resource,
    _held: Option<Held>,
}

impl Mask {
    pub(crate) fn texture(&self) -> &ID3D12Resource {
        &self.texture
    }
}

/// The title's particle mask of this frame, for a dispatch being recorded on
/// `list` with a picture of `render` pixels: none with the switch off, or
/// where the title drew none of that size this frame (menus, a new size).
pub(crate) fn title_mask(list: &HostList, render: [u32; 2]) -> Option<Mask> {
    if !particles_on() {
        return None;
    }
    let mask = drawn_mask(list, render);
    say(mask.is_some(), render);
    mask
}

fn drawn_mask(list: &HostList, render: [u32; 2]) -> Option<Mask> {
    let seen = (*SEEN.lock().unwrap_or_else(|e| e.into_inner()))?;
    if seen.size != render || !fresh(seen.frame, crate::frame::current()) {
        return None;
    }
    let held = crate::resource::held_texture(seen.resource)?;
    let title: This = held.get();
    // Another texture made at the same address is not the one bound.
    if crate::resource::host_copy_made(title)?.serial != seen.serial {
        return None;
    }
    let texture = crate::dlss::input_resource(list, title)?.clone();
    list.keep(&texture);
    Some(Mask { texture, _held: Some(held) })
}

/// Says once that the mask is given, and once if it is not to be found.
fn say(given: bool, render: [u32; 2]) {
    /// Dispatches without one before that is said: about ten seconds.
    const MISSING: u64 = 600;
    static GIVEN: AtomicBool = AtomicBool::new(false);
    static WITHOUT: AtomicU64 = AtomicU64::new(0);
    if given {
        if !GIVEN.swap(true, Relaxed) {
            tracing::info!(
                render = format_args!("{}x{}", render[0], render[1]),
                "upscaler mask: the title's particle mask is given to the upscaler (XIAOHU_UPSCALER_MASK)"
            );
        }
    } else if !GIVEN.load(Relaxed) && WITHOUT.fetch_add(1, Relaxed) + 1 == MISSING {
        tracing::warn!(
            seen = ?*SEEN.lock().unwrap_or_else(|e| e.into_inner()),
            "upscaler mask: no particle mask of the title's found in {MISSING} dispatches; the upscaler gets none"
        );
    }
}

// ---------------------------------------------------------------------------
// XeSS's mask
// ---------------------------------------------------------------------------

/// How much of the history an uncovered pixel gives up: what XeSS clamps a
/// mask to by itself (`xess_sr_developer_guide_english.md`, "Responsive Pixel
/// Mask").
const UNCOVERED: f32 = 0.8;
/// How much nearer than the pixel its past surroundings must have been, as a
/// factor of the reversed depth (which goes with one over the distance): a
/// camera that backs off by less than this between two frames marks nothing.
const NEARER: f32 = 1.15;
/// Added to it, for the sky (reversed depth 0).
const NEARER_FLOOR: f32 = 1e-7;

/// The shader's `flags`: the title's particle mask is bound; the last frame's
/// depth and this frame's motion vectors are.
const PARTICLES_BOUND: u32 = 1;
const PAST_BOUND: u32 = 2;

const SHADER: &str = r#"
Texture2D<float> depth : register(t0);
Texture2D<float2> vectors : register(t1);
Texture2D<float> particles : register(t2);
Texture2D<float> past : register(t3);
RWTexture2D<unorm float> mask : register(u0);
RWTexture2D<float> kept : register(u1);

cbuffer Params : register(b0) {
    uint2 size;
    float2 to_pixels;
    uint flags;
};

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) {
        return;
    }
    int3 p = int3(id.xy, 0);
    float here = depth.Load(p);
    kept[id.xy] = here;
    float value = 0.0;
    if ((flags & PARTICLES_BOUND) != 0u) {
        value = particles.Load(p);
    }
    if ((flags & PAST_BOUND) != 0u) {
        // Where this surface was a frame ago, in pixels.
        float2 was = float2(id.xy) + 0.5 + vectors.Load(p) * to_pixels;
        // (Its surroundings inside the picture: beyond it nothing is known.)
        if (all(was >= 1.0) && all(was < float2(size) - 1.0)) {
            int2 q = int2(was);
            float farthest = 1.0;
            [unroll]
            for (int y = -1; y <= 1; ++y) {
                [unroll]
                for (int x = -1; x <= 1; ++x) {
                    farthest = min(farthest, past.Load(int3(q + int2(x, y), 0)));
                }
            }
            if (farthest > here * NEARER + NEARER_FLOOR) {
                value = max(value, UNCOVERED);
            }
        }
    }
    mask[id.xy] = value;
}
"#;

fn source() -> String {
    format!(
        "#define UNCOVERED {UNCOVERED:?}\n#define NEARER {NEARER:?}\n#define NEARER_FLOOR {NEARER_FLOOR:.9}\n\
         #define PARTICLES_BOUND {PARTICLES_BOUND}u\n#define PAST_BOUND {PAST_BOUND}u\n{SHADER}"
    )
}

/// The shader's constants, in its packing.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Params {
    size: [u32; 2],
    to_pixels: [f32; 2],
    flags: u32,
}

const CONSTANTS: u32 = (size_of::<Params>() / 4) as u32;
const _: () = assert!(CONSTANTS == 5);
const GROUP: u32 = 8;

/// Views of a pass (t0 to t3, u0, u1), and passes whose lists may be in
/// flight at once.
const VIEWS: u32 = 6;
const READS: u32 = 4;
const RING: u32 = 16;

const MASK_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8_UNORM;
const DEPTH_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R32_FLOAT;
const VECTORS_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16_FLOAT;
/// The state our textures rest in: what XeSS asks of its inputs.
const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The format a shader reads a depth texture's depth in.
fn depth_view(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => {
            Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS)
        }
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => {
            Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS)
        }
        _ => None,
    }
}

/// The format a shader reads the title's motion vectors in.
fn vectors_view(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    matches!(format, DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS).then_some(VECTORS_FORMAT)
}

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

// SAFETY: D3D12 device objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        use windows::core::s;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, READS, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, VIEWS - READS, READS),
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
        let code = crate::host::compile(&source(), s!("main"), s!("cs_5_1"))?;
        // SAFETY: the ranges, parameters, blob and code live through the
        // calls that read them.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: RING * VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            let pipeline: ID3D12PipelineState = {
                let _igc = crate::intelgen::igc_lock();
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })?
            };
            crate::host::name(&pipeline, || "layer: upscaler mask".to_owned());
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipeline,
            })
        }
    }

    /// Records the pass. `reads` are the depth, the motion vectors, the
    /// particles and the last frame's depth with the formats to read them in;
    /// `writes` the mask and this frame's depth, both at rest around it.
    fn record(
        &self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        reads: [(Option<&ID3D12Resource>, DXGI_FORMAT); READS as usize],
        writes: [(&ID3D12Resource, DXGI_FORMAT); (VIEWS - READS) as usize],
        params: &Params,
    ) {
        let slot = self.next.fetch_add(1, Relaxed) % RING * VIEWS;
        let cpu = |at: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + (slot as usize + at) * self.step as usize };
        for (i, (texture, format)) in reads.into_iter().enumerate() {
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                },
            };
            // SAFETY: a live texture, or a null view of a described kind.
            unsafe { device.CreateShaderResourceView(texture, Some(&view), cpu(i)) };
            crate::shows::wrote(cpu(i), texture, "as an upscaler mask input");
        }
        for (i, (texture, format)) in writes.into_iter().enumerate() {
            let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
            };
            let at = cpu(READS as usize + i);
            // SAFETY: a live texture of ours made for unordered access.
            unsafe { device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, Some(&view), at) };
            crate::shows::wrote(at, Some(texture), "as an upscaler mask output");
        }
        let moved = |from, to| writes.map(|(texture, _)| crate::host::transition(texture, from, to));
        // SAFETY: an open list; the objects live for the run, the textures as
        // long as the list (the caller's to see to).
        unsafe {
            list.ResourceBarrier(&moved(REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pipeline);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, std::ptr::from_ref(params).cast(), 0);
            list.SetComputeRootDescriptorTable(
                1,
                D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu + u64::from(slot * self.step) },
            );
            list.Dispatch(params.size[0].div_ceil(GROUP), params.size[1].div_ceil(GROUP), 1);
            list.ResourceBarrier(&moved(D3D12_RESOURCE_STATE_UNORDERED_ACCESS, REST));
        }
    }
}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device).map_err(|e| give_up(&format!("its pass could not be made ({e})"))).ok())
        .as_ref()
}

/// Our textures for XeSS, for a picture of `size`.
#[derive(Clone)]
struct Own {
    size: [u32; 2],
    /// Black from its making until a pass writes it; with
    /// `XIAOHU_XESS_UNCOVERED` one does in every frame.
    mask: ID3D12Resource,
    /// The depth of the last two frames, with `XIAOHU_XESS_UNCOVERED`.
    depth: Option<[ID3D12Resource; 2]>,
}

struct Kept {
    own: Own,
    /// The one of `Own::depth` the last pass wrote.
    latest: Option<usize>,
}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

impl Own {
    fn new(device: &ID3D12Device, size: [u32; 2], uncovered: bool) -> windows::core::Result<Own> {
        let texture = |format| -> windows::core::Result<ID3D12Resource> {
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
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let mut made: Option<ID3D12Resource> = None;
            // (Without `CREATE_NOT_ZEROED`: the runtime hands it out black.)
            // SAFETY: plain creation into an out pointer of ours.
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, REST, None, &mut made)? };
            let made = made.ok_or_else(windows::core::Error::empty)?;
            crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
            crate::residency::set_resource(device, &made, crate::residency::Priority::Critical);
            Ok(made)
        };
        Ok(Own {
            size,
            mask: texture(MASK_FORMAT)?,
            depth: if uncovered { Some([texture(DEPTH_FORMAT)?, texture(DEPTH_FORMAT)?]) } else { None },
        })
    }
}

/// What XeSS's mask is made of at a dispatch.
pub(crate) struct Inputs<'a> {
    pub(crate) depth: Option<&'a ID3D12Resource>,
    pub(crate) vectors: &'a ID3D12Resource,
    /// The dispatch's scale of the vectors: to render pixels, from this frame
    /// to the last.
    pub(crate) scale: [f32; 2],
    /// The depth is reversed, and the vectors are at the render size without
    /// the jitter: as the title has them, and as the pass reads them.
    pub(crate) plain: bool,
    /// The dispatch follows the last one, with no reset.
    pub(crate) follows: bool,
}

/// XeSS's mask for one dispatch, its textures there ([`xess_mask`]).
pub(crate) struct Ready(Own);

/// Whether a dispatch of `render` pixels can be given a mask: its textures
/// are made here, ahead of the context, which must know.
pub(crate) fn xess_mask(render: [u32; 2]) -> Option<Ready> {
    if !for_xess() || render.contains(&0) {
        return None;
    }
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(kept) = kept.as_ref()
        && kept.own.size == render
    {
        return Some(Ready(kept.own.clone()));
    }
    let host = crate::host::host()?;
    if uncovered_on() {
        pass(&host.device)?;
    }
    // (The lists still running keep the old ones.)
    *kept = None;
    match Own::new(&host.device, render, uncovered_on()) {
        Ok(own) => {
            *kept = Some(Kept { own: own.clone(), latest: None });
            Some(Ready(own))
        }
        Err(e) => {
            // Not tried again: XeSS's context would be made anew each time.
            give_up(&format!("no textures of {}x{} for it ({e})", render[0], render[1]));
            None
        }
    }
}

impl Ready {
    /// This dispatch's mask, recorded on `list` where it is a pass's.
    pub(crate) fn record(self, list: &HostList, state: &mut crate::draw::State, inputs: &Inputs) -> Mask {
        let Ready(own) = self;
        let particles = title_mask(list, own.size);
        let black = |own: Own| {
            list.keep(&own.mask);
            Mask { texture: own.mask, _held: None }
        };
        let Some(depths) = own.depth.clone() else {
            return particles.unwrap_or_else(|| black(own));
        };
        let Some((host, pass)) = crate::host::host().and_then(|host| Some((host, pass(&host.device)?))) else {
            return particles.unwrap_or_else(|| black(own));
        };
        // SAFETY: live textures of this dispatch.
        let format = |t: &ID3D12Resource| unsafe { t.GetDesc() }.Format;
        let depth = inputs.depth.and_then(|t| Some((t, depth_view(format(t))?)));
        let vectors = vectors_view(format(inputs.vectors));
        let latest = {
            let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            let latest = kept.as_ref().and_then(|k| k.latest);
            if let Some(kept) = kept.as_mut()
                && kept.own.size == own.size
            {
                kept.latest = depth.is_some().then_some(other(latest));
            }
            latest
        };
        let past = latest.filter(|_| inputs.follows && inputs.plain && depth.is_some() && vectors.is_some());
        let params = Params {
            size: own.size,
            to_pixels: inputs.scale,
            flags: (if particles.is_some() { PARTICLES_BOUND } else { 0 }) | (if past.is_some() { PAST_BOUND } else { 0 }),
        };
        crate::cardzones::own(list, "layer: upscaler mask");
        list.leave_mesh();
        #[cfg(feature = "diagnostics")]
        list.note_op(|| "upscaler mask (ours)".to_owned());
        #[cfg(not(feature = "diagnostics"))]
        list.note_own("layer: upscaler mask");
        crate::indirect_coalesce::flush(list);
        crate::barriers::drop_covered::opaque(list);
        crate::barriers::dirty_stages::mark_all(list);
        pass.record(
            &host.device,
            &list.list,
            [
                (depth.map(|d| d.0), depth.map_or(DEPTH_FORMAT, |d| d.1)),
                (vectors.map(|_| inputs.vectors), VECTORS_FORMAT),
                (particles.as_ref().map(Mask::texture), MASK_FORMAT),
                (past.map(|at| &depths[at]), DEPTH_FORMAT),
            ],
            [(&own.mask, MASK_FORMAT), (&depths[other(latest)], DEPTH_FORMAT)],
            &params,
        );
        for depth in &depths {
            list.keep(depth);
        }
        state.after_foreign(list);
        static SAID: AtomicBool = AtomicBool::new(false);
        if past.is_some() && !SAID.swap(true, Relaxed) {
            tracing::info!(
                render = format_args!("{}x{}", own.size[0], own.size[1]),
                "upscaler mask: XeSS is told which pixels were hidden a frame ago (XIAOHU_XESS_UNCOVERED)"
            );
        }
        black(own)
    }
}

/// The depth texture a pass writes: not the one the last pass did.
fn other(latest: Option<usize>) -> usize {
    latest.map_or(0, |at| 1 - at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_pass_ahead_of_the_transparent_objects_is_taken() {
        // R32_FLOAT, R8_UNORM, R8_UNORM.
        assert!(is_prepass(&[41, 61, 61]));
        assert!(!is_prepass(&[41, 61]), "two targets");
        assert!(!is_prepass(&[61, 61, 61]), "another first one");
        assert!(!is_prepass(&[29, 28, 28, 28, 28, 28]), "the opaque surfaces'");
        assert_eq!(PREPASS[PARTICLES], MASK_FORMAT.0);
    }

    #[test]
    fn a_mask_is_this_frames_or_none() {
        assert!(fresh(10, 10));
        assert!(fresh(9, 10), "bound before the count moved on");
        assert!(fresh(11, 10), "recorded side by side");
        assert!(!fresh(8, 10), "the title drew none this frame");
    }

    #[test]
    fn the_two_depths_take_turns() {
        assert_eq!(other(None), 0);
        assert_eq!(other(Some(0)), 1);
        assert_eq!(other(Some(1)), 0);
    }

    #[test]
    fn the_titles_depth_and_vectors_can_be_read() {
        assert_eq!(depth_view(DXGI_FORMAT_R32G8X24_TYPELESS), Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS));
        assert_eq!(depth_view(DXGI_FORMAT_R32_TYPELESS), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(depth_view(DXGI_FORMAT_R8G8B8A8_UNORM), None);
        assert_eq!(vectors_view(DXGI_FORMAT_R16G16_FLOAT), Some(DXGI_FORMAT_R16G16_FLOAT));
        assert_eq!(vectors_view(DXGI_FORMAT_R32G32_FLOAT), None);
    }

    // A row of 64 R32_FLOAT or R16G16_FLOAT pixels is one row of a buffer.
    const W: usize = 64;
    const H: usize = 16;
    const PITCH: usize = 256;

    /// The mask the pass's shader makes on the software device of a picture
    /// of `W` by `H`: `now` and `past` reversed depths, `moved` the vector of
    /// every pixel (pixels), `particles` the title's mask (0 to 255).
    fn run(now: &[f32], past: &[f32], moved: [f32; 2], particles: &[u8], flags: u32) -> Option<Vec<u8>> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::Interface;

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain queries and creation, into out pointers of ours.
        unsafe {
            let warp: IDXGIAdapter = CreateDXGIFactory1::<IDXGIFactory4>().ok()?.EnumWarpAdapter().ok()?;
            D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
        }
        let device = device?;
        let pass = Pass::new(&device).expect("the pass");
        let own = Own::new(&device, [W as u32, H as u32], true).expect("our textures");
        let depths = own.depth.expect("the depths");

        // The inputs, a row of `PITCH` bytes for each row of the picture.
        let words = |values: &[f32]| -> Vec<u8> { values.iter().flat_map(|v| v.to_le_bytes()).collect() };
        // (Whole and half numbers under 1024 are exact in half floats.)
        let half = |v: f32| -> u16 {
            if v == 0.0 {
                return 0;
            }
            let bits = v.to_bits();
            (((bits >> 16) & 0x8000) | ((((bits >> 23) & 0xFF) + 15 - 127) << 10) | ((bits >> 13) & 0x3FF)) as u16
        };
        let vector: Vec<u8> = moved.iter().flat_map(|v| half(*v).to_le_bytes()).collect();
        let rows: Vec<u8> = particles
            .chunks(W)
            .flat_map(|row| row.iter().copied().chain(std::iter::repeat_n(0, PITCH - W)))
            .collect();
        let inputs = [
            (DEPTH_FORMAT, words(now)),
            (VECTORS_FORMAT, vector.repeat(W * H)),
            (MASK_FORMAT, rows),
            (DEPTH_FORMAT, words(past)),
        ];

        let heap = |kind| D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let make = |heap_kind, desc: D3D12_RESOURCE_DESC, state| -> ID3D12Resource {
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation into an out pointer of ours.
            unsafe { device.CreateCommittedResource(&heap(heap_kind), D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
                .expect("a resource");
            made.expect("a resource")
        };
        let buffer = |kind, state| {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: (PITCH * H) as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            make(kind, desc, state)
        };
        let in_buffer = |buffer: &ID3D12Resource, format| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: W as u32,
                        Height: H as u32,
                        Depth: 1,
                        RowPitch: PITCH as u32,
                    },
                },
            },
        };
        let whole = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let made: Vec<(ID3D12Resource, ID3D12Resource, DXGI_FORMAT)> = inputs
            .iter()
            .map(|(format, bytes)| {
                assert_eq!(bytes.len(), PITCH * H);
                let texture = make(
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: W as u64,
                        Height: H as u32,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: *format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                let mut mapped = std::ptr::null_mut();
                // SAFETY: the buffer is as long as `bytes`.
                unsafe {
                    upload.Map(0, None, Some(&mut mapped)).expect("mapped");
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast::<u8>(), bytes.len());
                    upload.Unmap(0, None);
                }
                (texture, upload, *format)
            })
            .collect();
        let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let params = Params { size: [W as u32, H as u32], to_pixels: [1.0, 1.0], flags };
        // SAFETY: a live device; queue, list and fence are ours; every
        // resource lives past the fence's wait; the mapped range is ours.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .expect("a queue");
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
            for (texture, upload, format) in &made {
                list.CopyTextureRegion(&whole(texture), 0, 0, 0, &in_buffer(upload, *format), None);
                list.ResourceBarrier(&[crate::host::transition(texture, D3D12_RESOURCE_STATE_COPY_DEST, REST)]);
            }
            pass.record(
                &device,
                &list,
                std::array::from_fn(|i| (Some(&made[i].0), made[i].2)),
                [(&own.mask, MASK_FORMAT), (&depths[0], DEPTH_FORMAT)],
                &params,
            );
            list.ResourceBarrier(&[crate::host::transition(&own.mask, REST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyTextureRegion(&in_buffer(&readback, MASK_FORMAT), 0, 0, 0, &whole(&own.mask), None);
            list.Close().expect("the list closed");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("a command list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("the fence signalled");
            let event = CreateEventW(None, false, false, None).expect("an event");
            fence.SetEventOnCompletion(1, event).expect("the fence's event");
            assert_eq!(WaitForSingleObject(event, 30_000).0, 0, "the pass did not finish in 30 s");
            let _ = windows::Win32::Foundation::CloseHandle(event);
            let mut mapped = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut mapped)).expect("mapped");
            let bytes = std::slice::from_raw_parts(mapped.cast::<u8>(), PITCH * H).to_vec();
            readback.Unmap(0, None);
            Some(bytes.chunks(PITCH).flat_map(|row| row[..W].to_vec()).collect())
        }
    }

    #[test]
    fn the_shader_marks_what_a_mover_uncovered_and_keeps_the_particles() {
        // Declared first, so dropped last: after the device.
        let _warp_lock = crate::warp_test_lock();
        const FAR: f32 = 0.01;
        const NEAR: f32 = 0.1;
        // A wall ten times nearer than the ground, over columns 20 to 29 a
        // frame ago and 26 to 35 now: it uncovered 20 to 25.
        let picture = |from: usize| -> Vec<f32> {
            (0..W * H).map(|n| if (from..from + 10).contains(&(n % W)) { NEAR } else { FAR }).collect()
        };
        let mut particles = vec![0u8; W * H];
        particles[8 * W + 50] = 100;
        let both = PARTICLES_BOUND | PAST_BOUND;
        let Some(got) = run(&picture(26), &picture(20), [0.0, 0.0], &particles, both) else {
            eprintln!("skipped: no software D3D12 device");
            return;
        };
        let marked = (UNCOVERED * 255.0).round() as u8;
        for (n, &value) in got.iter().enumerate() {
            let (x, y) = (n % W, n / W);
            // Not column 20: one past neighbour was already the ground.
            let want = match (x, y) {
                (50, 8) => 100,
                (21..=25, 1..=14) => marked,
                _ => 0,
            };
            assert_eq!(value, want, "pixel {x}, {y}");
        }

        // The camera moved and the whole picture with it: nothing is new.
        let still = run(&picture(26), &picture(20), [-6.0, 0.0], &particles, both).expect("as before");
        assert_eq!(still.iter().filter(|&&v| v != 0).count(), 1, "the particle alone");

        // No last frame (a cut): the particles alone.
        let cut = run(&picture(26), &picture(20), [0.0, 0.0], &particles, PARTICLES_BOUND).expect("as before");
        assert_eq!(cut, particles);
    }
}
