//! The closer culling of mesh groups with its reads of the depth pyramid asked for together (`shaders/nvidia/hidden_groups.hlsli`, `SeenTogether`), held
//! against the way it has read so far: the same functions of the same source, on a made-up pyramid, for made-up groups.
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::super::pipelines::tests::compiled;
use super::super::testgpu::{Gpu, committed};
use super::tiles::launch;

/// The picture, and the pyramid that goes with it: half as large, down to a power of two.
const SIZE: [f32; 2] = [1704.0, 960.0];
const FULL: [usize; 2] = [512, 256];
const LEVELS: usize = 10;
const GROUPS: usize = 1 << 15;
/// The nearest plane; the depth of what is `z` away is this by `z`. And how wide and high the camera sees.
const NEAR: f32 = 0.1;
const SEES: [f32; 2] = [1.0, 1.775];

struct Dice(u32);

impl Dice {
    /// From 0 to 1.
    fn roll(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / (1 << 24) as f32
    }
    fn between(&mut self, least: f32, most: f32) -> f32 {
        least + (most - least) * self.roll()
    }
}

/// Far things everywhere, and near ones in front of them: houses, poles and small stuff. Each coarser place has the farthest of its four.
fn pyramid(dice: &mut Dice) -> Vec<Vec<f32>> {
    let mut finest: Vec<f32> = (0..FULL[0] * FULL[1]).map(|_| NEAR / dice.between(150.0, 400.0)).collect();
    for n in 0..160 {
        let (wide, high) = if n % 4 == 0 { (160.0, 120.0) } else { (40.0, 30.0) };
        let [x, y] = [dice.roll() * FULL[0] as f32, dice.roll() * FULL[1] as f32];
        let [w, h] = [1.0 + dice.roll() * wide, 1.0 + dice.roll() * high];
        let depth = NEAR / dice.between(3.0, 90.0);
        for j in y as usize..((y + h) as usize).min(FULL[1]) {
            for i in x as usize..((x + w) as usize).min(FULL[0]) {
                finest[j * FULL[0] + i] = finest[j * FULL[0] + i].max(depth);
            }
        }
    }
    let mut all = vec![finest];
    for level in 1..LEVELS {
        let [wide, high] = FULL.map(|n| (n >> level).max(1));
        let [before, rows] = FULL.map(|n| (n >> (level - 1)).max(1));
        let of = &all[level - 1];
        let least = |i: usize, j: usize| {
            let at = |a: usize, b: usize| of[(2 * j + b).min(rows - 1) * before + (2 * i + a).min(before - 1)];
            at(0, 0).min(at(1, 0)).min(at(0, 1)).min(at(1, 1))
        };
        all.push((0..wide * high).map(|n| least(n % wide, n / wide)).collect());
    }
    all
}

fn bytes(floats: &[f32]) -> Vec<u8> {
    floats.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// The pyramid as a texture with all its levels.
fn texture(gpu: &Gpu, levels: &[Vec<f32>]) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: FULL[0] as u64,
        Height: FULL[1] as u32,
        DepthOrArraySize: 1,
        MipLevels: LEVELS as u16,
        Format: DXGI_FORMAT_R32_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    let at_home = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    let mut places = [D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); LEVELS];
    let mut whole = 0;
    // SAFETY: a plain creation and a plain question, with room for the answers.
    unsafe {
        gpu.device.CreateCommittedResource(&at_home, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made).unwrap();
        gpu.device.GetCopyableFootprints(&desc, 0, LEVELS as u32, 0, Some(places.as_mut_ptr()), None, None, Some(&mut whole));
    }
    let made = made.unwrap();
    let mut rows = vec![0u8; whole as usize];
    for (level, place) in levels.iter().zip(&places) {
        let wide = place.Footprint.Width as usize;
        for (n, row) in level.chunks(wide).enumerate() {
            let at = place.Offset as usize + n * place.Footprint.RowPitch as usize;
            rows[at..at + 4 * wide].copy_from_slice(&bytes(row));
        }
    }
    let from = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, whole, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&from, 0, &rows);
    gpu.run(|list| {
        for (n, place) in places.iter().enumerate() {
            // SAFETY: borrowed pointers nobody releases; both live until the list has run.
            unsafe {
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&made),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: n as u32 },
                };
                let of = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&from),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *place },
                };
                list.CopyTextureRegion(&to, 0, 0, 0, &of, None);
            }
        }
    });
    made
}

/// The program of the test around the source's own functions: for each group a bit for each way it is asked, closer or as the title asks alone.
fn program() -> Option<Vec<u8>> {
    const SOURCE: &str = include_str!("../../../../../shaders/nvidia/hidden_groups.hlsli");
    const LAYOUT: &str = include_str!("../../../../../shaders/nvidia/view_heap_layout.hlsli");
    const NAMED: &str = "#include \"view_heap_layout.hlsli\"";
    assert_eq!(SOURCE.matches(NAMED).count(), 1);
    let source = SOURCE.replace(NAMED, LAYOUT);
    compiled(
        "cs_6_6",
        &format!(
            "#define BATCH 0
            #define XIAOHU_READS_TOGETHER
            #define XIAOHU_TEST_OF_READS
            {source}
            Texture2D<float4> made : register(t0, space2);
            ByteAddressBuffer groups : register(t1, space2);
            RWByteAddressBuffer answers : register(u0, space2);
            cbuffer Camera : register(b128, space1) {{ float4 rows[4]; float4 size; }};
            [numthreads(64, 1, 1)]
            void main(uint3 id : SV_DispatchThreadID)
            {{
                Cull k = (Cull)0;
                k.clip = rows;
                k.size = size.xy;
                const float4 g = asfloat(groups.Load4(16 * id.x));
                const bool cube = CubeSeen(k, made, g.xyz, g.w), both = cube && SphereSeen(k, made, g.xyz, g.w);
                const bool now = SeenTogether(k, made, g.xyz, g.w, false), closer = SeenTogether(k, made, g.xyz, g.w, true);
                const bool tiny = TooSmall(k, g.xyz, g.w, 0.5);
                Cull bad_k = k;
                bad_k.size = float2(256.0, 256.0);
                bool bad_view = TooSmall(bad_k, g.xyz, g.w, 0.5);
                bad_k.size = float2(512.0, 512.0);
                bad_view = bad_view || TooSmall(bad_k, g.xyz, g.w, 0.5);
                bad_k.size = float2(1024.0, 1024.0);
                bad_view = bad_view || TooSmall(bad_k, g.xyz, g.w, 0.5);
                Cull ortho_k = k;
                ortho_k.clip[3] = float4(0.0, 0.0, 0.0, 1.0);
                bad_view = bad_view || TooSmall(ortho_k, g.xyz, g.w, 0.5);
                Cull tall_k = k;
                tall_k.clip[1] *= 4.0;
                const bool thin_culled = TooSmall(tall_k, g.xyz, g.w, 0.5);
                answers.Store(4 * id.x, (cube ? 1 : 0) | (both ? 2 : 0) | (now ? 4 : 0) | (closer ? 8 : 0) | (tiny ? 16 : 0) | (bad_view ? 32 : 0) | (thin_culled ? 64 : 0));
            }}"
        ),
    )
}

/// Deterministic probes at the end of [`groups`]: exact pixel extent around 0.5 px at `(0, 0, 100)` (`1704 * r / 100`), plus near-plane touch.
const PROBES: [[f32; 4]; 5] = [
    [0.0, 0.0, 100.0, 0.025], // 0.426 px (< 0.5 -> culled; 4x tall -> 1.704 px -> kept)
    [0.0, 0.0, 100.0, 0.028], // 0.477 px (< 0.5 -> culled; 4x tall -> 1.909 px -> kept)
    [0.0, 0.0, 100.0, 0.031], // 0.528 px (>= 0.5 -> kept)
    [0.0, 0.0, 100.0, 0.050], // 0.852 px (>= 0.5 -> kept)
    [0.0, 0.0, 0.12, 0.025],  // touches near plane (0.12 - 0.025 < NEAR -> kept)
];

/// Groups of all sizes and distances, many half out of the picture, some round the eye or behind it, and some that are none.
fn groups(dice: &mut Dice) -> Vec<[f32; 4]> {
    let mut all: Vec<[f32; 4]> = (0..GROUPS)
        .map(|n| {
            let z = match n % 8 {
                0 => dice.between(-5.0, 3.0),
                1..=4 => dice.between(2.0, 60.0),
                _ => dice.between(20.0, 300.0),
            };
            let side = z.abs().max(1.0) * 1.2;
            let r = [0.02, 0.3, 1.5, 8.0, 40.0][n % 5] * dice.between(0.3, 1.0);
            match n % 1024 {
                1 => [f32::NAN, 0.0, z, r],
                2 => [0.0, 0.0, z, f32::NAN],
                3 => [0.0, 0.0, z, 0.0],
                4 => [0.0, 0.0, z, -1.0],
                5 => [f32::INFINITY, 0.0, z, r],
                _ => [dice.between(-side, side), dice.between(-side, side) * 0.6, z, r],
            }
        })
        .collect();
    let start = GROUPS - PROBES.len();
    all[start..].copy_from_slice(&PROBES);
    all
}

/// Whether a point of the group lies in front of what the picture shows there. Reckoned here, from the finest level alone: nothing of the source's is used.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn is_in_sight(group: [f32; 4], finest: &[f32], dice: &mut Dice) -> bool {
    let [x, y, z, r] = group;
    (0..48).any(|_| {
        let out = [(); 3].map(|()| dice.between(-1.0, 1.0));
        let long = out.iter().map(|n| n * n).sum::<f32>().sqrt().max(1e-3);
        let [px, py, pz] = [x + out[0] / long * r, y + out[1] / long * r, z + out[2] / long * r];
        if !(pz > NEAR) {
            return false;
        }
        let [u, v] = [0.5 + 0.5 * SEES[0] * px / pz, 0.5 - 0.5 * SEES[1] * py / pz];
        if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
            return false;
        }
        NEAR / pz > finest[(v * FULL[1] as f32) as usize * FULL[0] + (u * FULL[0] as f32) as usize] * 1.0001
    })
}

#[test]
fn reads_that_are_asked_for_together_give_the_same_answer() {
    let (Some(gpu), Some(code)) = (Gpu::get(), program()) else { return };
    let mut sums = [0usize; 4];
    for seed in [0x2545_f491, 0x9e37_79b9, 0x1234_5677] {
        let mut dice = Dice(seed);
        let levels = pyramid(&mut dice);
        let groups = groups(&mut dice);
        let made = texture(&gpu, &levels);
        let buffer = |bytes: &[u8]| {
            let b = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            gpu.write_buffer(&b, 0, bytes);
            b
        };
        let list = buffer(&bytes(&groups.concat()));
        let answers = buffer(&vec![0xff; 4 * GROUPS]);
        // x, y, depth and w of what lies at (x, y, z): the eye at nought, looking along z.
        let mut camera = vec![0.0f32; 64];
        (camera[0], camera[5], camera[11], camera[14], camera[16], camera[17]) = (SEES[0], SEES[1], NEAR, 1.0, SIZE[0], SIZE[1]);
        let root = buffer(&bytes(&camera));
        // SAFETY: a list that is being recorded.
        launch(&gpu, &code, [0; 8], &root, [&[&made, &list], &[&answers]], |l| unsafe { l.Dispatch((GROUPS / 64) as u32, 1, 1) });
        let said = gpu.read_buffer(&answers, 0, 4 * GROUPS as u64);
        let mut tiny_count = 0usize;
        let probe_start = GROUPS - PROBES.len();
        for (idx, (group, said)) in groups.iter().zip(said.as_chunks::<4>().0).enumerate() {
            let said = u32::from_le_bytes(*said);
            let [cube, both, now, closer, tiny, bad_view, thin_culled] = [1, 2, 4, 8, 16, 32, 64].map(|bit| said & bit != 0);
            assert!(said < 128 && cube == now, "the title's test alone: {group:?}, {said:#x}");
            assert!(both == closer, "with the closer one: {group:?}, {said:#x}");
            // And what is left out is hidden.
            assert!(closer || !is_in_sight(*group, &levels[0], &mut dice), "in sight and left out: {group:?}");
            assert!(!bad_view, "small, square or ortho view culled: {group:?}");
            let bad = !group.iter().all(|v| v.is_finite()) || group[3] <= 0.0 || group[2] <= NEAR + group[3];
            assert!(!bad || !tiny, "invalid or near group culled: {group:?}");
            if idx >= probe_start {
                match idx - probe_start {
                    0 | 1 => assert!(tiny && !thin_culled, "sub-0.5px probe not culled or tall-axis probe culled: {group:?}, {said:#x}"),
                    2..=4 => assert!(!tiny, "above-0.5px or near-plane probe culled: {group:?}, {said:#x}"),
                    _ => unreachable!(),
                }
            }
            tiny_count += usize::from(tiny);
            sums[if !cube { 0 } else if !both { 1 } else { 2 }] += 1;
            sums[3] += usize::from(is_in_sight(*group, &levels[0], &mut dice));
        }
        assert!(tiny_count > 0, "no tiny groups culled");
    }
    println!("hidden by the title's test {}, by the closer one {}, kept {}, of which in sight for sure {}", sums[0], sums[1], sums[2], sums[3]);
    // (A test in which nothing is hidden, or all is, shows nothing.)
    assert!(sums.iter().all(|n| *n > GROUPS / 100), "{sums:?}");
}
