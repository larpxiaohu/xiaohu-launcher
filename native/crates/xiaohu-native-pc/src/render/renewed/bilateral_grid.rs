//! The local-exposure brightness grid (`fd46520032208bed`, `render/bilateral_grid.rs`), on the card:
//! made-up pictures across sizes (whole, partial, odd, `1488x832`, `2560x1440`), brightness regimes
//! (zeros, dark, bright, `Inf`/`NaN`), and gradient/overlay combinations, against the pack's own
//! `fd46520032208bed` (and the pack's own against itself as the noise).
use std::mem::ManuallyDrop;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::super::bilateral_grid::{HASH, PROGRAM};
use super::super::testgpu::{Gpu, committed};
use super::tiles::texture;

const RGBA: DXGI_FORMAT = DXGI_FORMAT_R32G32B32A32_FLOAT;
const BINS: u32 = 32;
const NOTHING: u32 = 0x7fc0_1234;

/// Maximum per-voxel error tolerated between the pack's program and ours: `FAR_ABS + FAR_REL * max(|a|, |b|)`.
/// Accounts for `1/512` histogram quantization on pixels landing within 1 ULP of a bin boundary and stock's
/// 64-term float reduction vs our exact integer sum across 8 warps.
const FAR_ABS: f32 = 0.05;
const FAR_REL: f32 = 0.0025;

/// Deterministic PRNG (same xorshift32 family as `sun.rs`).
fn numbers(mut seed: u32) -> impl FnMut() -> u32 {
    move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    }
}

fn rand01(rng: &mut impl FnMut() -> u32) -> f32 {
    (rng() & 0x00ff_ffff) as f32 * (1.0 / 16_777_216.0)
}

/// Bitwise-safe distance between two `f32` outputs (`NaN == NaN` is 0; finite vs `NaN`/`Inf` is `INFINITY`).
fn apart(a: f32, b: f32) -> f32 {
    if a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()) {
        0.0
    } else if a.is_nan() || b.is_nan() || a.is_infinite() || b.is_infinite() {
        f32::INFINITY
    } else {
        (a - b).abs()
    }
}

fn is_far(a: f32, b: f32) -> bool {
    let d = apart(a, b);
    if !d.is_finite() {
        return true;
    }
    let mag = a.abs().max(b.abs());
    d > FAR_ABS + FAR_REL * mag
}

fn put_f32(cb: &mut [u8; 256], offset: usize, val: f32) {
    cb[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
}

fn put_u32(cb: &mut [u8; 256], offset: usize, val: u32) {
    cb[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
}

#[derive(Clone, Copy, Debug)]
enum GradientMode {
    Off,
    On,
    ZeroRed,
}

#[derive(Clone, Copy, Debug)]
enum OverlayMode {
    Off,
    Flat,
    Vignette,
}

#[derive(Clone, Copy, Debug)]
enum SceneKind {
    Zeros,
    Dark,
    Bright,
    InfNan,
    UniformAndMixed,
    FullMix,
}

struct Case {
    label: String,
    img_size: [u32; 2],
    scene_size: [u32; 2],
    blend_size: [u32; 2],
    params: [u8; 256],
    adapt: [[f32; 4]; 8],
    exposure: f32,
    exposure_shift: u32,
    scene: Vec<[f32; 4]>,
    blend: Vec<[f32; 4]>,
}

impl Case {
    fn grid_size(&self) -> [u32; 3] {
        [self.img_size[0].div_ceil(64), self.img_size[1].div_ceil(64), BINS]
    }
}

#[expect(clippy::too_many_arguments, reason = "test case builder")]
fn make_case(
    label: String,
    img_size: [u32; 2],
    scene_size: [u32; 2],
    gradient: GradientMode,
    overlay: OverlayMode,
    scene_kind: SceneKind,
    exposure: f32,
    exposure_shift: u32,
    min_lum: f32,
    max_lum: f32,
    seed: u32,
) -> Case {
    let mut rng = numbers(seed);
    let mut params = [0u8; 256];

    // Row 15 (offset 240): inv_size.xy, img_size.xy.
    put_f32(&mut params, 240, 1.0 / img_size[0] as f32);
    put_f32(&mut params, 244, 1.0 / img_size[1] as f32);
    put_u32(&mut params, 248, img_size[0]);
    put_u32(&mut params, 252, img_size[1]);

    // Adapt texture (8x1): texel 2 = adapt_v, texel 3 = adapt_h, texel 4 = (0, min_lum, max_lum, 0).
    let mut adapt = [[0.0f32; 4]; 8];
    adapt[4] = [0.0, min_lum, max_lum, 0.0];

    match gradient {
        GradientMode::Off => {
            // Constant 1.0 vertical and horizontal gradients so `col == scene_col`.
            for off in [80, 84, 88, 96, 100, 104, 112, 116, 120, 148, 152, 156, 164, 168, 172, 180, 184, 188] {
                put_f32(&mut params, off, 1.0);
            }
            put_f32(&mut params, 224, 0.0);
        }
        GradientMode::On => {
            adapt[2] = [0.35, 0.65, 0.90, 0.0];
            adapt[3] = [0.25, 0.55, 0.85, 0.0];
            // Vertical 3-stop endpoints & ramps (rows 5..9, 13).
            put_f32(&mut params, 80, 0.55);
            put_f32(&mut params, 84, 0.70);
            put_f32(&mut params, 88, 0.85);
            put_f32(&mut params, 92, 0.12); // p80.w
            put_f32(&mut params, 96, 0.90);
            put_f32(&mut params, 100, 0.80);
            put_f32(&mut params, 104, 0.65);
            put_f32(&mut params, 108, 0.35); // p96.w
            put_f32(&mut params, 112, 0.45);
            put_f32(&mut params, 116, 0.60);
            put_f32(&mut params, 120, 0.95);
            put_f32(&mut params, 124, 0.08); // p112.w
            put_f32(&mut params, 128, 1.85); // p128.x
            put_f32(&mut params, 132, 1.40); // p128.y
            put_f32(&mut params, 136, 0.40); // p128.z
            put_f32(&mut params, 140, 0.30); // p128.w
            put_f32(&mut params, 144, 0.50); // p144.x
            // Horizontal 3-stop endpoints & ramps (rows 9..13).
            put_f32(&mut params, 148, 0.60);
            put_f32(&mut params, 152, 0.85);
            put_f32(&mut params, 156, 0.75);
            put_f32(&mut params, 160, 0.10); // p160.x
            put_f32(&mut params, 164, 0.95);
            put_f32(&mut params, 168, 0.72);
            put_f32(&mut params, 172, 0.58);
            put_f32(&mut params, 176, 0.40); // p176.x
            put_f32(&mut params, 180, 0.50);
            put_f32(&mut params, 184, 0.68);
            put_f32(&mut params, 188, 0.92);
            put_f32(&mut params, 192, 0.06); // p192.x
            put_f32(&mut params, 196, 1.75); // p192.y
            put_f32(&mut params, 200, 1.30); // p192.z
            put_f32(&mut params, 204, 0.45); // p192.w
            put_f32(&mut params, 208, 0.35); // p208.x
            put_f32(&mut params, 212, 0.25); // p208.y
            put_f32(&mut params, 216, 0.40); // p208.z
            put_f32(&mut params, 220, 0.55); // p208.w
            put_f32(&mut params, 224, 0.05); // min_w
        }
        GradientMode::ZeroRed => {
            // Zero red channel in v_col (0.0, 1.0, 1.0) paired with Inf texels to exercise `0.0 * Inf`.
            for off in [84, 88, 100, 104, 116, 120, 148, 152, 156, 164, 168, 172, 180, 184, 188] {
                put_f32(&mut params, off, 1.0);
            }
            put_f32(&mut params, 224, 0.0);
        }
    }

    match overlay {
        OverlayMode::Off => {
            put_u32(&mut params, 0, 0);
            put_u32(&mut params, 44, 0);
        }
        OverlayMode::Flat => {
            put_f32(&mut params, 0, 0.35); // blend_base != 0 -> blend_en = true
            put_f32(&mut params, 4, 0.25); // blend_scale
            put_u32(&mut params, 44, 0); // vig_en = false
        }
        OverlayMode::Vignette => {
            put_f32(&mut params, 0, 0.12); // blend_base != 0 -> blend_en = true
            put_f32(&mut params, 4, 0.78); // blend_scale
            put_f32(&mut params, 16, 0.48); // p16.x center x
            put_f32(&mut params, 20, 0.52); // p16.y center y
            put_f32(&mut params, 24, 2.40); // p16.z scale x (spans both r2 < 1 and r2 >= 1)
            put_f32(&mut params, 28, 2.10); // p16.w scale y
            put_f32(&mut params, 44, 1.15); // p44 vig_weight != 0 -> vig_en = true
            // Rotated 2x2 matrix p48 (cos 30 deg, -sin 30 deg, sin 30 deg, cos 30 deg).
            put_f32(&mut params, 48, 0.866_025_4);
            put_f32(&mut params, 52, -0.5);
            put_f32(&mut params, 56, 0.5);
            put_f32(&mut params, 60, 0.866_025_4);
            put_f32(&mut params, 64, 0.22); // p64.x inner radius^2
            put_f32(&mut params, 76, 1.35); // p64.w falloff gain
        }
    }

    let [sw, sh] = scene_size;
    let mut scene = Vec::with_capacity((sw * sh) as usize);
    for y in 0..sh {
        let ty = y / 64;
        for x in 0..sw {
            let tx = x / 64;
            let px = match scene_kind {
                SceneKind::Zeros => [0.0, 0.0, 0.0, 1.0],
                SceneKind::Dark => {
                    let v = rand01(&mut rng) * 0.018;
                    [v * 0.7, v, v * 1.4, 1.0]
                }
                SceneKind::Bright => {
                    let v = 3.0 + rand01(&mut rng) * 240.0;
                    [v * 1.2, v, v * 0.8, 1.0]
                }
                SceneKind::InfNan => match (x + y * 7) % 11 {
                    0 => [f32::INFINITY, 0.0, 0.0, 1.0],
                    1 => [f32::INFINITY, 0.5, 0.25, 1.0],
                    2 => [f32::NEG_INFINITY, 0.4, 0.4, 1.0],
                    3 => [f32::NEG_INFINITY, f32::INFINITY, 0.25, 1.0],
                    4 => [f32::NAN, 0.8, 0.8, 1.0],
                    5 => [0.0, 0.0, 0.0, 1.0],
                    6 => [0.002, 0.003, 0.001, 1.0],
                    7 => [60.0, 45.0, 80.0, 1.0],
                    _ => [0.15 + rand01(&mut rng) * 2.5, 0.1 + rand01(&mut rng) * 2.0, 0.2 + rand01(&mut rng) * 1.5, 1.0],
                },
                SceneKind::UniformAndMixed => match (tx + ty * 3) % 4 {
                    0 => [0.42, 0.42, 0.42, 1.0], // uniform warp -> WaveActiveAllEqual fast path
                    1 => [0.003, 0.004, 0.002, 1.0], // uniform dark warp
                    2 => [28.0, 22.0, 19.0, 1.0], // uniform bright warp
                    _ => {
                        let e = -8.0 + rand01(&mut rng) * 14.0;
                        let base = e.exp2();
                        [base * (0.4 + rand01(&mut rng)), base * (0.4 + rand01(&mut rng)), base * (0.4 + rand01(&mut rng)), 1.0]
                    }
                },
                SceneKind::FullMix => match (tx + ty * 5) % 6 {
                    0 => [0.0, 0.0, 0.0, 1.0], // whole zero tile
                    1 => [0.35, 0.48, 0.62, 1.0], // uniform sky/road tile (fast path)
                    2 => {
                        let v = 0.0005 + (x % 64) as f32 * 0.0004;
                        [v, v * 1.1, v * 0.8, 1.0]
                    }
                    3 => {
                        let v = 4.0 + (y % 64) as f32 * 2.5;
                        [v, v * 0.9, v * 1.3, 1.0]
                    }
                    4 if (x % 17 == 0 && y % 13 == 0) => match (x + y) % 3 {
                        0 => [f32::INFINITY, 0.2, 0.2, 1.0],
                        1 => [f32::NEG_INFINITY, 0.5, 0.5, 1.0],
                        _ => [f32::NAN, 0.5, 0.5, 1.0],
                    },
                    _ => {
                        let e = -9.0 + rand01(&mut rng) * 16.0;
                        let base = e.exp2();
                        [base * (0.3 + rand01(&mut rng)), base * (0.3 + rand01(&mut rng)), base * (0.3 + rand01(&mut rng)), 1.0]
                    }
                },
            };
            scene.push(px);
        }
    }

    let blend_size = [64, 64];
    let mut blend = Vec::with_capacity((blend_size[0] * blend_size[1]) as usize);
    for y in 0..blend_size[1] {
        for x in 0..blend_size[0] {
            let fx = x as f32 / blend_size[0] as f32;
            let fy = y as f32 / blend_size[1] as f32;
            blend.push([0.08 + 0.9 * fx, 0.05 + 0.8 * fy, 0.12 + 0.6 * (1.0 - fx), 1.0]);
        }
    }

    Case { label, img_size, scene_size, blend_size, params, adapt, exposure, exposure_shift: exposure_shift & 3, scene, blend }
}

fn texture3d(device: &ID3D12Device, format: DXGI_FORMAT, size: [u32; 3], flags: D3D12_RESOURCE_FLAGS) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: size[2] as u16,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let at_home = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain 3D texture creation.
    unsafe { device.CreateCommittedResource(&at_home, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }.unwrap();
    made.unwrap()
}

fn copy_box(
    list: &ID3D12GraphicsCommandList7,
    tex: &ID3D12Resource,
    buffer: &ID3D12Resource,
    format: DXGI_FORMAT,
    size: [u32; 3],
    pitch: u32,
    into: bool,
) {
    let whole = |r: &ID3D12Resource, kind, what| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed pointer kept alive by caller until list finishes.
        pResource: unsafe { std::mem::transmute_copy(r) },
        Type: kind,
        Anonymous: what,
    };
    let rows = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        Offset: 0,
        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: size[0], Height: size[1], Depth: size[2], RowPitch: pitch },
    };
    let t = whole(tex, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 });
    let b = whole(buffer, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: rows });
    let (to, from) = if into { (&t, &b) } else { (&b, &t) };
    // SAFETY: buffer size matches footprint.
    unsafe { list.CopyTextureRegion(to, 0, 0, 0, from, None) };
}

fn turn(list: &ID3D12GraphicsCommandList7, tex: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed pointer kept alive until list finishes.
                pResource: unsafe { std::mem::transmute_copy(tex) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    };
    // SAFETY: valid resource state transition.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

fn upload_buffer(device: &ID3D12Device, bytes: &[u8]) -> ID3D12Resource {
    let size = (bytes.len().max(256)).next_multiple_of(256) as u64;
    let buf = committed(device, D3D12_HEAP_TYPE_UPLOAD, size, D3D12_RESOURCE_FLAG_NONE);
    // SAFETY: upload buffer mapped for initial write then unmapped.
    unsafe {
        let mut ptr = std::ptr::null_mut();
        buf.Map(0, None, Some(&mut ptr)).unwrap();
        std::ptr::write_bytes(ptr.cast::<u8>(), 0, size as usize);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        buf.Unmap(0, None);
    }
    buf
}

fn upload_tex2d(gpu: &Gpu, size: [u32; 2], pixels: &[[f32; 4]]) -> ID3D12Resource {
    let row_bytes = size[0] as usize * 16;
    let pitch = row_bytes.next_multiple_of(256);
    let total = pitch * size[1] as usize;
    let stage = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, total as u64, D3D12_RESOURCE_FLAG_NONE);
    // SAFETY: staging buffer matches `size` and `pitch`.
    unsafe {
        let mut ptr = std::ptr::null_mut();
        stage.Map(0, None, Some(&mut ptr)).unwrap();
        let dst = std::slice::from_raw_parts_mut(ptr.cast::<u8>(), total);
        for y in 0..size[1] as usize {
            let row = &pixels[y * size[0] as usize..(y + 1) * size[0] as usize];
            let src = std::slice::from_raw_parts(row.as_ptr().cast::<u8>(), row_bytes);
            dst[y * pitch..y * pitch + row_bytes].copy_from_slice(src);
        }
        stage.Unmap(0, None);
    }
    let tex = texture(&gpu.device, RGBA, size, D3D12_RESOURCE_FLAG_NONE);
    gpu.run(|l| {
        turn(l, &tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
        copy_box(l, &tex, &stage, RGBA, [size[0], size[1], 1], pitch as u32, true);
        turn(l, &tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
    });
    tex
}

struct Harness {
    signature: ID3D12RootSignature,
    heap: ID3D12DescriptorHeap,
    step: usize,
}

impl Harness {
    fn new(gpu: &Gpu) -> Harness {
        // SAFETY: builds the exact `fd46520032208bed` root signature (`b0 space0`, `b128/t128 space1`, `t0..t2/u0 space2`, `s0 space0`).
        unsafe {
            let heap: ID3D12DescriptorHeap = gpu
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 4,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap();
            let step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let ranges = [
                D3D12_DESCRIPTOR_RANGE {
                    RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                    NumDescriptors: 3,
                    BaseShaderRegister: 0,
                    RegisterSpace: 2,
                    OffsetInDescriptorsFromTableStart: 0,
                },
                D3D12_DESCRIPTOR_RANGE {
                    RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                    NumDescriptors: 1,
                    BaseShaderRegister: 0,
                    RegisterSpace: 2,
                    OffsetInDescriptorsFromTableStart: 3,
                },
            ];
            let parameters = [
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 8 },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 128, RegisterSpace: 1 },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 128, RegisterSpace: 1 },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
            ];
            let sampler = D3D12_STATIC_SAMPLER_DESC {
                Filter: D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT,
                AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
                MaxLOD: 12.0,
                ShaderRegister: 0,
                RegisterSpace: 0,
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                ..Default::default()
            };
            let desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
            };
            let mut blob = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let signature: ID3D12RootSignature = gpu.device.CreateRootSignature(0, bytes).unwrap();
            Harness { signature, heap, step }
        }
    }

    fn pipeline(&self, gpu: &Gpu, code: &[u8]) -> ID3D12PipelineState {
        // SAFETY: `self.signature` and `code` stay alive for the PSO creation call.
        unsafe {
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(self.signature.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pso = gpu.device.CreateComputePipelineState(&desc).unwrap();
            ManuallyDrop::drop(&mut desc.pRootSignature);
            pso
        }
    }

    /// Uploads `case`'s inputs once and runs every pipeline in `psos` into a fresh `NOTHING`-seeded 3D grid.
    fn run_all(&self, gpu: &Gpu, case: &Case, psos: &[&ID3D12PipelineState]) -> Vec<Vec<[f32; 4]>> {
        let [gx, gy, gz] = case.grid_size();
        let params_buf = upload_buffer(&gpu.device, &case.params);
        // Put `exposure` at `case.exposure_shift` and poisonous values in the other 3 dwords so wrong `RawShifts` fails loudly.
        let mut exp_words = [f32::NAN.to_bits(); 4];
        exp_words[case.exposure_shift as usize] = case.exposure.to_bits();
        let exp_bytes: Vec<u8> = exp_words.into_iter().flat_map(u32::to_le_bytes).collect();
        let exp_buf = upload_buffer(&gpu.device, &exp_bytes);

        let adapt_tex = upload_tex2d(gpu, [8, 1], &case.adapt);
        let scene_tex = upload_tex2d(gpu, case.scene_size, &case.scene);
        let blend_tex = upload_tex2d(gpu, case.blend_size, &case.blend);
        let out_grid = texture3d(&gpu.device, RGBA, [gx, gy, gz], D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);

        let row_bytes = gx as usize * 16;
        let out_pitch = row_bytes.next_multiple_of(256);
        let out_total = out_pitch * gy as usize * gz as usize;

        // Pre-filled sentinel staging buffer so any unwritten voxel stays `NOTHING`.
        let sentinel_buf = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, out_total as u64, D3D12_RESOURCE_FLAG_NONE);
        // SAFETY: staging buffer initialized with sentinel words.
        unsafe {
            let mut ptr = std::ptr::null_mut();
            sentinel_buf.Map(0, None, Some(&mut ptr)).unwrap();
            let words = std::slice::from_raw_parts_mut(ptr.cast::<u32>(), out_total / 4);
            words.fill(NOTHING);
            sentinel_buf.Unmap(0, None);
        }
        let readback = committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, out_total as u64, D3D12_RESOURCE_FLAG_NONE);

        // SAFETY: heap descriptors point at live resources owned for the duration of `run_all`.
        unsafe {
            let base = self.heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + i * self.step };
            let srv2d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: RGBA,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
                },
            };
            gpu.device.CreateShaderResourceView(&adapt_tex, Some(&srv2d), at(0));
            gpu.device.CreateShaderResourceView(&scene_tex, Some(&srv2d), at(1));
            gpu.device.CreateShaderResourceView(&blend_tex, Some(&srv2d), at(2));
            let uav3d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: RGBA,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE3D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture3D: D3D12_TEX3D_UAV { MipSlice: 0, FirstWSlice: 0, WSize: gz },
                },
            };
            gpu.device.CreateUnorderedAccessView(&out_grid, None, Some(&uav3d), at(3));
        }

        let ud = [0u32, 0, 0, 0, 0, 0, case.exposure_shift, 0];
        let mut results = Vec::with_capacity(psos.len());
        for &pso in psos {
            gpu.run(|l| {
                turn(l, &adapt_tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                turn(l, &scene_tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                turn(l, &blend_tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                turn(l, &out_grid, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
                copy_box(l, &out_grid, &sentinel_buf, RGBA, [gx, gy, gz], out_pitch as u32, true);
                turn(l, &out_grid, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                // SAFETY: all bound resources, descriptors, root signature, and PSO outlive `gpu.run`.
                unsafe {
                    l.SetDescriptorHeaps(&[Some(self.heap.clone())]);
                    l.SetComputeRootSignature(&self.signature);
                    l.SetPipelineState(pso);
                    l.SetComputeRoot32BitConstants(0, 8, ud.as_ptr().cast(), 0);
                    l.SetComputeRootConstantBufferView(1, params_buf.GetGPUVirtualAddress());
                    l.SetComputeRootShaderResourceView(2, exp_buf.GetGPUVirtualAddress());
                    l.SetComputeRootDescriptorTable(3, self.heap.GetGPUDescriptorHandleForHeapStart());
                    l.Dispatch(gx, gy, 1);
                }
                turn(l, &out_grid, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
                copy_box(l, &out_grid, &readback, RGBA, [gx, gy, gz], out_pitch as u32, false);
                turn(l, &out_grid, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON);
                turn(l, &adapt_tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
                turn(l, &scene_tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
                turn(l, &blend_tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
            });

            let mut out = Vec::with_capacity((gx * gy * gz) as usize);
            // SAFETY: `gpu.run` waited on the fence; readback buffer holds all `gx * gy * gz` voxels.
            unsafe {
                let mut ptr = std::ptr::null_mut();
                readback.Map(0, None, Some(&mut ptr)).unwrap();
                let raw = std::slice::from_raw_parts(ptr.cast::<u8>(), out_total);
                for z in 0..gz as usize {
                    for y in 0..gy as usize {
                        let base = (z * gy as usize + y) * out_pitch;
                        let row = &raw[base..base + row_bytes];
                        for chunk in row.chunks_exact(16) {
                            out.push([
                                f32::from_le_bytes(chunk[0..4].try_into().unwrap()),
                                f32::from_le_bytes(chunk[4..8].try_into().unwrap()),
                                f32::from_le_bytes(chunk[8..12].try_into().unwrap()),
                                f32::from_le_bytes(chunk[12..16].try_into().unwrap()),
                            ]);
                        }
                    }
                }
                readback.Unmap(0, None);
            }
            results.push(out);
        }
        results
    }
}

/// Analytical GPU sanity check without needing `render.pack`: verifies weight conservation on whole,
/// odd partial edge tiles, all-zero tiles, and `Inf`/`NaN` texels.
#[test]
fn ours_conserves_weights_on_whole_and_partial_tiles() {
    if PROGRAM.is_empty() {
        return;
    }
    let Some(gpu) = Gpu::get() else { return };
    let h = Harness::new(&gpu);
    let pso = h.pipeline(&gpu, PROGRAM);
    let cases = [
        make_case("64x64 zeros".into(), [64, 64], [64, 64], GradientMode::Off, OverlayMode::Off, SceneKind::Zeros, 1.0, 0, 0.01, 10.0, 1),
        make_case("71x67 partial".into(), [71, 67], [71, 67], GradientMode::On, OverlayMode::Vignette, SceneKind::UniformAndMixed, 1.0, 2, 0.01, 16.0, 2),
        make_case("64x64 inf/nan".into(), [64, 64], [64, 64], GradientMode::ZeroRed, OverlayMode::Flat, SceneKind::InfNan, 1.0, 3, 0.01, 16.0, 3),
    ];
    for case in &cases {
        let [grid] = h.run_all(&gpu, case, &[&pso]).try_into().unwrap();
        let [gx, gy, gz] = case.grid_size();
        for ty in 0..gy {
            for tx in 0..gx {
                let tw = (case.img_size[0] - tx * 64).min(64);
                let th = (case.img_size[1] - ty * 64).min(64);
                let expected = (tw * th) as f32;
                let mut total_w = 0.0f32;
                for z in 0..gz {
                    let v = grid[((z * gy + ty) * gx + tx) as usize];
                    for ch in 0..4 {
                        assert_ne!(v[ch].to_bits(), NOTHING, "{}: unwritten ({tx},{ty},{z}) ch{ch}", case.label);
                        assert!(v[ch].is_finite(), "{}: non-finite ({tx},{ty},{z}) ch{ch}={}", case.label, v[ch]);
                    }
                    assert_eq!([v[0].to_bits(), v[0].to_bits()], [v[2].to_bits(), v[3].to_bits()], "{}: ({tx},{ty},{z})", case.label);
                    total_w += v[1];
                }
                assert!(
                    (total_w - expected).abs() <= 8.5,
                    "{}: tile ({tx},{ty}) weight {total_w} vs expected {expected}",
                    case.label
                );
            }
        }
    }
}

/// Made-up pictures across sizes (whole, odd partial, `1488x832`, `2560x1440`), brightness regimes
/// (zeros, dark, bright, `Inf`/`NaN`), and gradient/overlay combinations, through the pack's own
/// `fd46520032208bed` (twice, for its own noise) and through ours. All cases run before failing.
///
/// `XIAOHU_NATIVE_TEST_PACK=<render.pack>`.
#[test]
#[ignore = "needs the pack (a player's own, NVIDIA's) and compiled fd46520032208bed.fast.dxil"]
fn they_say_what_the_titles_own_programs_say() {
    use super::super::desc::Stage;
    use super::super::pack::{Pack, tests::real};
    let Some(gpu) = Gpu::get() else { return };
    assert!(!PROGRAM.is_empty(), "fd46520032208bed.fast.dxil is empty; run native/tools/bilateral-grid.ps1 first");
    let pack = Pack::open(&real()).unwrap();
    let theirs = pack.program(HASH, Stage::Compute).unwrap().code;
    assert!(*theirs != *PROGRAM, "fd46520032208bed: this is ours already");
    assert_eq!(super::declared(&theirs), super::declared(PROGRAM), "fd46520032208bed: this pack's binds something else, and stays");

    let h = Harness::new(&gpu);
    let pso_theirs = h.pipeline(&gpu, &theirs);
    let pso_ours = h.pipeline(&gpu, PROGRAM);

    let cases: Vec<Case> = vec![
        // Single-tile corner & regime matrix: zeros, dark, bright, Inf/NaN, 0*Inf, exposure=0, min==max.
        make_case("64x64 zeros grad=off ovl=off".into(), [64, 64], [64, 64], GradientMode::Off, OverlayMode::Off, SceneKind::Zeros, 1.0, 0, 0.005, 16.0, 101),
        make_case("64x64 dark grad=on ovl=off".into(), [64, 64], [64, 64], GradientMode::On, OverlayMode::Off, SceneKind::Dark, 0.4, 1, 0.005, 16.0, 102),
        make_case("64x64 bright grad=off ovl=flat".into(), [64, 64], [64, 64], GradientMode::Off, OverlayMode::Flat, SceneKind::Bright, 2.5, 2, 0.005, 16.0, 103),
        make_case("64x64 infnan grad=on ovl=vig".into(), [64, 64], [64, 64], GradientMode::On, OverlayMode::Vignette, SceneKind::InfNan, 1.2, 3, 0.005, 16.0, 104),
        make_case("64x64 infnan grad=zero_r ovl=off".into(), [64, 64], [64, 64], GradientMode::ZeroRed, OverlayMode::Off, SceneKind::InfNan, 1.0, 1, 0.005, 16.0, 105),
        make_case("64x64 infnan exp=0 grad=off ovl=off".into(), [64, 64], [64, 64], GradientMode::Off, OverlayMode::Off, SceneKind::InfNan, 0.0, 2, 0.005, 16.0, 106),
        make_case("64x64 min==max grad=on ovl=flat".into(), [64, 64], [64, 64], GradientMode::On, OverlayMode::Flat, SceneKind::UniformAndMixed, 1.0, 3, 0.5, 0.5, 107),
        make_case("64x64 min_lum=0 grad=on ovl=vig".into(), [64, 64], [64, 64], GradientMode::On, OverlayMode::Vignette, SceneKind::FullMix, 1.0, 0, 0.0, 16.0, 108),
        // Odd sizes (partial right, bottom, corner tiles, non-multiple of 16 and 64): all 4 grad/overlay combinations.
        make_case("191x113 mix grad=off ovl=off".into(), [191, 113], [191, 113], GradientMode::Off, OverlayMode::Off, SceneKind::FullMix, 1.0, 0, 0.002, 32.0, 201),
        make_case("191x113 mix grad=on ovl=off".into(), [191, 113], [191, 113], GradientMode::On, OverlayMode::Off, SceneKind::FullMix, 0.75, 1, 0.002, 32.0, 202),
        make_case("191x113 mix grad=off ovl=vig".into(), [191, 113], [191, 113], GradientMode::Off, OverlayMode::Vignette, SceneKind::InfNan, 1.5, 2, 0.002, 32.0, 203),
        make_case("191x113 mix grad=on ovl=vig".into(), [191, 113], [191, 113], GradientMode::On, OverlayMode::Vignette, SceneKind::UniformAndMixed, 1.3, 3, 0.002, 32.0, 204),
        // Second odd size + non-1:1 scene_tex scale (tests bilinear SampleLevel fallback).
        make_case("319x181 scaled_scene grad=on ovl=vig".into(), [319, 181], [160, 91], GradientMode::On, OverlayMode::Vignette, SceneKind::FullMix, 0.9, 1, 0.001, 64.0, 301),
        // Exact-width partial-bottom (like 1080/1440).
        make_case("640x360 mix grad=on ovl=vig".into(), [640, 360], [640, 360], GradientMode::On, OverlayMode::Vignette, SceneKind::FullMix, 1.1, 2, 0.002, 32.0, 401),
        // DLSS Balanced internal size: 1488x832 (24x13 tiles, partial right 16 px, exact height).
        make_case("1488x832 mix grad=off ovl=off".into(), [1488, 832], [1488, 832], GradientMode::Off, OverlayMode::Off, SceneKind::FullMix, 1.0, 0, 0.002, 32.0, 501),
        make_case("1488x832 mix grad=on ovl=off".into(), [1488, 832], [1488, 832], GradientMode::On, OverlayMode::Off, SceneKind::UniformAndMixed, 0.6, 1, 0.001, 64.0, 502),
        make_case("1488x832 dark+inf grad=off ovl=vig".into(), [1488, 832], [1488, 832], GradientMode::Off, OverlayMode::Vignette, SceneKind::InfNan, 1.8, 2, 0.005, 16.0, 503),
        make_case("1488x832 mix grad=on ovl=vig".into(), [1488, 832], [1488, 832], GradientMode::On, OverlayMode::Vignette, SceneKind::FullMix, 1.25, 3, 0.002, 32.0, 504),
        // Full 1440p output size: 2560x1440 (40x23 tiles, exact width, partial bottom 32 px).
        make_case("2560x1440 mix grad=off ovl=off".into(), [2560, 1440], [2560, 1440], GradientMode::Off, OverlayMode::Off, SceneKind::FullMix, 1.0, 0, 0.002, 32.0, 601),
        make_case("2560x1440 mix grad=on ovl=off".into(), [2560, 1440], [2560, 1440], GradientMode::On, OverlayMode::Off, SceneKind::Bright, 0.5, 1, 0.001, 64.0, 602),
        make_case("2560x1440 dark grad=off ovl=flat".into(), [2560, 1440], [2560, 1440], GradientMode::Off, OverlayMode::Flat, SceneKind::Dark, 0.3, 2, 0.005, 16.0, 603),
        make_case("2560x1440 mix grad=on ovl=vig".into(), [2560, 1440], [2560, 1440], GradientMode::On, OverlayMode::Vignette, SceneKind::FullMix, 1.15, 3, 0.002, 32.0, 604),
    ];

    let mut faults = Vec::new();
    let (mut self_differ, mut self_far, mut self_worst) = (0usize, 0usize, 0.0f32);
    let (mut total_voxels, mut total_exact, mut total_far, mut total_worst) = (0usize, 0usize, 0usize, 0.0f32);
    // Coverage counters: [empty bins, low bins (0..=4), mid bins (5..=26), high bins (27..=31), partial edge tiles].
    let mut seen = [0usize; 5];

    for case in &cases {
        let [a, a2, b]: [Vec<[f32; 4]>; 3] = h.run_all(&gpu, case, &[&pso_theirs, &pso_theirs, &pso_ours]).try_into().unwrap();
        let [gx, gy, gz] = case.grid_size();
        let voxels = (gx * gy * gz) as usize;
        total_voxels += voxels;

        let (mut case_exact, mut case_far, mut case_worst, mut case_self_worst) = (0usize, 0usize, 0.0f32, 0.0f32);
        let mut logged = 0usize;

        for z in 0..gz {
            for y in 0..gy {
                for x in 0..gx {
                    let i = ((z * gy + y) * gx + x) as usize;
                    let (va, va2, vb) = (a[i], a2[i], b[i]);

                    // Self-noise: title's own program against itself.
                    for ch in 0..4 {
                        if va[ch].to_bits() != va2[ch].to_bits() {
                            self_differ += 1;
                        }
                        let sd = apart(va[ch], va2[ch]);
                        case_self_worst = case_self_worst.max(sd);
                        self_worst = self_worst.max(sd);
                        if is_far(va[ch], va2[ch]) {
                            self_far += 1;
                        }
                    }

                    // Coverage tracking from title's reference grid.
                    if va[1] == 0.0 {
                        seen[0] += 1;
                    } else if z <= 4 {
                        seen[1] += 1;
                    } else if z >= 27 {
                        seen[3] += 1;
                    } else {
                        seen[2] += 1;
                    }

                    // Exact bit match and tolerance check across all 4 channels.
                    let all_bit_equal = (0..4).all(|ch| va[ch].to_bits() == vb[ch].to_bits());
                    if all_bit_equal {
                        case_exact += 1;
                    }
                    let mut voxel_bad = false;
                    if vb.iter().any(|v| v.to_bits() == NOTHING) {
                        voxel_bad = true;
                    }
                    if vb[0].to_bits() != vb[2].to_bits() || vb[0].to_bits() != vb[3].to_bits() {
                        voxel_bad = true;
                    }
                    for ch in 0..4 {
                        let d = apart(va[ch], vb[ch]);
                        case_worst = case_worst.max(d);
                        total_worst = total_worst.max(d);
                        if is_far(va[ch], vb[ch]) {
                            voxel_bad = true;
                        }
                    }
                    if voxel_bad {
                        case_far += 1;
                        if logged < 16 {
                            println!("  FAULT {} at ({x},{y},{z}): theirs={va:?}, ours={vb:?}", case.label);
                            logged += 1;
                        }
                    }
                }
            }
        }

        // Per-tile weight conservation & partial-tile coverage.
        let mut tile_weight_bad = 0usize;
        for y in 0..gy {
            for x in 0..gx {
                let tw = (case.img_size[0] - x * 64).min(64);
                let th = (case.img_size[1] - y * 64).min(64);
                if tw < 64 || th < 64 {
                    seen[4] += 1;
                }
                let expected = (tw * th) as f32;
                let (mut wa, mut wb) = (0.0f32, 0.0f32);
                for z in 0..gz {
                    let i = ((z * gy + y) * gx + x) as usize;
                    wa += a[i][1];
                    wb += b[i][1];
                }
                if (wb - expected).abs() > 8.5 || (wb - wa).abs() > 0.5 + 0.002 * expected {
                    tile_weight_bad += 1;
                    if tile_weight_bad <= 4 {
                        println!("  WEIGHT {} tile ({x},{y}) ({tw}x{th}): expected={expected}, theirs={wa}, ours={wb}", case.label);
                    }
                }
            }
        }

        total_exact += case_exact;
        total_far += case_far;
        println!(
            "{}: {case_exact}/{voxels} voxels bit-exact, {case_far} far (max diff {case_worst:.6}; title self-noise {case_self_worst:.6})",
            case.label
        );
        if case_far > 0 {
            faults.push(format!("{}: {case_far} of {voxels} voxels off (max diff {case_worst})", case.label));
        }
        if tile_weight_bad > 0 {
            faults.push(format!("{}: {tile_weight_bad} tiles failed weight conservation", case.label));
        }
    }

    println!(
        "totals: {total_exact}/{total_voxels} voxels bit-exact, {total_far} far (max diff {total_worst:.6}); \
         the title's own program against itself: {self_differ} channel bits differ, {self_far} far (max diff {self_worst:.6}); \
         seen [empty, low, mid, high, partial_tiles]={seen:?}"
    );
    if seen.iter().any(|&n| n == 0) {
        faults.push(format!("missing regime coverage: seen={seen:?}"));
    }
    let complaints = gpu.complaints();
    if !complaints.is_empty() {
        faults.push(format!("D3D12 debug complaints:\n{}", complaints.join("\n")));
    }
    assert!(faults.is_empty(), "{} faults:\n{}", faults.len(), faults.join("\n"));
}
