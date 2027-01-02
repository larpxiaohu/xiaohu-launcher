use super::super::generate::Copies;
use super::super::testgpu::{Gpu, committed};
use super::*;

const SAID: Said = Said {
    render: [128, 64],
    vectors_size: [128, 64],
    vectors_scale: [1.0; 2],
    jitter: [0.0; 2],
    reset: false,
    planes: [900.0, 0.2],
    fov: 1.0,
    inverted: true,
    vectors_jittered: false,
};

#[test]
fn six_passes_do_the_work_of_the_sixteen() {
    let all: Vec<_> = turns(false).collect();
    assert_eq!((all.len(), &all[..3], all[15]), (16, &[(CLEAR, 0), (KEYS, 0), (SCATTER, 0)][..], (RESOLVE, 0)));
    assert_eq!(all[3..9], [0, 1, 2, 3, 4, 5].map(|l| (DOWN, l)));
    assert_eq!(all[9..15], [5, 4, 3, 2, 1, 0].map(|l| (UP, l)));
    let few: Vec<_> = turns(true).collect();
    assert_eq!(few, [(CLEAR, 0), (KEYS, 0), (SCATTER, 0), (DOWN3, 0), (DOWN3, 3), (RESOLVE_FILL, 0)]);
    // A thread of the pass for three levels writes the 4x4, 2x2 and 1 cells over its place: together all that the others write.
    for size in [[1120, 624], [1083, 601], [1, 1], [65, 9]] {
        for (pass, l) in turns(true).filter(|&(pass, _)| pass == DOWN3) {
            let over = threads(pass, l, size, [0; 2]);
            for step in 1..=DOWN_STEP {
                let cells = level(size, l + step);
                assert_eq!(cells, threads(DOWN, l + step - 1, size, [0; 2]));
                assert_eq!(cells.map(|n| ((n - 1) >> (DOWN_STEP - step)) + 1), over, "{size:?}, level {}", l + step);
            }
        }
    }
}

#[test]
fn what_the_program_is_told_lies_where_it_reads() {
    use std::mem::offset_of;
    assert_eq!([offset_of!(Constants, t), offset_of!(Constants, planes), offset_of!(Constants, tail)], [40, 52, 60]);
    // (Two numbers together never lie across the end of four.)
    assert_eq!([offset_of!(Constants, jitter), offset_of!(Constants, jitter_a), offset_of!(Constants, white)], [64, 72, 80]);
}

#[test]
fn numbers_of_a_frame_that_say_nothing_are_not_taken() {
    let with = |jitter, vectors_size| super::jitter(&Said { jitter, vectors_size, ..SAID });
    assert_eq!(with([0.25, -0.4], SAID.render), [0.25, -0.4]);
    assert_eq!([with([0.25, -0.4], [256, 128]), with([f32::NAN, 0.0], SAID.render), with([3.0, 0.0], SAID.render)], [[0.0; 2]; 3]);
    assert_eq!(super::scale(&Said { vectors_scale: [0.0, -2.0], ..SAID }), [1.0, -2.0]);
    assert_eq!(of_marks(marks(&Said { vectors_size: [3440, 1440], ..SAID })), [3440, 1440]);
    assert_eq!((rules(""), rules("nogap, mvflip,nofringe,what")), (0, 8 | 256 | 0x8000_0000));
}

#[test]
fn a_mend_is_there_when_it_is_asked_for() {
    assert_eq!(["", "0", "off", "what"].map(mends), [0; 4]);
    assert_eq!((mends(" 1 "), mends("On"), mends("band, dark")), (0xf800, 0xf800, 2048 | 32768));
    assert_eq!((mends("arm"), mends("1, arm")), (ARM, 0xf800 | ARM));
    assert_eq!((mends("light"), mends("band,dark,light"), mends("1, arm, light")), (LIGHT, 2048 | 32768 | LIGHT, 0xf800 | ARM | LIGHT));
    assert_eq!([0, 0x2f800, ARM].map(|of| numbers([3, 2], of)), [8, 8, 14]);
    // Bits of its own: 512 is the picture without its interface.
    let others = DEPTH_INVERTED | LINEAR | SHOW_B | 512 | rules("nogap,noedge,noshade,nocore,noboth,mvflip,nofringe");
    assert_eq!(mends("1,arm,light") & others, 0);
    assert_eq!(NO_LVL0_CLEAR & (others | mends("1,arm,light")), 0);
}

/// What a scene shows at a place: no two places a few pixels apart are alike.
fn scene(x: f32, y: f32) -> [f32; 3] {
    let turn = std::f32::consts::TAU;
    [128.0 + 100.0 * (turn * x / 40.0).sin(), 128.0 + 100.0 * (turn * x / 40.0).cos(), 128.0 + 80.0 * (turn * y / 32.0).sin()]
}

/// The scene moved to the right by so much.
fn moved(size: [u32; 2], by: f32) -> Vec<u32> {
    let texel = |x: u32, y: u32| scene(x as f32 + 0.5 - by, y as f32 + 0.5).iter().enumerate().fold(0xff00_0000, |t, (i, c)| t | (c.round() as u32) << (8 * i));
    (0..size[1]).flat_map(|y| (0..size[0]).map(move |x| texel(x, y))).collect()
}

fn fill(gpu: &Gpu, texture: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2], all: &[u32]) {
    let bytes: Vec<u8> = all.iter().flat_map(|v| v.to_le_bytes()).collect();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&buffer, 0, &bytes);
    // SAFETY: an open list; a texture that is there, at home before and behind it.
    gpu.run(|list| unsafe {
        generate::turn(list, &[texture], Lie::Home, Lie::CopiedInto);
        Gpu::records_rows(list, texture, &buffer, format, size, size[0] * 4, true);
        generate::turn(list, &[texture], Lie::CopiedInto, Lie::Home);
    });
}

fn words(gpu: &Gpu, texture: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2]) -> Vec<u32> {
    let bytes = u64::from(size[0] * size[1] * 4);
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE);
    gpu.copy_rows(texture, &buffer, format, size, size[0] * 4, false);
    gpu.read_buffer(&buffer, 0, bytes).chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

/// By how much the worst texel is off, away from the edges.
fn off(size: [u32; 2], is: &[u32], want: &[u32]) -> u32 {
    let inner = |i: usize| (24..size[0] - 24).contains(&(i as u32 % size[0])) && (8..size[1] - 8).contains(&(i as u32 / size[0]));
    let apart = |a: u32, b: u32| (0..3).map(|c| (a >> (8 * c) & 255).abs_diff(b >> (8 * c) & 255)).max().unwrap_or(0);
    is.iter().zip(want).enumerate().filter(|&(i, _)| inner(i)).map(|(_, (&a, &b))| apart(a, b)).max().unwrap_or(0)
}

/// A scene that goes eight pixels to the right in a frame: the pictures between show it on its way, in either form and with 16 passes or 6, for movements
/// of the drawn size and of the output's. With nothing before it a frame is shown as it is.
#[test]
fn pictures_between_two_show_the_scene_on_its_way() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [256, 128];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
    const MOVES_AS: DXGI_FORMAT = DXGI_FORMAT_R16G16_FLOAT;
    let texture = |size, format, flags| generate::texture(&gpu.device, &generate::plain(size, format, flags)).unwrap();
    let depth = texture(SAID.render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    fill(&gpu, &depth, DXGI_FORMAT_R32_FLOAT, SAID.render, &[0.1f32.to_bits(); 128 * 64]);
    let pictures = [0.0, 8.0].map(|by| {
        let t = texture(SIZE, FORMAT, D3D12_RESOURCE_FLAG_NONE);
        fill(&gpu, &t, FORMAT, SIZE, &moved(SIZE, by));
        t
    });
    // From this frame back to the one before: 4 of the drawn pixels, or 8 of the output's (as halves).
    for (vectors_size, back) in [(SAID.render, 0xC400u32), (SIZE, 0xC800)] {
        let vectors = texture(vectors_size, MOVES_AS, D3D12_RESOURCE_FLAG_NONE);
        fill(&gpu, &vectors, MOVES_AS, vectors_size, &vec![back; (vectors_size[0] * vectors_size[1]) as usize]);
        let said = Said { vectors_size, ..SAID };
        let inputs = Inputs { copies: Arc::new(Copies::for_tests(depth.clone(), vectors)), said, view: None, consumed: Default::default() };
        // (The last with all that is mended: here it changes nothing.)
        let old = [(false, false, "0"), (false, true, "0"), (true, false, "0"), (true, true, "0")];
        for (fine, fewer, mended) in old.into_iter().chain([(false, false, "1"), (true, true, "1"), (true, false, "1,arm"), (false, false, "1,light"), (true, true, "1,arm,light")]) {
            let programs = Programs::with(&gpu.device, fine, fewer, mends(mended)).unwrap();
            let programs = Arc::new(programs);
            let of = For { size: SIZE, format: FORMAT, render: said.render };
            for each in [1u32, 3] {
                let into: Vec<_> = (0..each).map(|_| texture(SIZE, FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)).collect();
                let context = Context::with(programs.clone(), of, marks(&said)).unwrap();
                let record = |picture: &ID3D12Resource, reset| {
                    // SAFETY: a list that has run before anything goes.
                    gpu.run(|list| unsafe { context.record(list, &Work { picture, into: &into, inputs: &inputs, reset }) }.unwrap());
                };
                let what = format!("movements {vectors_size:?}, fine {fine}, fewer {fewer}, mended {mended}, {each} to a frame");
                // Nothing before it, and nobody said so.
                record(&pictures[1], false);
                into.iter().for_each(|t| assert_eq!(off(SIZE, &words(&gpu, t, FORMAT, SIZE), &moved(SIZE, 8.0)), 0, "{what}"));
                // One that begins anew is only kept.
                record(&pictures[0], true);
                into.iter().for_each(|t| assert_eq!(off(SIZE, &words(&gpu, t, FORMAT, SIZE), &moved(SIZE, 8.0)), 0, "{what}"));
                record(&pictures[1], false);
                for (k, t) in into.iter().enumerate() {
                    let by = 8.0 * (k + 1) as f32 / (each + 1) as f32;
                    let worst = off(SIZE, &words(&gpu, t, FORMAT, SIZE), &moved(SIZE, by));
                    assert!(worst <= 3, "{what}: picture {k} is off by {worst}");
                }
            }
        }
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// Light that stays on the screen while the ground goes down under it fast, as behind a car: a slow ramp from top to bottom, the same in both frames.
/// Beside the line where the newer frame ends a strip some pixels high was moved with the ground, between two parts that were not.
#[test]
fn no_strip_lies_across_the_road_where_the_newer_frame_ends() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [256, 512];
    const RENDER: [u32; 2] = [128, 256];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
    const TEXELS: usize = 128 * 256;
    let texture = |size, format, flags| generate::texture(&gpu.device, &generate::plain(size, format, flags)).unwrap();
    let light: Vec<u32> = (0..SIZE[1]).flat_map(|y| [0xff00_0000 | (96 + y / 16) * 0x01_0101; SIZE[0] as usize]).collect();
    let picture = texture(SIZE, FORMAT, D3D12_RESOURCE_FLAG_NONE);
    fill(&gpu, &picture, FORMAT, SIZE, &light);
    let depth = texture(RENDER, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    fill(&gpu, &depth, DXGI_FORMAT_R32_FLOAT, RENDER, &[0.1f32.to_bits(); TEXELS]);
    // 64 drawn pixels down in a frame, so 64 up to where it was (as a half, the second of the two numbers).
    let vectors = texture(RENDER, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    fill(&gpu, &vectors, DXGI_FORMAT_R16G16_FLOAT, RENDER, &[0xD400_0000; TEXELS]);
    let said = Said { render: RENDER, vectors_size: RENDER, ..SAID };
    let inputs = Inputs { copies: Arc::new(Copies::for_tests(depth, vectors)), said, view: None, consumed: Default::default() };
    let of = For { size: SIZE, format: FORMAT, render: RENDER };
    // By how much the worst pixel of the lower half's middle is off.
    let worst = |mended: &str, each: u32| {
        let programs = Programs::with(&gpu.device, true, false, mends(mended)).unwrap();
        let into: Vec<_> = (0..each).map(|_| texture(SIZE, FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)).collect();
        let context = Context::with(Arc::new(programs), of, marks(&said)).unwrap();
        for reset in [true, false] {
            // SAFETY: a list that has run before anything goes.
            gpu.run(|list| unsafe { context.record(list, &Work { picture: &picture, into: &into, inputs: &inputs, reset }) }.unwrap());
        }
        let off = |t: &ID3D12Resource| {
            let is = words(&gpu, t, FORMAT, SIZE);
            let middle = |i: &usize| (100..156).contains(&(i % SIZE[0] as usize)) && (256..504).contains(&(i / SIZE[0] as usize));
            (0..is.len()).filter(middle).map(|i| (is[i] & 255).abs_diff(light[i] & 255)).max().unwrap_or(0)
        };
        into.iter().map(off).max().unwrap_or(0)
    };
    // (So that what is asked below says something.)
    assert!(worst("0", 1) >= 3, "there is no strip without the mend: {}", worst("0", 1));
    for each in [1, 2, 3] {
        for mended in ["band", "1", "1,arm", "1,light"] {
            let off = worst(mended, each);
            assert!(off <= 2, "{each} to a frame, mends {mended}: off by {off}");
        }
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A car that stands on the screen in its own shadow, and patchy road that goes down under both fast. Of the road below the car the older frame shows
/// nothing (the car was before it), and the newer one has it further down, out of the shadow: lit road stood in the shadow.
#[test]
fn a_shadow_behind_a_car_stays_whole() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [512, 768];
    const RENDER: [u32; 2] = [256, 384];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
    const MOVES_AS: DXGI_FORMAT = DXGI_FORMAT_R16G16_FLOAT;
    // By a frame the road goes this far down, in pixels of the output.
    const FAR: u32 = 128;
    let car = |x: u32, y: u32| (160..352).contains(&x) && (160..320).contains(&y);
    let shadow = |x: u32, y: u32| (140..372).contains(&x) && (160..400).contains(&y);
    let light = |x: u32, y: u32| if shadow(x, y) { 40 } else { 120 };
    let road = |x: u32, y: u32, gone: u32| {
        let grain = ((x / 16).wrapping_mul(0x9E37_79B1) ^ ((y + 4096 - gone) / 16).wrapping_mul(0x85EB_CA77)).wrapping_mul(0xC2B2_AE3D) >> 28;
        light(x, y) * (16 + grain) / 31
    };
    let places = |size: [u32; 2]| (0..size[1]).flat_map(move |y| (0..size[0]).map(move |x| (x, y)));
    let texture = |size, format, flags| generate::texture(&gpu.device, &generate::plain(size, format, flags)).unwrap();
    let pictures = [0, FAR].map(|gone| {
        let shown: Vec<u32> = places(SIZE).map(|(x, y)| 0xff00_0000 | if car(x, y) { 0xb0_4020 } else { road(x, y, gone) * 0x01_0101 }).collect();
        let picture = texture(SIZE, FORMAT, D3D12_RESOURCE_FLAG_NONE);
        fill(&gpu, &picture, FORMAT, SIZE, &shown);
        picture
    });
    let depth = texture(RENDER, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let near: Vec<u32> = places(RENDER).map(|(x, y)| if car(2 * x, 2 * y) { 0.08f32 } else { 0.05 }.to_bits()).collect();
    fill(&gpu, &depth, DXGI_FORMAT_R32_FLOAT, RENDER, &near);
    // 64 drawn pixels up to where it was (as a half, the second of the two numbers).
    let vectors = texture(RENDER, MOVES_AS, D3D12_RESOURCE_FLAG_NONE);
    let back: Vec<u32> = places(RENDER).map(|(x, y)| if car(2 * x, 2 * y) { 0 } else { 0xD400_0000 }).collect();
    fill(&gpu, &vectors, MOVES_AS, RENDER, &back);
    let said = Said { render: RENDER, vectors_size: RENDER, ..SAID };
    let inputs = Inputs { copies: Arc::new(Copies::for_tests(depth, vectors)), said, view: None, consumed: Default::default() };
    // How bright the brightest piece of 8x8 pixels in the shadow below the car is.
    let brightest = |mended: &str, fewer: bool| {
        let programs = Programs::with(&gpu.device, true, fewer, mends(mended)).unwrap();
        let into = [texture(SIZE, FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)];
        let context = Context::with(Arc::new(programs), For { size: SIZE, format: FORMAT, render: RENDER }, marks(&said)).unwrap();
        for (picture, reset) in [(&pictures[0], true), (&pictures[1], false)] {
            // SAFETY: a list that has run before anything goes.
            gpu.run(|list| unsafe { context.record(list, &Work { picture, into: &into, inputs: &inputs, reset }) }.unwrap());
        }
        let is = words(&gpu, &into[0], FORMAT, SIZE);
        let piece = |x: u32, y: u32| places([8, 8]).map(|(i, j)| is[((y + j) * SIZE[0] + x + i) as usize] & 255).sum::<u32>() / 64;
        (328..384).step_by(8).flat_map(|y| (176..336).step_by(8).map(move |x| (x, y))).map(|(x, y)| piece(x, y)).max().unwrap_or(0)
    };
    // (So that what is asked below says something.)
    let torn = brightest("band,chance,smear,tried,dark", false);
    assert!(torn >= 70, "the shadow is whole without the mend: {torn}");
    for (mended, fewer) in [("light", false), ("1,light", false), ("1,light", true), ("1,arm,light", false)] {
        let is = brightest(mended, fewer);
        assert!(is <= 45, "mends {mended}, fewer {fewer}: road of {is} in a shadow of 40");
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A forearm that goes behind a body: the newer frame has the ground at one part of its place and the body at the other, and it was cut between them.
/// Below it a leg that goes twice as fast as in the frame before, which the newer frame still has, and a thin post that it lost: nothing of these is
/// carried on.
#[test]
fn a_limb_hidden_in_the_newer_frame_stays_whole() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [256, 128];
    const RENDER: [u32; 2] = [128, 64];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
    const MOVES_AS: DXGI_FORMAT = DXGI_FORMAT_R16G16_FLOAT;
    const ROAD: u32 = 0xffc8_c8c8;
    const BODY: u32 = 0xff28_2828;
    const LIMB: u32 = 0xff28_64b4;
    const LEG: u32 = 0xffb4_5032;
    /// Left and right, top and bottom in drawn pixels, the color, the depth, and the movement to where it was (across, as a half).
    type Thing = (std::ops::Range<u32>, std::ops::Range<u32>, u32, f32, u32);
    let texture = |size, format| generate::texture(&gpu.device, &generate::plain(size, format, D3D12_RESOURCE_FLAG_NONE)).unwrap();
    let frame = |things: &[Thing]| {
        // (The last that has the texel.)
        let at = |x: u32, y: u32| things.iter().rev().find(|(across, down, ..)| across.contains(&x) && down.contains(&y));
        let places = |size: [u32; 2]| (0..size[1]).flat_map(move |y| (0..size[0]).map(move |x| (x, y)));
        let drawn = |of: &dyn Fn(Option<&Thing>) -> u32| -> Vec<u32> { places(RENDER).map(|(x, y)| of(at(x, y))).collect() };
        let shown: Vec<u32> = places(SIZE).map(|(x, y)| at(x / 2, y / 2).map_or(ROAD, |t| t.2)).collect();
        let [picture, depth, vectors] = [(SIZE, FORMAT), (RENDER, DXGI_FORMAT_R32_FLOAT), (RENDER, MOVES_AS)].map(|(size, format)| texture(size, format));
        fill(&gpu, &picture, FORMAT, SIZE, &shown);
        fill(&gpu, &depth, DXGI_FORMAT_R32_FLOAT, RENDER, &drawn(&|t| t.map_or(0.02f32, |t| t.3).to_bits()));
        fill(&gpu, &vectors, MOVES_AS, RENDER, &drawn(&|t| t.map_or(0, |t| t.4)));
        let said = Said { render: RENDER, vectors_size: RENDER, ..SAID };
        (picture, Inputs { copies: Arc::new(Copies::for_tests(depth, vectors)), said, view: None, consumed: Default::default() })
    };
    // The forearm was 12 to the left before (0xCA00), the body 30 to the right (0x4F80), the leg 10 (0x4900) and then 20 (0x4D00).
    let post = (90..91, 36..56, LEG, 0.08, 0);
    let before = frame(&[(28..52, 8..28, LIMB, 0.075, 0xCA00), (68..110, 8..28, BODY, 0.08, 0x4F80), (50..62, 36..56, LEG, 0.08, 0x4900), post]);
    let after = frame(&[(38..80, 8..28, BODY, 0.08, 0x4F80), (30..42, 36..56, LEG, 0.08, 0x4D00)]);
    // The first of two pictures between, a line of it.
    let line = |mended: &str, fewer: bool, y: u32| {
        let programs = Programs::with(&gpu.device, true, fewer, mends(mended)).unwrap();
        let written = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let into = [(); 2].map(|()| generate::texture(&gpu.device, &generate::plain(SIZE, FORMAT, written)).unwrap());
        let of = For { size: SIZE, format: FORMAT, render: RENDER };
        let context = Context::with(Arc::new(programs), of, marks(&before.1.said)).unwrap();
        for ((picture, inputs), reset) in [(&before, true), (&after, false)] {
            // SAFETY: a list that has run before anything goes.
            gpu.run(|list| unsafe { context.record(list, &Work { picture, into: &into, inputs, reset }) }.unwrap());
        }
        words(&gpu, &into[0], FORMAT, SIZE)[(y * SIZE[0]) as usize..][..SIZE[0] as usize].to_vec()
    };
    let is = |a: u32, b: u32| (0..3).all(|c| (a >> (8 * c) & 255).abs_diff(b >> (8 * c) & 255) <= 6);
    assert!(is(line("1", false, 36)[70], ROAD), "it is not cut without the mend");
    for (mended, fewer) in [("arm", false), ("arm", true), ("1,arm", false)] {
        let arm = line(mended, fewer, 36);
        // A third of its way on it is at 64 to 112, the body at 116 to 200, which lies before it.
        for x in (68..74).chain([80, 92, 104]) {
            assert!(is(arm[x], LIMB), "{mended}, fewer {fewer}: the arm is cut at {x}: {:#x}", arm[x]);
        }
        assert!(is(arm[130], BODY), "{mended}, fewer {fewer}: the arm is before the body");
        let below = line(mended, fewer, 92);
        for x in (114..120).chain(176..188) {
            assert!(is(below[x], ROAD), "{mended}, fewer {fewer}: something of the leg or the post is at {x}: {:#x}", below[x]);
        }
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// The other form of a set is made in the same list and into the same textures: what is shown afterwards is still the one that was asked for.
#[test]
fn a_set_in_both_forms_leaves_the_picture_that_is_shown() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [256, 128];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
    let texture = |size, format, flags| generate::texture(&gpu.device, &generate::plain(size, format, flags)).unwrap();
    let depth = texture(SAID.render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    fill(&gpu, &depth, DXGI_FORMAT_R32_FLOAT, SAID.render, &[0.1f32.to_bits(); 128 * 64]);
    let vectors = texture(SAID.render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    fill(&gpu, &vectors, DXGI_FORMAT_R16G16_FLOAT, SAID.render, &[0xC400; 128 * 64]);
    let inputs = Inputs { copies: Arc::new(Copies::for_tests(depth, vectors)), said: SAID, view: None, consumed: Default::default() };
    let pictures = [0.0, 8.0].map(|by| {
        let t = texture(SIZE, FORMAT, D3D12_RESOURCE_FLAG_NONE);
        fill(&gpu, &t, FORMAT, SIZE, &moved(SIZE, by));
        t
    });
    for mended in ["0", "1,arm"] {
        let shown = [false, true].map(|twin| {
            let programs = Programs::with(&gpu.device, true, false, mends(mended)).unwrap();
            let context = Context::with(Arc::new(programs), For { size: SIZE, format: FORMAT, render: SAID.render }, marks(&SAID)).unwrap();
            context.before.lock().unwrap().shots = twin.then(shots::Shots::with_twins);
            let into = [0, 1].map(|_| texture(SIZE, FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
            for picture in &pictures {
                // SAFETY: a list that has run before anything goes.
                gpu.run(|list| unsafe { context.record(list, &Work { picture, into: &into, inputs: &inputs, reset: false }) }.unwrap());
            }
            into.map(|t| words(&gpu, &t, FORMAT, SIZE))
        });
        assert!(shown[0] == shown[1], "mends {mended}");
    }
}

/// More lists than there are tables, one after the other: each has its own.
#[test]
fn many_frames_go_round_in_the_tables() {
    let Some(gpu) = Gpu::get() else { return };
    let of = For { size: SAID.render, format: DXGI_FORMAT_R10G10B10A2_UNORM, render: SAID.render };
    let texture = |format, flags| generate::texture(&gpu.device, &generate::plain(SAID.render, format, flags)).unwrap();
    let copies = Copies::for_tests(texture(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE), texture(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE));
    let inputs = Inputs { copies: Arc::new(copies), said: SAID, view: None, consumed: Default::default() };
    let picture = texture(of.format, D3D12_RESOURCE_FLAG_NONE);
    let into: Vec<_> = (0..MOST).map(|_| texture(of.format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)).collect();
    let context = Context::new(&gpu.device, of, marks(&SAID)).unwrap();
    for _ in 0..2 * RUNS {
        // SAFETY: a list that has run before anything goes.
        gpu.run(|list| unsafe { context.record(list, &Work { picture: &picture, into: &into, inputs: &inputs, reset: false }) }.unwrap());
    }
    // Inputs of another size are not for it.
    let other = Inputs { said: Said { vectors_size: [64, 64], ..SAID }, ..inputs };
    // SAFETY: as above; nothing is recorded.
    gpu.run(|list| assert!(unsafe { context.record(list, &Work { picture: &picture, into: &into, inputs: &other, reset: false }) }.is_err()));
    assert!(ready(&gpu.device));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// Skipping the clear of level 0 gives the exact same pixels in both 16-pass and 6-pass forms.
#[test]
fn no_level_0_clear_makes_the_same_picture() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [256, 128];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
    let texture = |size, format, flags| generate::texture(&gpu.device, &generate::plain(size, format, flags)).unwrap();
    let depth = texture(SAID.render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    fill(&gpu, &depth, DXGI_FORMAT_R32_FLOAT, SAID.render, &[0.1f32.to_bits(); 128 * 64]);
    let vectors = texture(SAID.render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    fill(&gpu, &vectors, DXGI_FORMAT_R16G16_FLOAT, SAID.render, &[0xC400; 128 * 64]);
    let inputs = Inputs { copies: Arc::new(Copies::for_tests(depth, vectors)), said: SAID, view: None, consumed: Default::default() };
    let pictures = [0.0, 8.0].map(|by| {
        let t = texture(SIZE, FORMAT, D3D12_RESOURCE_FLAG_NONE);
        fill(&gpu, &t, FORMAT, SIZE, &moved(SIZE, by));
        t
    });
    for fewer in [false, true] {
        let out = [false, true].map(|no_clear| {
            let mut programs = Programs::with(&gpu.device, true, fewer, 0).unwrap();
            programs.no_clear = no_clear;
            let context = Context::with(Arc::new(programs), For { size: SIZE, format: FORMAT, render: SAID.render }, marks(&SAID)).unwrap();
            let into = [0, 1].map(|_| texture(SIZE, FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
            for (picture, reset) in [(&pictures[0], true), (&pictures[1], false)] {
                // SAFETY: a list that has run before anything goes.
                gpu.run(|list| unsafe { context.record(list, &Work { picture, into: &into, inputs: &inputs, reset }) }.unwrap());
            }
            into.map(|t| words(&gpu, &t, FORMAT, SIZE))
        });
        assert!(out[0] == out[1], "fewer {fewer}: level 0 without clear differs");
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}
