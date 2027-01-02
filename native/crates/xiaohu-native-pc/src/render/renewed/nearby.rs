//! The indirect light a point is given whose own of the frame before is gone, and how long leaves keep theirs
//! (`shaders/replace/light_nearby.hlsli` in 34fb51b8a0312e82), on the card: a made-up picture and what the program says of it.
use std::mem::ManuallyDrop;

use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::super::pipelines::tests::compiled;
use super::super::testgpu::{Gpu, committed};
use super::tiles::texture;

const RGBA: DXGI_FORMAT = DXGI_FORMAT_R32G32B32A32_FLOAT;
const FLOATS: DXGI_FORMAT = DXGI_FORMAT_R32G32_FLOAT;
const FLOAT: DXGI_FORMAT = DXGI_FORMAT_R32_FLOAT;
const WORDS: DXGI_FORMAT = DXGI_FORMAT_R32G32_UINT;
const WORD: DXGI_FORMAT = DXGI_FORMAT_R32_UINT;

/// What the program reads, by register, and what it writes: the last three are found through table 1's list.
const READ: [DXGI_FORMAT; 20] =
    [RGBA, RGBA, RGBA, RGBA, FLOATS, FLOATS, WORD, WORDS, FLOATS, FLOAT, FLOAT, RGBA, RGBA, WORD, WORD, WORDS, WORD, RGBA, WORD, RGBA];
const WRITTEN: [DXGI_FORMAT; 11] = [RGBA, RGBA, FLOAT, FLOATS, WORD, RGBA, RGBA, RGBA, RGBA, WORD, WORD];
const LISTED: [usize; 3] = [22, 23, 26];
const PREV_MIRRORED: usize = 0;
const PREV_LIGHT: usize = 1;
const PREV_THROUGH: usize = 2;
const PREV_NORMAL: usize = 5;
const KIND: usize = 7;
const MOTION: usize = 8;
const DEPTH: usize = 9;
const PREV_DEPTH: usize = 10;
const NORMAL: usize = 11;
const THROUGH: usize = 12;
const PREV_META: usize = 13;
const STEADY: usize = 14;
const FLAGS: usize = 15;
const PREV_HALF: usize = 16;
const MIRRORED: usize = 17;
const HALF: usize = 18;
const LIGHT: usize = 19;
/// Of what is written: the light, and kind and frames.
const SAYS_LIGHT: usize = 8;
const SAYS_META: usize = 4;
/// And what is mirrored (the one that is always written).
const SAYS_MIRRORED: usize = 6;

const OTHER: u32 = 0;
const LEAVES: u32 = 3;

fn words(format: DXGI_FORMAT) -> usize {
    match format {
        RGBA => 4,
        FLOATS | WORDS => 2,
        _ => 1,
    }
}

/// A point now: how far away, of what kind, how bright, how steady its probe's light is (of 15), and whether it mirrors.
#[derive(Clone, Copy)]
struct Now {
    away: f32,
    kind: u32,
    light: f32,
    steady: u32,
    mirrors: bool,
}

/// And what the frame before says at its place.
#[derive(Clone, Copy)]
struct Before {
    away: f32,
    kind: u32,
    light: f32,
    frames: u32,
    turned: bool,
}

const NOW: Now = Now { away: 10.0, kind: OTHER, light: 9.0, steady: 15, mirrors: false };
const BEFORE: Before = Before { away: 10.0, kind: OTHER, light: 1.0, frames: 7, turned: false };

struct Scene {
    size: [u32; 2],
    /// Every other point has no light of this frame.
    halves: bool,
    read: Vec<Vec<u32>>,
}

impl Scene {
    fn of(size: [u32; 2], now: impl Fn(u32, u32) -> Now, before: impl Fn(u32, u32) -> Before) -> Scene {
        let count = (size[0] * size[1]) as usize;
        let mut s = Scene { size, halves: false, read: READ.iter().map(|&f| vec![0; count * words(f)]).collect() };
        for i in 0..count {
            let (x, y) = (i as u32 % size[0], i as u32 / size[0]);
            let (n, b) = (now(x, y), before(x, y));
            s.put(LIGHT, i, &[n.light; 3].map(f32::to_bits));
            s.put(PREV_LIGHT, i, &[b.light; 3].map(f32::to_bits));
            s.put(DEPTH, i, &[(1.0 - 1.0 / n.away).to_bits()]);
            s.put(PREV_DEPTH, i, &[b.away.to_bits()]);
            s.put(KIND, i, &[0, n.kind]);
            s.put(STEADY, i, &[n.steady]);
            s.put(FLAGS, i, &[0, if n.mirrors { 4 } else { 0 }]);
            s.put(PREV_META, i, &[b.kind << 6 | b.frames]);
            // Towards the camera, two numbers of twelve bits in three of eight; and sixty degrees off that.
            s.put(NORMAL, i, &[0.25f32, 8.25, 128.25].map(|v| (v / 255.0).to_bits()));
            s.put(PREV_NORMAL, i, &[if b.turned { 0.817f32 } else { 0.5 }, 0.5].map(f32::to_bits));
        }
        s
    }

    fn put(&mut self, texture: usize, at: usize, texel: &[u32]) {
        let n = words(READ[texture]);
        self.read[texture][at * n..][..texel.len()].copy_from_slice(texel);
    }

    /// What `code` makes of it, run `times`: each texture it writes, and the milliseconds a run took.
    fn run(&self, gpu: &Gpu, code: &[u8], times: u32) -> (Vec<Vec<u32>>, f32) {
        let buffer = |words: &[u32]| {
            let b = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, words.len().max(64) as u64 * 4, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            gpu.write_buffer(&b, 0, &words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>());
            b
        };
        let bits = |all: &[(usize, f32)], len: usize| {
            let mut w = vec![0u32; len];
            all.iter().for_each(|&(at, v)| w[at] = v.to_bits());
            w
        };
        let [w, h] = self.size.map(|s| s as f32);
        // The settings: its size, that there is a frame before, how far off a depth may be, for how many frames at most, and how directions count.
        let mut main = bits(&[(4, w), (5, h), (6, 1.0 / w), (7, 1.0 / h), (31, 20.0), (35, 1.0), (46, 1.0), (66, 20.0), (122, 1.0), (128, w / 2.0), (129, h / 2.0)], 33 * 4);
        (main[8], main[33], main[34]) = (1, 32, 32);
        let constants = [
            main,
            vec![0; 43 * 4],
            vec![0; 158 * 4],
            // The camera stands still: a place on the screen is where it was.
            bits(&[(104, 1.0), (109, 1.0), (115, 1.0)], 30 * 4),
        ]
        .map(|w| buffer(&w));
        let camera = bits(&[(2, 1.0), (4, 1.0), (8, 1.0), (12, 1.0), (14, 1000.0), (19, 1.0), (20, 1.0)], 24);
        let exposures = bits(&[(0, 1.0), (1, 1.0)], 4);
        let mut list = vec![0u32; 64];
        LISTED.iter().zip(28..).for_each(|(&entry, at)| list[entry] = at);
        let raw = [camera, exposures.clone(), exposures, list].map(|w| buffer(&w));
        let read: Vec<ID3D12Resource> = READ
            .iter()
            .zip(&self.read)
            .map(|(&f, texels)| {
                let t = texture(&gpu.device, f, self.size, D3D12_RESOURCE_FLAG_NONE);
                gpu.copy_rows(&t, &buffer(texels), f, self.size, self.size[0] * words(f) as u32 * 4, true);
                t
            })
            .collect();
        let written: Vec<ID3D12Resource> = WRITTEN.iter().map(|&f| texture(&gpu.device, f, self.size, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)).collect();
        let took = launch(gpu, code, &constants, &raw, &read, &written, [self.size[0].div_ceil(8), self.size[1].div_ceil(4)], self.halves, times);
        let said = WRITTEN.iter().zip(&written).map(|(&f, t)| {
            let bytes = u64::from(self.size[0] * self.size[1]) * words(f) as u64 * 4;
            let b = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE);
            gpu.copy_rows(t, &b, f, self.size, self.size[0] * words(f) as u32 * 4, false);
            gpu.read_buffer(&b, 0, bytes).as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect()
        });
        (said.collect(), took)
    }

    /// The light of a point, and of how many frames it is said to be.
    fn says(&self, said: &[Vec<u32>], [x, y]: [u32; 2]) -> (f32, u32) {
        let i = (y * self.size[0] + x) as usize;
        (f32::from_bits(said[SAYS_LIGHT][i * 4]), said[SAYS_META][i] & 15)
    }
}

/// Binds as the pack does on NVIDIA's cards: constants and raw buffers by their addresses, the pictures in a table.
#[allow(clippy::too_many_arguments, reason = "a test's")]
fn launch(
    gpu: &Gpu,
    code: &[u8],
    constants: &[ID3D12Resource; 4],
    raw: &[ID3D12Resource; 4],
    read: &[ID3D12Resource],
    written: &[ID3D12Resource],
    groups: [u32; 2],
    halves: bool,
    times: u32,
) -> f32 {
    // SAFETY: plain creations and a list that runs to its end before what it uses goes; the descriptions outlive the calls.
    unsafe {
        let heap: ID3D12DescriptorHeap = gpu
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 32, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 })
            .unwrap();
        let step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let place = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + i * step };
        read.iter().enumerate().for_each(|(i, t)| gpu.device.CreateShaderResourceView(t, None, place(i)));
        written.iter().enumerate().for_each(|(i, t)| gpu.device.CreateUnorderedAccessView(t, None, None, place(read.len() + i)));

        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE { RangeType: kind, NumDescriptors: count, BaseShaderRegister: 0, RegisterSpace: 2, OffsetInDescriptorsFromTableStart: at };
        let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 20, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 8, 20)];
        let root = |kind, register| D3D12_ROOT_PARAMETER {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: register, RegisterSpace: 1 } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let mut parameters = vec![D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 8 } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        }];
        parameters.extend((128..132).map(|r| root(D3D12_ROOT_PARAMETER_TYPE_CBV, r)));
        parameters.extend([128, 129, 130, 252].map(|r| root(D3D12_ROOT_PARAMETER_TYPE_SRV, r)));
        parameters.push(D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
        let samplers = [(0, D3D12_FILTER_MIN_MAG_MIP_POINT), (1, D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT)].map(|(register, filter)| D3D12_STATIC_SAMPLER_DESC {
            Filter: filter,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxLOD: D3D12_FLOAT32_MAX,
            ShaderRegister: register,
            ..Default::default()
        });
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: parameters.len() as u32,
            pParameters: parameters.as_ptr(),
            NumStaticSamplers: 2,
            pStaticSamplers: samplers.as_ptr(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
        };
        let mut blob = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let signature: ID3D12RootSignature =
            gpu.device.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())).unwrap();
        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(signature.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        let pipeline: ID3D12PipelineState = gpu.device.CreateComputePipelineState(&desc).unwrap();
        ManuallyDrop::drop(&mut desc.pRootSignature);
        let began = std::time::Instant::now();
        gpu.run(|l| {
            l.SetDescriptorHeaps(&[Some(heap.clone())]);
            l.SetComputeRootSignature(&signature);
            l.SetPipelineState(&pipeline);
            l.SetComputeRoot32BitConstants(0, 8, [0, 0, 0, 0, 0, 0, 0, u32::from(halves)].as_ptr().cast(), 0);
            constants.iter().zip(1..).for_each(|(b, i)| l.SetComputeRootConstantBufferView(i, b.GetGPUVirtualAddress()));
            raw.iter().zip(5..).for_each(|(b, i)| l.SetComputeRootShaderResourceView(i, b.GetGPUVirtualAddress()));
            l.SetComputeRootDescriptorTable(9, heap.GetGPUDescriptorHandleForHeapStart());
            for _ in 0..times {
                l.Dispatch(groups[0], groups[1], 1);
                l.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
            }
        });
        began.elapsed().as_secs_f32() * 1000.0 / times as f32
    }
}

/// The program with its views at registers, compiled here.
fn ours() -> Option<Vec<u8>> {
    ours_with("")
}

/// The one that stands in for it with the part `young_light` (`render/young_light.rs`).
fn ours_young() -> Option<Vec<u8>> {
    ours_with("#define XIAOHU_NATIVE_YOUNG_LIGHT\n")
}

fn ours_with(word: &str) -> Option<Vec<u8>> {
    let shared = include_str!("../../../../../shaders/replace/view_heap_layout.hlsli");
    let nearby = include_str!("../../../../../shaders/replace/light_nearby.hlsli");
    let program = include_str!("../../../../../shaders/replace/34fb51b8a0312e82.compute.hlsl");
    let young = include_str!("../../../../../shaders/replace/light_young.hlsli");
    let program = program.replace("#include \"view_heap_layout.hlsli\"", shared).replace("#include \"light_nearby.hlsli\"", nearby);
    let program = program.replace("#include \"light_young.hlsli\"", young);
    compiled("cs_6_6", &format!("#define XIAOHU_NATIVE_PACK_TABLES\n{word}{program}"))
}

const SIZE: [u32; 2] = [64, 32];

#[track_caller]
fn about((light, frames): (f32, u32), want: f32, of: u32, what: &str) {
    assert!((light - want).abs() < 0.002 * want.max(1.0) && frames == of, "{what}: {light} of {frames} frames, not {want} of {of}");
}

/// What is brighter than one is mixed by its root: 9 now and 1 before, the now a share of `n`.
fn mixed(n: f32) -> f32 {
    (3.0 + (1.0 - 3.0) * (1.0 - 1.0 / n)).powi(2)
}

#[test]
fn a_light_that_fits_is_kept_as_the_title_keeps_it_and_longer_on_leaves() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours()) else { return };
    let cases = [
        (OTHER, 15, 8, "steady"),
        (OTHER, 3, 3, "less so"),
        (OTHER, 0, 1, "not at all"),
        (1, 3, 3, "a person"),
        (LEAVES, 15, 8, "steady light on leaves"),
        (LEAVES, 3, 8, "less so there"),
        (LEAVES, 0, 8, "not at all there"),
    ];
    for (kind, steady, frames, what) in cases {
        let s = Scene::of(SIZE, |_, _| Now { kind, steady, ..NOW }, |_, _| Before { kind, ..BEFORE });
        about(s.says(&s.run(&gpu, &code, 1).0, [20, 10]), mixed(frames as f32), frames, what);
    }
}

#[test]
fn a_point_whose_own_light_is_gone_takes_it_from_nearby() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours()) else { return };
    {
        let kind = LEAVES;
        let strip = |x: u32, b: Before| if x / 2 == 10 { Before { away: 20.0, light: 50.0, ..b } } else { b };
        let s = Scene::of(SIZE, |_, y| Now { kind, mirrors: y > 20, ..NOW }, |x, _| strip(x, Before { kind, ..BEFORE }));
        let said = s.run(&gpu, &code, 1).0;
        for x in 19..23 {
            about(s.says(&said, [x, 10]), mixed(8.0), 8, "beside what was in front");
        }
        // (The frames of a mirroring point's reflections go by the same number, and those have none from nearby.)
        about(s.says(&said, [20, 25]), mixed(8.0), 4, "a mirroring one");
        about(s.says(&said, [10, 25]), mixed(8.0), 8, "a mirroring one that has its own");
    }
    // One that has turned: the light of a leaf's other side will do.
    for (kind, want, frames) in [(OTHER, 9.0, 1), (LEAVES, mixed(8.0), 8)] {
        let s = Scene::of(SIZE, |_, _| Now { kind, ..NOW }, |_, _| Before { kind, turned: true, ..BEFORE });
        about(s.says(&s.run(&gpu, &code, 1).0, [20, 10]), want, frames, "turned");
    }
}

/// Something stood before the ground a frame ago, sixteen points wide, and the ground beside it was dark: its edge as it was is not to be seen.
#[test]
fn what_drives_on_leaves_no_ring_on_the_ground() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours()) else { return };
    for kind in [OTHER, 1, 2] {
        let was = |x: u32| if (20..36).contains(&x) { Before { away: 5.0, light: 50.0, kind, ..BEFORE } } else { Before { kind, ..BEFORE } };
        let s = Scene::of(SIZE, |_, _| Now { kind, ..NOW }, |x, _| was(x));
        let said = s.run(&gpu, &code, 1).0;
        for x in 20..36 {
            about(s.says(&said, [x, 10]), 9.0, 1, "where it stood");
        }
        about(s.says(&said, [10, 10]), mixed(8.0), 8, "beside it");
    }
}

#[test]
fn where_none_is_near_this_frames_light_is_evened_out() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours()) else { return };
    // Stripes of 0 and 16 two points wide, and further down something far behind that is very bright.
    let now = |x: u32, y: u32| Now { away: if y < 16 { 10.0 } else { 30.0 }, light: if y >= 16 { 400.0 } else { (x / 2 % 2 * 16) as f32 }, kind: LEAVES, ..NOW };
    let s = Scene::of(SIZE, now, |_, _| Before { away: 100.0, ..BEFORE });
    let said = s.run(&gpu, &code, 1).0;
    about(s.says(&said, [20, 8]), (6.0f32 * 4.0 / 9.0).powi(2), 1, "a dark one");
    about(s.says(&said, [22, 8]), (3.0f32 * 4.0 / 9.0).powi(2), 1, "a bright one");
    about(s.says(&said, [20, 15]), (4.0f32 * 4.0 / 6.0).powi(2), 1, "at an edge, without what is behind");
    // What is of another kind does not count either.
    let s = Scene::of(SIZE, |x, y| Now { kind: (x / 2 + 1) % 2 * LEAVES, ..now(x, y) }, |_, _| Before { away: 100.0, ..BEFORE });
    let said = s.run(&gpu, &code, 1).0;
    about(s.says(&said, [20, 8]), 0.0, 1, "leaves");
    about(s.says(&said, [22, 8]), 16.0, 1, "what is among them");
}

/// The grain of a light of few rays: one of five numbers from 0 to 1, by place and frame.
fn grain(x: u32, y: u32, frame: u32) -> f32 {
    let h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ frame.wrapping_mul(0xC2B2_AE3D);
    let h = (h ^ h >> 15).wrapping_mul(0x2C1B_3C6D);
    ((h ^ h >> 13) % 5) as f32 / 4.0
}

/// How far lights lie from their mean, as a rule.
fn rough(lights: impl Iterator<Item = f32>) -> f32 {
    let all: Vec<f32> = lights.collect();
    let mean = all.iter().sum::<f32>() / all.len() as f32;
    (all.iter().map(|l| (l - mean).powi(2)).sum::<f32>() / all.len() as f32).sqrt()
}

/// What is well inside the picture.
fn middle() -> impl Iterator<Item = [u32; 2]> {
    (8..24).flat_map(|y| (8..56).map(move |x| [x, y]))
}

/// A direction as this frame's and the last one's pictures hold it (one that looks the way the camera's depth grows).
fn facing([x, y, z]: [f32; 3]) -> ([u32; 3], [u32; 2]) {
    let all = x.abs() + y.abs() + z.abs();
    let [x, y] = [x / all, y / all];
    let [low, high] = [x, y].map(|v| ((v + 1.0) * 2047.5).round() as u32);
    let bits = low | high << 12;
    ([bits & 255, bits >> 8 & 255, bits >> 16].map(|b| ((b as f32 + 0.25) / 255.0).to_bits()), [x, y].map(|v| (v * 0.5 + 0.5).to_bits()))
}

/// A light of six frames or fewer shows the few rays of each, and the title's way evens out none but the very first; one that is older is left as it is.
#[test]
fn a_young_light_is_evened_out_and_an_older_one_is_not() {
    let (Some(gpu), Some(code), Some(packs)) = (Gpu::get(), ours_young(), ours()) else { return };
    for kind in [OTHER, 1, 2] {
        // (How much of the grain is left at the most. This frame's light counts for one part in so many frames.)
        for (frames, left) in [(1, 0.25), (2, 0.25), (3, 0.4), (4, 0.4), (5, 0.55), (6, 0.8)] {
            // (Of no frames so far: what a frame at rest leaves where it found nothing, `render/gather_rest.rs`.)
            let s = Scene::of(SIZE, |x, y| Now { kind, light: grain(x, y, 0), ..NOW }, |_, _| Before { kind, light: 0.5, frames: frames - 1, ..BEFORE });
            let raw = rough(middle().map(|[x, y]| grain(x, y, 0))) / frames as f32;
            let [young, old] = [&code, &packs].map(|code| s.run(&gpu, code, 1).0);
            assert_eq!(s.says(&young, [20, 10]).1, frames, "kind {kind}");
            let of = |said: &[Vec<u32>]| rough(middle().map(|at| s.says(said, at).0));
            assert!(of(&young) < left * raw, "kind {kind}, {frames} frames: {} of {raw}", of(&young));
            assert!(of(&old) > 0.98 * raw, "kind {kind}, {frames} frames: the pack's shows them as they are, {} of {raw}", of(&old));
        }
        for frames in [7, 8, 14] {
            let s = Scene::of(SIZE, |x, y| Now { kind, light: grain(x, y, 0), ..NOW }, |_, _| Before { kind, light: 0.5, frames: frames - 1, ..BEFORE });
            let [young, old] = [&code, &packs].map(|code| s.run(&gpu, code, 1).0);
            for at in middle() {
                assert!((s.says(&young, at).0 - s.says(&old, at).0).abs() < 1.0e-5, "kind {kind}, {frames} frames at {at:?}");
            }
        }
    }
}

/// A road that one looks along: a fifth of its depth from row to row at the far end, so that by depth alone no point has anybody near above or below it.
#[test]
fn a_young_light_is_evened_out_on_a_road_one_looks_along() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours_young()) else { return };
    let away = |y: u32| 2.0 / (0.8 - 0.6 * (1.0 - (y as f32 + 0.5) / 32.0 * 2.0));
    let (now, before) = facing([0.0, -0.6, 0.8]);
    for frames in [1, 2] {
        let was = |y| if frames == 1 { 1000.0 } else { away(y) };
        let mut s = Scene::of(SIZE, |x, y| Now { away: away(y), light: grain(x, y, 0), ..NOW }, |_, y| Before { away: was(y), light: 0.5, frames: 1, ..BEFORE });
        for i in 0..(SIZE[0] * SIZE[1]) as usize {
            s.put(NORMAL, i, &now);
            s.put(PREV_NORMAL, i, &before);
        }
        let said = s.run(&gpu, &code, 1).0;
        let (got, raw) = (rough(middle().map(|at| s.says(&said, at).0)), rough(middle().map(|[x, y]| grain(x, y, 0))) / frames as f32);
        assert!(s.says(&said, [20, 10]).1 == frames && got < 0.25 * raw, "{frames} frames: {got} of {raw}");
    }
}

/// What is thin keeps its light, and gives none to what is behind it or beside it.
#[test]
fn a_young_light_stays_on_its_own_side() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours_young()) else { return };
    for frames in [1, 2, 4, 6] {
        // Posts one point wide before a road.
        let post = |x: u32| x % 8 == 4;
        let (away, light) = (|x| if post(x) { 9.0 } else { 10.0 }, |x| if post(x) { 0.1 } else { 0.8 });
        let was = |x, _| Before { away: away(x), light: light(x), frames: frames - 1, ..BEFORE };
        let s = Scene::of(SIZE, |x, _| Now { away: away(x), light: light(x), ..NOW }, was);
        let said = s.run(&gpu, &code, 1).0;
        for at in middle() {
            about(s.says(&said, at), light(at[0]), frames, "posts");
        }
        // The side of a kerb, three points high, as far away as the road beside it and facing another way.
        let side = |y: u32| (14..17).contains(&y);
        let light = |y| if side(y) { 0.1 } else { 0.8 };
        let mut s = Scene::of(SIZE, |_, y| Now { light: light(y), ..NOW }, |_, y| Before { light: light(y), frames: frames - 1, ..BEFORE });
        let (now, before) = facing([1.0, 0.0, 0.0]);
        for i in (0..SIZE[0] * SIZE[1]).filter(|i| side(i / SIZE[0])) {
            s.put(NORMAL, i as usize, &now);
            s.put(PREV_NORMAL, i as usize, &before);
        }
        let said = s.run(&gpu, &code, 1).0;
        for at in middle() {
            about(s.says(&said, at), light(at[1]), frames, "a kerb");
        }
    }
}

/// Where every other point has no light of this frame, what lay in its memory stays there, at any age and at the picture's edge too.
#[test]
fn a_young_light_takes_nothing_from_points_left_out() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours_young()) else { return };
    for frames in 1..8 {
        let s = left_out(|_, _| Now { light: 0.5, ..NOW }, |_, _| Before { light: 0.5, frames: frames - 1, ..BEFORE });
        let said = s.run(&gpu, &code, 1).0;
        for [x, y] in (0..SIZE[1]).flat_map(|y| (0..SIZE[0]).map(move |x| [x, y])) {
            let light = s.says(&said, [x, y]).0;
            assert!((light - 0.5).abs() < 0.002, "{frames} frames, {x} {y}: {light}");
        }
    }
}

/// Something dark drives over a road, frame by frame, each with what the one before wrote: the road behind it is as bright as the rest of it, in every column
/// (no ring), and smoother than the pack's.
#[test]
fn the_road_behind_what_drives_is_even() {
    let (Some(gpu), Some(code), Some(packs)) = (Gpu::get(), ours_young(), ours()) else { return };
    let size = [96u32, 64];
    for halves in [false, true] {
        let roughest = [&code, &packs].map(|code| {
            let mut before: Option<Vec<Vec<u32>>> = None;
            let mut roughest = 0.0f32;
            for frame in 0..16 {
                let car = |x: u32| (4 + 4 * frame..28 + 4 * frame).contains(&x);
                let now = |x, y| if car(x) { Now { away: 7.0, light: 0.02, ..NOW } } else { Now { light: 0.6 + 0.4 * grain(x, y, frame), ..NOW } };
                let mut s = Scene::of(size, now, |_, _| Before { away: 100.0, ..BEFORE });
                s.halves = halves;
                for (reads, wrote) in before.iter().flat_map(|w| [(PREV_LIGHT, SAYS_LIGHT), (PREV_DEPTH, 2), (PREV_NORMAL, 3), (PREV_META, SAYS_META)].map(|(r, n)| (r, &w[n]))) {
                    s.read[reads].clone_from(wrote);
                }
                let said = s.run(&gpu, code, 1).0;
                for x in (8..4 + 4 * frame).filter(|_| frame > 7) {
                    let column = || (0..size[1] - 1).map(|y| s.says(&said, [x, y]).0);
                    let mean = column().sum::<f32>() / (size[1] - 1) as f32;
                    assert!((mean - 0.8).abs() < 0.04, "halves {halves}, frame {frame}, column {x}: {mean}");
                    roughest = roughest.max(rough(column()));
                }
                before = Some(said);
            }
            roughest
        });
        assert!(roughest[0] < 0.8 * roughest[1], "halves {halves}: {roughest:?}");
    }
}

/// A scene whose points with an odd sum hold what lay in the memory before: very bright.
fn left_out(now: impl Fn(u32, u32) -> Now, before: impl Fn(u32, u32) -> Before) -> Scene {
    let mut s = Scene::of(SIZE, |x, y| Now { light: if (x + y) % 2 == 1 { 5000.0 } else { now(x, y).light }, ..now(x, y) }, before);
    s.halves = true;
    let odd = |i: u32| (i % SIZE[0] + i / SIZE[0]) % 2 == 1;
    for i in (0..SIZE[0] * SIZE[1]).filter(|&i| odd(i)) {
        s.put(STEADY, i as usize, &[0]);
        s.put(MIRRORED, i as usize, &[5000f32.to_bits(); 3]);
        s.put(THROUGH, i as usize, &[5000f32.to_bits(); 3]);
    }
    s
}

#[test]
fn a_point_left_out_has_the_light_of_the_four_beside_it() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours()) else { return };
    // To the left something near and dark, to the right something far and bright.
    let now = |x: u32, _: u32| if x < 30 { Now { away: 10.0, light: 4.0, ..NOW } } else { Now { away: 40.0, light: 100.0, ..NOW } };
    let s = left_out(now, |_, _| Before { away: 100.0, ..BEFORE });
    let said = s.run(&gpu, &code, 1).0;
    // (Without a light before, a point takes the mean round it; there too nothing may come out of the points left out.)
    for y in 0..SIZE[1] {
        for x in 0..SIZE[0] {
            let (light, want) = (s.says(&said, [x, y]).0, now(x, y).light);
            assert!((light - want).abs() < 0.04 * want, "{x} {y}: {light}, not {want}");
        }
    }
}

#[test]
fn a_point_left_out_keeps_its_light_as_long_as_those_beside_it() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours()) else { return };
    for (steady, frames) in [(15, 8), (3, 3), (0, 1)] {
        let s = left_out(|_, _| Now { steady, ..NOW }, |_, _| BEFORE);
        let said = s.run(&gpu, &code, 1).0;
        for at in [[20, 10], [21, 10], [20, 11], [0, 1], [62, 29], [62, 1], [1, 30]] {
            about(s.says(&said, at), mixed(frames as f32), frames, &format!("steady {steady} at {at:?}"));
        }
        // (In the last column and row the title finds no frame before: this frame's light, without what lay in the points left out.)
        for at in [[63, 30], [63, 0], [0, 31]] {
            about(s.says(&said, at), 9.0, 1, &format!("steady {steady} at the edge {at:?}"));
        }
    }
}

#[test]
fn one_that_mirrors_and_was_left_out_takes_nothing_that_was_never_written() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours()) else { return };
    let mut s = left_out(|_, _| Now { mirrors: true, ..NOW }, |_, _| Before { away: 100.0, ..BEFORE });
    for i in (0..SIZE[0] * SIZE[1]).filter(|i| (i % SIZE[0] + i / SIZE[0]) % 2 == 0) {
        s.put(MIRRORED, i as usize, &[2f32.to_bits(); 3]);
    }
    let said = s.run(&gpu, &code, 1).0;
    let i = |[x, y]: [u32; 2]| (y * SIZE[0] + x) as usize * 4;
    for at in [[20, 10], [21, 10], [20, 11], [0, 1]] {
        let light = f32::from_bits(said[SAYS_MIRRORED][i(at)]);
        assert!((light - 2.0).abs() < 0.02, "{at:?}: {light}");
    }
}

#[test]
fn a_lone_point_before_the_sky_goes_on_without_light() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours()) else { return };
    let mut s = left_out(|_, _| NOW, |_, _| BEFORE);
    for [x, y] in [[20, 10], [22, 10], [21, 9], [21, 11]] {
        s.put(DEPTH, (y * SIZE[0] + x) as usize, &[0]);
    }
    let light = s.says(&s.run(&gpu, &code, 1).0, [21, 10]).0;
    assert!(light.is_finite() && light < 1.01, "{light}");
}

/// What the filling costs, at the size of the picture DLSS makes 2560x1440 of.
#[test]
#[ignore = "a measurement"]
fn what_the_filling_costs() {
    let (Some(gpu), Some(code)) = (Gpu::get(), ours()) else { return };
    let slope = |x: u32, y: u32| 10.0 + (x + y) as f32 * 0.01;
    let mut s = Scene::of([1704, 960], |x, y| Now { away: slope(x, y), ..NOW }, |x, y| Before { away: slope(x, y), ..BEFORE });
    s.run(&gpu, &code, 400);
    for _ in 0..3 {
        let [all, half] = [false, true].map(|halves| {
            s.halves = halves;
            s.run(&gpu, &code, 400).1
        });
        println!("{all:.3} ms with all points, {half:.3} ms with every other one filled");
    }
}

/// Where there are no leaves, all the program writes is what the title's own does, also behind what moved away and at the edges; and what both take
/// of the card.
#[test]
#[ignore = "needs the pack (a player's own)"]
fn all_else_is_as_the_titles_own_program_has_it() {
    use super::super::desc::Stage;
    use super::super::pack::{Pack, tests::real};
    let (Some(gpu), Some(code)) = (Gpu::get(), ours()) else { return };
    let pack = Pack::open(&real()).unwrap();
    let theirs = pack.program(0x34fb_51b8_a031_2e82, Stage::Compute).unwrap();
    let mut seed = 0x1234_5678u32;
    let mut any = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let mut unit = move || (any() >> 8) as f32 / 16_777_216.0;
    let size = [256u32, 128];
    let mut s = Scene::of(size, |x, y| Now { kind: (x / 32 + y / 32) % 3, ..NOW }, |x, y| Before { kind: (x / 32 + y / 32) % 3, ..BEFORE });
    for i in 0..(size[0] * size[1]) as usize {
        let [light, before, mirrored, was, through, once] = [0; 6].map(|_| [0; 3].map(|_| (unit() * 6.0).to_bits()));
        s.put(LIGHT, i, &light);
        s.put(PREV_LIGHT, i, &before);
        s.put(MIRRORED, i, &mirrored);
        s.put(PREV_MIRRORED, i, &was);
        s.put(THROUGH, i, &through);
        s.put(PREV_THROUGH, i, &once);
        s.put(MOTION, i, &[0; 2].map(|_| ((unit() - 0.5) * 0.02).to_bits()));
        let sign = if unit() < 0.5 { -1.0 } else { 1.0 };
        // (Something stood before a part of it.)
        let front = (100..140).contains(&(i as u32 % size[0]));
        s.put(PREV_DEPTH, i, &[(sign * (if front { 5.0 } else { 10.0 } + unit() * 0.2)).to_bits()]);
        s.put(STEADY, i, &[(unit() * 128.0) as u32]);
        s.put(FLAGS, i, &[0, (unit() * 16.0) as u32]);
        let [kind, frames] = [s.read[KIND][i * 2 + 1], (unit() * 15.0) as u32 + 1];
        s.put(PREV_META, i, &[kind << 6 | frames | ((unit() * 4.0) as u32) << 4]);
        s.put(PREV_HALF, i, &[(unit() * 65536.0) as u32]);
        s.put(HALF, i, &[(unit() * 65536.0) as u32]);
    }
    let [a, b] = [&*theirs.code, &*code].map(|c| s.run(&gpu, c, 1).0);
    for (n, &f) in WRITTEN.iter().enumerate() {
        let (mut off, mut all) = (0, 0);
        for i in 0..(size[0] * size[1]) as usize {
            let k = words(f);
            let [a, b] = [&a, &b].map(|s| &s[n][i * k..][..k]);
            all += 1;
            off += u32::from(match f {
                WORD | WORDS => a != b,
                _ => a.iter().zip(b).any(|(a, b)| (f32::from_bits(*a) - f32::from_bits(*b)).abs() > 0.002 * f32::from_bits(*a).abs().max(0.05)),
            });
        }
        println!("written {n}: {off} of {all} points differ");
        assert!(off * 200 < all, "written {n}: {off} of {all}");
    }
    // The time at 2560x1440: all fits, a fifth of the picture is leaves without a light of their own, and none has one.
    for (share, what) in [(0, "all fits"), (5, "a fifth has none, and finds some"), (1, "there is none")] {
        let gone = |x: u32, y: u32| share == 1 || share == 5 && (x / 3 * 7 + y / 3 * 13) % 5 == 0;
        let s = Scene::of([2560, 1440], |_, _| Now { kind: LEAVES, ..NOW }, |x, y| Before { kind: LEAVES, away: if gone(x, y) { 30.0 } else { 10.0 }, ..BEFORE });
        s.run(&gpu, &code, 400);
        let [a, b] = [&*theirs.code, &*code].map(|c| s.run(&gpu, c, 400).1);
        println!("{what}: {a:.3} ms before, {b:.3} ms now");
    }
}
