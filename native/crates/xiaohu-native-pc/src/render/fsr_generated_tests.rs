//! What the library gets for a frame: one of our own keeps it. And AMD's, where a folder with it is named.
use std::sync::{Arc, Mutex};

use super::super::super::generate::{self, Copies, plain};
use super::super::super::testgpu::{Gpu, committed};
use super::*;

const OF: For = For { size: [128, 64], format: DXGI_FORMAT_R10G10B10A2_UNORM, render: [64, 32] };

/// What was called, in order: the kind, the frame's number, whether it begins anew.
static CALLS: Mutex<Vec<(u64, u64, bool)>> = Mutex::new(Vec::new());
/// The textures of a frame: which, its format and what it is at.
static TEXTURES: Mutex<Vec<(usize, u32, u32)>> = Mutex::new(Vec::new());
static GONE: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn create(to: *mut *mut c_void, desc: *mut Header, _: *const c_void) -> u32 {
    // SAFETY: the chain under test, and the place for the answer.
    unsafe {
        let create = &*desc.cast::<Create>();
        assert_eq!((create.header.kind, create.display, create.render, create.format), (0x2_0001, OF.size, OF.render, 17));
        if create.flags & HDR != 0 {
            return 3;
        }
        let version = &*create.header.next.cast::<Version>();
        assert_eq!((version.header.kind, version.version), (0x2_000E, 0x100_0002));
        let backend = &*version.header.next.cast::<Backend>();
        assert!(backend.header.kind == BACKEND && !backend.device.is_null() && backend.header.next.is_null());
        to.write(0x55 as *mut c_void);
    }
    0
}

unsafe extern "C" fn destroy(context: *mut *mut c_void, _: *const c_void) -> u32 {
    // SAFETY: what was given out above.
    GONE.fetch_add(unsafe { *context } as u64, Relaxed);
    0
}

unsafe extern "C" fn query(_: *mut *mut c_void, _: *mut Header) -> u32 {
    2
}

unsafe extern "C" fn configure(context: *mut *mut c_void, desc: *const Header) -> u32 {
    // SAFETY: a description under test.
    let of = unsafe { &*desc.cast::<Configure>() };
    // SAFETY: what was given out above.
    assert_eq!(unsafe { *context } as usize, 0x55);
    assert!(of.enabled && !of.aside && !of.only_generated && of.without_interface == NONE && of.calls.iter().all(|c| c.is_null()));
    assert_eq!((of.swap_chain as usize, of.flags, of.part), (0x99, NO_SWAP_CHAIN, [0, 0, 128, 64]));
    CALLS.lock().unwrap().push((of.header.kind, of.frame, false));
    0
}

unsafe extern "C" fn dispatch(_: *mut *mut c_void, desc: *const Header) -> u32 {
    let named = |t: &Named| (t.resource as usize, t.format, t.state);
    // SAFETY: a description under test, by its kind.
    unsafe {
        match (*desc).kind {
            PREPARE => {
                let of = &*desc.cast::<Prepare>();
                assert_eq!((of.flags, of.render, of.jitter, of.vectors_scale), (NO_SWAP_CHAIN, OF.render, [0.25, -0.5], [1.0, 32.0]));
                assert_eq!((of.planes, of.fov, of.milliseconds, of.at, of.forward), ([900.0, 0.2], 1.0, 20.0, [3.0, 0.0, 0.0], [0.0, 0.0, -1.0]));
                TEXTURES.lock().unwrap().extend([named(&of.depth), named(&of.vectors)]);
                CALLS.lock().unwrap().push((PREPARE, of.frame, of.reset));
            }
            GENERATE => {
                let of = &*desc.cast::<Generate>();
                assert_eq!((of.count, of.colours, of.part), (1, SRGB, [0, 0, 128, 64]));
                assert!(of.into[1..].iter().all(|t| *t == NONE));
                TEXTURES.lock().unwrap().extend([named(&of.picture), named(&of.into[0])]);
                CALLS.lock().unwrap().push((GENERATE, of.frame, of.reset));
                // (The third frame's picture is refused.)
                return if of.frame == 2 { 7 } else { 0 };
            }
            kind => panic!("{kind:#x}"),
        }
    }
    0
}

fn said() -> Said {
    Said { render: OF.render, vectors_size: OF.render, vectors_scale: [0.0, 32.0], jitter: [0.25, -0.5], ..generate::tests::SAID_SMALL }
}

#[test]
fn a_context_is_marked_with_what_its_pictures_are_like() {
    let (sdr, hdr) = (DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT);
    assert_eq!(marks(&said(), sdr, false), DEPTH_INVERTED);
    assert_eq!(marks(&Said { vectors_size: OF.size, vectors_jittered: true, inverted: false, ..said() }, sdr, true), VECTORS_AT_OUTPUT | VECTORS_JITTERED | HDR);
    assert_eq!(marks(&said(), hdr, true), DEPTH_INVERTED | HDR);
    // Ten bits are PQ only on a screen in HDR; eight never are.
    assert_eq!(colours(sdr, true), (PQ, [0.0, 10_000.0]));
    assert_eq!(colours(sdr, false), (SRGB, [0.0; 2]));
    assert_eq!(colours(DXGI_FORMAT_R8G8B8A8_UNORM, true), (SRGB, [0.0; 2]));
    assert_eq!(colours(hdr, true), (SCRGB, [0.0, 80.0]));
}

#[test]
fn a_picture_with_bars_is_made_between_them() {
    let of = |said| between(said).map(|edges| rows(edges, [1920, 1080]));
    let whole = Some([0, 0, 1920, 1080]);
    assert_eq!(["", " OFF ", "0", "0,1080", "900,140"].map(of), [whole; 5]);
    assert_eq!(of("140,940"), Some([0, 140, 1920, 800]));
    assert_eq!(of("12.5%, 87.5%"), Some([0, 135, 1920, 810]));
    assert_eq!(["auto", "1,x", "10%,200%"].map(of), [None; 3]);
}

#[test]
fn earlier_depth_honours_safe_and_off_switches() {
    if std::env::var_os("XIAOHU_NATIVE_FSR_FG_SAFE").is_none() {
        assert!(fg_safe());
    }
    if std::env::var_os("XIAOHU_NATIVE_FSR_NO_EARLIER_DEPTH").is_none() {
        assert!(!no_earlier_depth());
    }
    let at_render = said();
    let at_output = Said { vectors_size: OF.size, ..said() };
    assert!(distances_wanted(&at_render, false, false));
    assert!(distances_wanted(&at_render, true, false));
    assert!(distances_wanted(&at_output, false, false));
    assert!(!distances_wanted(&at_output, true, false));
    assert!(!distances_wanted(&at_render, false, true));
    assert!(!distances_wanted(&at_render, true, true));
}

#[test]
fn plain_distances_hands_over_textures_without_uav_flag() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [320, 180];
    let copies = copies(&gpu, SIZE);
    let picture = generate::texture(&gpu.device, &plain(SIZE, DXGI_FORMAT_R10G10B10A2_UNORM, D3D12_RESOURCE_FLAG_NONE)).unwrap();
    let road = Road::frame(3);
    let [now, moved, _] = road.gives(SIZE);
    fill(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, SIZE, &now);
    fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &moved);
    let said = Said { render: SIZE, vectors_size: SIZE, ..generate::tests::SAID_LARGE };
    let words_of = distance_words(&said, &road.view(0), &road.view(1)).unwrap();
    let mut distances = Distances::default();
    let mut raw = Err(String::new());
    let mut plain_out = Err(String::new());
    gpu.run(|list| raw = distances.record_with(list, &copies, &picture, &words_of, SIZE, false));
    gpu.run(|list| plain_out = distances.record_with(list, &copies, &picture, &words_of, SIZE, true));
    let [raw, plain_out] = [raw.unwrap(), plain_out.unwrap()];
    for t in &plain_out {
        // SAFETY: a plain query on a live texture.
        assert!(!unsafe { t.GetDesc() }.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
    }
    assert_eq!(words(&gpu, &plain_out[0], DXGI_FORMAT_R32_FLOAT, SIZE), words(&gpu, &raw[0], DXGI_FORMAT_R32_FLOAT, SIZE));
    assert_eq!(words(&gpu, &plain_out[1], DXGI_FORMAT_R16G16_FLOAT, SIZE), words(&gpu, &raw[1], DXGI_FORMAT_R16G16_FLOAT, SIZE));
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

#[test]
fn a_frame_is_three_calls_of_one_number_and_a_refusal_says_which() {
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(Library { create, destroy, query, dispatch, configure }));
    let why = Generation::of(library, &gpu.device, OF, HDR).err().unwrap();
    assert!(why.starts_with("FSR refuses") && why.ends_with("(3)"), "{why}");
    let made = Generation::of(library, &gpu.device, OF, marks(&said(), OF.format, false)).unwrap();
    let texture = |size, format, flags| generate::texture(&gpu.device, &plain(size, format, flags)).unwrap();
    let copies = Arc::new(Copies::for_tests(
        texture(OF.render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE),
        texture(OF.render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE),
    ));
    let picture = texture(OF.size, OF.format, D3D12_RESOURCE_FLAG_NONE);
    let into = [texture(OF.size, OF.format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)];
    let view = generate::tests::view_at(3.0);
    let inputs = Inputs { copies: copies.clone(), said: said(), view: Some(view), consumed: Default::default() };
    let mut answers = Vec::new();
    for reset in [true, false, false] {
        let work = Work { swap_chain: 0x99 as *mut c_void, picture: &picture, hudless: None, into: &into, inputs: &inputs, view: &view, earlier: None, milliseconds: 20.0, reset, bright: false };
        // SAFETY: an open list; the library of ours records nothing.
        gpu.run(|list| answers.push(unsafe { made.record(list, &work) }));
    }
    assert_eq!(answers, [Ok(()), Ok(()), Err("FSR refuses a picture (7)".to_owned())]);
    let want: Vec<_> = [true, false, false].into_iter().zip(0..).flat_map(|(reset, n)| [(CONFIGURE, n, false), (PREPARE, n, reset), (GENERATE, n, reset)]).collect();
    assert_eq!(*CALLS.lock().unwrap(), want);
    let at = |t: &ID3D12Resource| t.as_raw() as usize;
    let one = [(at(&copies.depth), 28, READ), (at(&copies.vectors), 18, READ), (at(&picture), 17, READ), (at(&into[0]), 17, WRITTEN)];
    assert_eq!(*TEXTURES.lock().unwrap(), [one, one, one].concat());
    drop(made);
    assert_eq!(GONE.load(Relaxed), 0x55);
}

/// AMD's own library puts what moved in the middle of its way. Only where `XIAOHU_NATIVE_FSR_PATH` names a folder that has it.
#[test]
fn the_library_makes_the_picture_between_two() {
    let Some(folder) = std::env::var_os("XIAOHU_NATIVE_FSR_PATH").map(PathBuf::from).filter(|f| f.join(PART).is_file()) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    println!("{:?}", versions(library, &gpu.device, CREATE));
    const SIZE: [u32; 2] = [1280, 720];
    const PITCH: u32 = SIZE[0] * 4;
    const BYTES: u64 = PITCH as u64 * SIZE[1] as u64;
    let format = DXGI_FORMAT_R10G10B10A2_UNORM;
    let texture = |format, flags| generate::texture(&gpu.device, &plain(SIZE, format, flags)).unwrap();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, BYTES, D3D12_RESOURCE_FLAG_NONE);
    let filled = |t: &ID3D12Resource, format, value: &dyn Fn(u32, u32) -> u32| {
        let rows: Vec<u8> = (0..SIZE[1]).flat_map(|y| (0..SIZE[0]).map(move |x| (x, y))).flat_map(|(x, y)| value(x, y).to_le_bytes()).collect();
        gpu.write_buffer(&buffer, 0, &rows);
        gpu.copy_rows(t, &buffer, format, SIZE, PITCH, true);
        // (That copy leaves it where a copy writes.)
        // SAFETY: an open list, a texture that is there.
        gpu.run(|list| unsafe { old(list, &[t], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
    };
    let copies = Arc::new(Copies::for_tests(texture(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE), texture(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)));
    let picture = texture(format, D3D12_RESOURCE_FLAG_NONE);
    let into = [texture(format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)];
    // A light square of 160 before something dark, nearer than that; it goes 32 to the right with every frame.
    const STEP: u32 = 32;
    let inside = |x: u32, y: u32, left: u32| (left..left + 160).contains(&x) && (280..440).contains(&y);
    let view = generate::tests::view_at(0.0);
    let said = Said { render: SIZE, vectors_size: SIZE, ..generate::tests::SAID_LARGE };
    let made = Generation::of(library, &gpu.device, For { size: SIZE, format, render: SIZE }, marks(&said, format, false)).unwrap();
    let mut left = 400;
    for n in 0..6 {
        left += STEP;
        filled(&copies.depth, DXGI_FORMAT_R32_FLOAT, &|x, y| if inside(x, y, left) { 0.05f32 } else { 0.001 }.to_bits());
        // (To where it was: -32 as half a float.)
        filled(&copies.vectors, DXGI_FORMAT_R16G16_FLOAT, &|x, y| if inside(x, y, left) { 0xD000 } else { 0 });
        filled(&picture, format, &|x, y| if inside(x, y, left) { 900 | 900 << 10 | 900 << 20 | 3 << 30 } else { 100 | 100 << 10 | 100 << 20 | 3 << 30 });
        let inputs = Inputs { copies: copies.clone(), said, view: Some(view), consumed: Default::default() };
        let work = Work { swap_chain: std::ptr::null_mut(), picture: &picture, hudless: None, into: &into, inputs: &inputs, view: &view, earlier: None, milliseconds: 20.0, reset: n == 0, bright: false };
        let mut done = Ok(());
        // SAFETY: an open list; everything lives until it has run.
        gpu.run(|list| done = unsafe { made.record(list, &work) });
        done.unwrap();
    }
    gpu.copy_rows(&into[0], &buffer, format, SIZE, PITCH, false);
    let row = gpu.read_buffer(&buffer, u64::from(PITCH) * 360, PITCH.into());
    let light: Vec<usize> = row.chunks_exact(4).enumerate().filter(|(_, t)| u32::from_le_bytes([t[0], t[1], t[2], t[3]]) & 1023 > 500).map(|(x, _)| x).collect();
    let (from, to) = (light[0], light[light.len() - 1]);
    println!("the square was at {}, is at {left}, and lies from {from} to {to} between", left - STEP);
    let middle = (left - STEP / 2) as usize;
    assert!(from.abs_diff(middle) <= 4 && to.abs_diff(middle + 159) <= 4, "{from} to {to}, not {middle} to {}", middle + 159);
    drop(made);
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

/// A road under a camera that drives on above it, 2 m with every frame, and the back of a car that stays where it is before it: as they are at a place
/// of the picture (parts of its size), how bright and how far away. The road has soft stripes across.
struct Road {
    /// How far the camera is, and how far it was the frame before.
    at: [f32; 2],
}

const HIGH: f32 = 1.6;
const PLANES: [f32; 2] = [10_000.0, 0.05];
const DEGREES: f32 = 50.0;
const ASPECT: f32 = 16.0 / 9.0;

impl Road {
    fn frame(n: u32) -> Road {
        Road { at: [n as f32 * 2.0, (n as f32 - 1.0) * 2.0] }
    }

    fn sees(&self, x: f32, y: f32) -> (f32, f32, bool) {
        let tan = (DEGREES.to_radians() / 2.0).tan();
        let (right, up) = ((x * 2.0 - 1.0) * tan * ASPECT, (1.0 - y * 2.0) * tan);
        if (right * 5.0).abs() < 1.0 && (0.4..1.2).contains(&(HIGH + up * 5.0)) {
            return (0.9, 5.0, false);
        }
        let far = -HIGH / up;
        if up > -0.01 { (0.3, PLANES[0], false) } else { (0.2 + 0.05 * ((far + self.at[0]) * 3.0).sin(), far, true) }
    }

    fn view(&self, which: usize) -> View {
        generate::tests::view_with([0.0, HIGH, -self.at[which]], PLANES[1], PLANES[0], DEGREES, ASPECT)
    }

    /// The depth and movement at every place, and the depth the camera before saw there.
    fn gives(&self, [wide, high]: [u32; 2]) -> [Vec<u32>; 3] {
        let depth = |far: f32| ((PLANES[1] * PLANES[0] / far - PLANES[1]) / (PLANES[0] - PLANES[1])).to_bits();
        let mut all = [Vec::new(), Vec::new(), Vec::new()];
        for (y, x) in (0..high).flat_map(|y| (0..wide).map(move |x| (y, x))) {
            let (x, y) = ((x as f32 + 0.5) / wide as f32, (y as f32 + 0.5) / high as f32);
            let (_, far, road) = self.sees(x, y);
            let was = if road { far + self.at[0] - self.at[1] } else { far };
            let moved = [(x - 0.5) * (far / was - 1.0) * wide as f32, (y - 0.5) * (far / was - 1.0) * high as f32];
            all.iter_mut().zip([depth(far), half(moved[0]) | half(moved[1]) << 16, depth(was)]).for_each(|(all, v)| all.push(v));
        }
        all
    }
}

fn half(v: f32) -> u32 {
    let bits = v.to_bits();
    let power = (bits >> 23 & 0xFF) as i32 - 112;
    (bits >> 16 & 0x8000) | if power > 0 { (power as u32) << 10 | bits >> 13 & 0x3FF } else { 0 }
}

/// Fills a texture of four bytes a place, which is at home before and behind it.
fn fill(gpu: &Gpu, texture: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2], all: &[u32]) {
    let bytes: Vec<u8> = all.iter().flat_map(|v| v.to_le_bytes()).collect();
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&buffer, 0, &bytes);
    gpu.copy_rows(texture, &buffer, format, size, size[0] * 4, true);
    // SAFETY: an open list, a texture that is there.
    gpu.run(|list| unsafe { old(list, &[texture], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON) });
}

fn words(gpu: &Gpu, texture: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2]) -> Vec<u32> {
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(size[0] * size[1] * 4), D3D12_RESOURCE_FLAG_NONE);
    gpu.copy_rows(texture, &buffer, format, size, size[0] * 4, false);
    gpu.read_buffer(&buffer, 0, u64::from(size[0] * size[1] * 4)).chunks_exact(4).map(|t| u32::from_le_bytes([t[0], t[1], t[2], t[3]])).collect()
}

fn copies(gpu: &Gpu, size: [u32; 2]) -> Arc<Copies> {
    let texture = |format| generate::texture(&gpu.device, &plain(size, format, D3D12_RESOURCE_FLAG_NONE)).unwrap();
    Arc::new(Copies::for_tests(texture(DXGI_FORMAT_R32_FLOAT), texture(DXGI_FORMAT_R16G16_FLOAT)))
}

#[test]
fn a_depth_is_what_the_camera_before_saw_of_what_stands_still() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [320, 180];
    let copies = copies(&gpu, SIZE);
    let picture = generate::texture(&gpu.device, &plain(SIZE, DXGI_FORMAT_R10G10B10A2_UNORM, D3D12_RESOURCE_FLAG_NONE)).unwrap();
    let road = Road::frame(3);
    let [now, moved, was] = road.gives(SIZE);
    fill(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, SIZE, &now);
    fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &moved);
    let said = Said { render: SIZE, vectors_size: SIZE, ..generate::tests::SAID_LARGE };
    let mut distances = Distances::default();
    let mut made = Err(String::new());
    let words_of = |to: &View| distance_words(&said, &road.view(0), to).unwrap();
    gpu.run(|list| made = distances.record(list, &copies, &picture, &words_of(&road.view(1)), SIZE));
    let got = words(&gpu, &made.unwrap()[0], DXGI_FORMAT_R32_FLOAT, SIZE);
    let off = |got: &[u32], want: &[u32]| got.iter().zip(want).filter(|(g, w)| (f32::from_bits(**g) - f32::from_bits(**w)).abs() > 2e-3 * f32::from_bits(**w).max(1e-4)).count();
    assert!(off(&now, &was) > 10_000, "the two are the same");
    // (In the middle of the picture nothing seems to move: there the car's back passes for something that stands still.)
    let few = off(&got, &was);
    assert!(few < 400, "{few} are others");
    // The same camera twice: nothing changes.
    let still = vec![0; now.len()];
    fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &still);
    let mut made = Err(String::new());
    gpu.run(|list| made = distances.record(list, &copies, &picture, &words_of(&road.view(0)), SIZE));
    assert_eq!(off(&words(&gpu, &made.unwrap()[0], DXGI_FORMAT_R32_FLOAT, SIZE), &now), 0);
    assert_eq!(distances.depths.len(), 1);
    // The engine's has a stencil too, and is made for drawing.
    let flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
    let engines = Arc::new(Copies::for_tests(generate::texture(&gpu.device, &plain(SIZE, DXGI_FORMAT_R32G8X24_TYPELESS, flags)).unwrap(), copies.vectors.clone()));
    let bytes: Vec<u8> = now.iter().flat_map(|v| v.to_le_bytes()).collect();
    // (Rows for a texture begin at multiples of 256: these do.)
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&buffer, 0, &bytes);
    // SAFETY: an open list, a texture that is there.
    gpu.run(|list| unsafe {
        generate::turn(list, &[&engines.depth], generate::Lie::Home, generate::Lie::CopiedInto);
        Gpu::records_rows(list, &engines.depth, &buffer, DXGI_FORMAT_R32_TYPELESS, SIZE, SIZE[0] * 4, true);
        generate::turn(list, &[&engines.depth], generate::Lie::CopiedInto, generate::Lie::Home);
    });
    fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &moved);
    let mut made = Err(String::new());
    gpu.run(|list| made = distances.record(list, &engines, &picture, &words_of(&road.view(1)), SIZE));
    assert_eq!(off(&words(&gpu, &made.unwrap()[0], DXGI_FORMAT_R32_FLOAT, SIZE), &was), few);
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

/// A dark car on a dark road, 15 of 255, with a shadow of 5: only with the program for the night does the shadow get the car's movement, which is none here.
#[test]
fn a_shadow_by_night_goes_with_its_car_if_that_is_asked_for() {
    if EARLIER_DEPTH_NIGHT.is_empty() {
        return eprintln!("shaders/earlier_depth_night.dxil was never compiled: not tested");
    }
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [320, 180];
    let format = DXGI_FORMAT_R10G10B10A2_UNORM;
    let copies = copies(&gpu, SIZE);
    let picture = generate::texture(&gpu.device, &plain(SIZE, format, D3D12_RESOURCE_FLAG_NONE)).unwrap();
    let road = Road::frame(3);
    let [depth, moved, _] = road.gives(SIZE);
    fill(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, SIZE, &depth);
    fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &moved);
    // The car stays where it is on the picture, and so does its shadow: the two pictures are the same.
    let shadow = |i: u32| {
        let (x, y) = (((i % SIZE[0]) as f32 + 0.5) / SIZE[0] as f32, ((i / SIZE[0]) as f32 + 0.5) / SIZE[1] as f32);
        let right = (x * 2.0 - 1.0) * (DEGREES.to_radians() / 2.0).tan() * ASPECT;
        let (_, far, on) = road.sees(x, y);
        on && (4.9..6.7).contains(&far) && (right * far).abs() < 1.1
    };
    let all = SIZE[0] * SIZE[1];
    let grey = |i: u32| (if shadow(i) { 20 } else { 60 }) * 0x10_0401 | 3 << 30;
    fill(&gpu, &picture, format, SIZE, &(0..all).map(grey).collect::<Vec<_>>());
    let said = Said { render: SIZE, vectors_size: SIZE, ..generate::tests::SAID_LARGE };
    let words_of = distance_words(&said, &road.view(0), &road.view(1)).unwrap();
    // How many places have the car's movement: in the shadow, and above the car.
    let given_the_cars = |by_night: bool| {
        let mut distances = Distances { by_night, ..Distances::default() };
        let mut made = Err(String::new());
        gpu.run(|list| distances.keep(list, &picture).unwrap());
        gpu.run(|list| made = distances.record(list, &copies, &picture, &words_of, SIZE));
        let got = words(&gpu, &made.unwrap()[1], DXGI_FORMAT_R16G16_FLOAT, SIZE);
        let new = |i: &u32| got[*i as usize] != moved[*i as usize];
        ((0..all).filter(|i| shadow(*i)).filter(new).count(), (0..100 * SIZE[0]).filter(new).count())
    };
    let (by_day, by_night) = (given_the_cars(false), given_the_cars(true));
    println!("places of the shadow with the car's movement: {by_day:?}, by night {by_night:?}");
    assert_eq!(by_day, (0, 0));
    assert!(by_night.0 > 300 && by_night.1 == 0, "{by_night:?}");
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

/// The road that has just come out from under the car does not get the car's back. Only where `XIAOHU_NATIVE_FSR_PATH` names AMD's folder.
#[test]
fn the_library_draws_no_second_car_on_the_road() {
    let Some(folder) = std::env::var_os("XIAOHU_NATIVE_FSR_PATH").map(PathBuf::from).filter(|f| f.join(PART).is_file()) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    const SIZE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R10G10B10A2_UNORM;
    let texture = |flags| generate::texture(&gpu.device, &plain(SIZE, format, flags)).unwrap();
    let (copies, picture, into) = (copies(&gpu, SIZE), texture(D3D12_RESOURCE_FLAG_NONE), [texture(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)]);
    let said = Said { render: SIZE, vectors_size: SIZE, planes: PLANES, fov: DEGREES.to_radians(), ..generate::tests::SAID_LARGE };
    // How many places below the car are as bright as it.
    let bright = |with: bool| {
        let made = Generation::of(library, &gpu.device, For { size: SIZE, format, render: SIZE }, marks(&said, format, false)).unwrap();
        for n in 0..5 {
            let road = Road::frame(n);
            let [depth, moved, _] = road.gives(SIZE);
            fill(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, SIZE, &depth);
            fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &moved);
            let grey = |i: u32| ((road.sees(((i % SIZE[0]) as f32 + 0.5) / SIZE[0] as f32, ((i / SIZE[0]) as f32 + 0.5) / SIZE[1] as f32).0 * 1023.0) as u32) * 0x10_0401 | 3 << 30;
            fill(&gpu, &picture, format, SIZE, &(0..SIZE[0] * SIZE[1]).map(grey).collect::<Vec<_>>());
            let (view, last) = (road.view(0), road.view(1));
            let inputs = Inputs { copies: copies.clone(), said, view: Some(view), consumed: Default::default() };
            let earlier = Some(&last).filter(|_| with);
            let work = Work { swap_chain: std::ptr::null_mut(), picture: &picture, hudless: None, into: &into, inputs: &inputs, view: &view, earlier, milliseconds: 25.0, reset: n == 0, bright: false };
            let mut done = Ok(());
            // SAFETY: an open list; everything lives until it has run.
            gpu.run(|list| done = unsafe { made.record(list, &work) });
            done.unwrap();
        }
        // (The car's back ends at row 545.)
        words(&gpu, &into[0], format, SIZE)[(560 * SIZE[0]) as usize..].iter().filter(|v| **v & 1023 > 400).count()
    };
    let (without, with) = (bright(false), bright(true));
    println!("bright below the car: {without}, and {with} with the depth the camera before saw");
    assert!(without > 5000, "the library needs no such depth any more: {without}");
    assert!(with < 100, "{with}");
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

/// The shadow under the car stays there, and is not drawn again on the road behind it. Only where `XIAOHU_NATIVE_FSR_PATH` names AMD's folder.
#[test]
fn the_library_leaves_a_cars_shadow_under_it() {
    let Some(folder) = std::env::var_os("XIAOHU_NATIVE_FSR_PATH").map(PathBuf::from).filter(|f| f.join(PART).is_file()) else { return };
    let Some(gpu) = Gpu::get() else { return };
    let library: &'static Library = Box::leak(Box::new(load(&folder).unwrap().0));
    const SIZE: [u32; 2] = [1280, 720];
    let format = DXGI_FORMAT_R10G10B10A2_UNORM;
    let texture = |flags| generate::texture(&gpu.device, &plain(SIZE, format, flags)).unwrap();
    let (copies, picture, into) = (copies(&gpu, SIZE), texture(D3D12_RESOURCE_FLAG_NONE), [texture(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)]);
    let said = Said { render: SIZE, vectors_size: SIZE, planes: PLANES, fov: DEGREES.to_radians(), ..generate::tests::SAID_LARGE };
    // How many places below the car are as bright as it.
    let shade = |road: &Road, x: f32, y: f32| {
        let tan = (DEGREES.to_radians() / 2.0).tan();
        let right = (x * 2.0 - 1.0) * tan * ASPECT;
        let (light, far, on) = road.sees(x, y);
        if on && (4.9..6.7).contains(&far) && (right * far).abs() < 1.1 { 0.03 } else if on { light + 0.3 } else { light }
    };
    let look = |with: bool, step: f32| {
        let made = Generation::of(library, &gpu.device, For { size: SIZE, format, render: SIZE }, marks(&said, format, false)).unwrap();
        for n in 0..5 {
            let road = Road { at: [n as f32 * step, (n as f32 - 1.0) * step] };
            let [depth, moved, _] = road.gives(SIZE);
            fill(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, SIZE, &depth);
            fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &moved);
            let grey = |i: u32| ((shade(&road, ((i % SIZE[0]) as f32 + 0.5) / SIZE[0] as f32, ((i / SIZE[0]) as f32 + 0.5) / SIZE[1] as f32) * 1023.0) as u32) * 0x10_0401 | 3 << 30;
            fill(&gpu, &picture, format, SIZE, &(0..SIZE[0] * SIZE[1]).map(grey).collect::<Vec<_>>());
            let (view, last) = (road.view(0), road.view(1));
            let inputs = Inputs { copies: copies.clone(), said, view: Some(view), consumed: Default::default() };
            let earlier = Some(&last).filter(|_| with);
            let work = Work { swap_chain: std::ptr::null_mut(), picture: &picture, hudless: None, into: &into, inputs: &inputs, view: &view, earlier, milliseconds: 25.0, reset: n == 0, bright: false };
            let mut done = Ok(());
            // SAFETY: an open list; everything lives until it has run.
            gpu.run(|list| done = unsafe { made.record(list, &work) });
            done.unwrap();
        }
        // (It ends at row 611. Before the car's middle, which is as wide as the shadow there.)
        let dark = |all: &[u32], rows: std::ops::Range<u32>| rows.flat_map(|y| (560..720).map(move |x| (y * SIZE[0] + x) as usize)).filter(|&i| all[i] & 1023 < 350).count();
        let (made, real) = (words(&gpu, &into[0], format, SIZE), words(&gpu, &picture, format, SIZE));
        println!("{step} m a frame, the camera before {with}: dark under the car {} of {}, behind its shadow {}", dark(&made, 550..606), dark(&real, 550..606), dark(&made, 620..720));
        [dark(&made, 550..606), dark(&real, 550..606), dark(&made, 620..720)]
    };
    assert!(look(false, 1.0)[2] > 2000, "the library sees to shadows itself by now");
    for step in [0.3f32, 0.6, 1.0, 2.0] {
        let [under, real, behind] = look(true, step);
        assert!(under * 100 > real * 97 && behind < 100, "{step}: {under} of {real}, {behind}");
    }
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

#[test]
fn an_older_version_is_tried_only_where_it_is_asked_for() {
    let all = |names: &[&str]| names.iter().zip(1..).map(|(name, id)| (id, (*name).to_owned())).collect::<Vec<(u64, String)>>();
    let (later, older, none) = (all(&["4.0.1", "3.1.6"]), all(&["3.1.6", "3.1.5"]), all(&["4.0.1"]));
    let (flat, bright) = (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT);
    for said in [None, Some(""), Some("4"), Some("card")] {
        assert_eq!([order(said, flat, &later), order(said, bright, &later)], [vec![None], vec![None]], "{said:?}");
    }
    assert_eq!([order(Some("3.1"), flat, &later), order(Some(" 3 "), bright, &later)], [vec![Some(2)], vec![Some(2)]]);
    assert_eq!([order(Some("auto"), flat, &later), order(Some("Auto"), bright, &later)], [vec![None, Some(2)], vec![Some(2)]]);
    assert_eq!([order(Some("auto"), flat, &older), order(Some("auto"), bright, &older)], [vec![None], vec![Some(1)]]);
    for said in ["3.1", "auto"] {
        assert_eq!([order(Some(said), flat, &none), order(Some(said), bright, &[])], [vec![None], vec![None]], "{said}: a library without 3.1");
    }
}

#[test]
fn radeon_fsr31_default_prefers_3_1_fg_on_rdna2_and_rdna3() {
    let all = |names: &[&str]| names.iter().zip(1..).map(|(name, id)| (id, (*name).to_owned())).collect::<Vec<(u64, String)>>();
    let (later, older) = (all(&["4.0.2", "3.1.6"]), all(&["3.1.6"]));
    let flat = DXGI_FORMAT_R8G8B8A8_UNORM;
    assert_eq!(order_with(None, flat, &later, Some(Radeon::Rdna2), true), vec![Some(2), None]);
    assert_eq!(order_with(None, flat, &later, Some(Radeon::Rdna3), true), vec![Some(2), None]);
    assert_eq!(order_with(None, flat, &older, Some(Radeon::Rdna3), true), vec![None]);
    assert_eq!(order_with(None, flat, &later, Some(Radeon::Later), true), vec![None]);
    assert_eq!(order_with(None, flat, &later, None, true), vec![None]);
    assert_eq!(order_with(None, flat, &later, Some(Radeon::Rdna3), false), vec![None]);
    assert_eq!(order_with(Some("auto"), flat, &later, Some(Radeon::Rdna3), true), vec![None, Some(2)]);
}

/// With `XIAOHU_NATIVE_FSR_WIDE_SHADOWS=1` (`earlier_depth_wide.dxil`), a diagonal side-cast shadow beside the car and a long shadow reaching the lower
/// edge both get the car's movement, while sunlit disoccluded asphalt directly behind the bumper keeps the road's own movement.
#[test]
fn wide_shadows_follows_side_shadow_reaches_bottom_and_leaves_sunlit_road_alone() {
    assert!(!EARLIER_DEPTH_WIDE.is_empty(), "shaders/earlier_depth_wide.dxil must be compiled");
    if std::env::var_os("XIAOHU_NATIVE_FSR_WIDE_SHADOWS").is_none() {
        assert!(!wide_shadows());
    }
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [320, 180];
    let format = DXGI_FORMAT_R10G10B10A2_UNORM;
    let copies = copies(&gpu, SIZE);
    let picture = generate::texture(&gpu.device, &plain(SIZE, format, D3D12_RESOURCE_FLAG_NONE)).unwrap();
    let road = Road::frame(3);
    let [depth, moved, _] = road.gives(SIZE);
    fill(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, SIZE, &depth);
    fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, &moved);
    let tan = (DEGREES.to_radians() / 2.0).tan();
    // Car spans roughly x in [0.38..0.62], y in [0.50..0.76] (`road.sees` returns !on for the car).
    // Cast a diagonal shadow down-left from the car all the way to the bottom edge (extending well left of x=0.38),
    // leaving the right side directly behind the bumper (x in [0.54..0.62]) sunlit asphalt.
    let region = |i: u32| {
        let (x, y) = (((i % SIZE[0]) as f32 + 0.5) / SIZE[0] as f32, ((i / SIZE[0]) as f32 + 0.5) / SIZE[1] as f32);
        let (_, far, on) = road.sees(x, y);
        if !on {
            return (0, x, y); // car or sky
        }
        let right = (x * 2.0 - 1.0) * tan * ASPECT;
        // Side-cast shadow to the left of the car (x < 0.37, below bumper) and deep shadow down to the bottom edge.
        let in_side = y > 0.77 && y < 0.90 && x > 0.24 && x < 0.36;
        let in_deep = y > 0.96 && y < 0.995 && x > 0.44 && x < 0.52;
        let in_under = y > 0.76 && y < 0.88 && x > 0.36 && x < 0.44;
        let in_sunlit_behind_bumper = y > 0.76 && y < 0.86 && x > 0.54 && x < 0.61 && far < 8.0 && right > 0.0;
        if in_side {
            (1, x, y)
        } else if in_deep {
            (2, x, y)
        } else if in_under {
            (3, x, y)
        } else if in_sunlit_behind_bumper {
            (4, x, y)
        } else {
            (5, x, y)
        }
    };
    let all = SIZE[0] * SIZE[1];
    let colour = |i: u32| {
        let (r, x, y) = region(i);
        let l = match r {
            0 => road.sees(x, y).0,
            1 | 2 | 3 => 0.06, // dark shadow
            _ => 0.55,         // sunlit road
        };
        ((l * 1023.0) as u32) * 0x10_0401 | 3 << 30
    };
    fill(&gpu, &picture, format, SIZE, &(0..all).map(colour).collect::<Vec<_>>());
    let said = Said { render: SIZE, vectors_size: SIZE, ..generate::tests::SAID_LARGE };
    let words_of = distance_words(&said, &road.view(0), &road.view(1)).unwrap();
    let run = |wide: bool| {
        let mut distances = Distances { wide, ..Distances::default() };
        let mut made = Err(String::new());
        gpu.run(|list| distances.keep(list, &picture).unwrap());
        gpu.run(|list| made = distances.record(list, &copies, &picture, &words_of, SIZE));
        let got = words(&gpu, &made.unwrap()[1], DXGI_FORMAT_R16G16_FLOAT, SIZE);
        let count = |kind: u8| {
            let total = (0..all).filter(|&i| region(i).0 == kind).count();
            let cars = (0..all).filter(|&i| region(i).0 == kind && got[i as usize] != moved[i as usize]).count();
            (cars, total)
        };
        (count(1), count(2), count(4))
    };
    let (stock_side, stock_deep, stock_sunlit) = run(false);
    let (wide_side, wide_deep, wide_sunlit) = run(true);
    println!("stock: side={stock_side:?} deep={stock_deep:?} sunlit_behind={stock_sunlit:?}");
    println!("wide:  side={wide_side:?} deep={wide_deep:?} sunlit_behind={wide_sunlit:?}");
    // Stock misses side-cast shadow completely and falsely freezes sunlit disoccluded road behind the right bumper.
    assert_eq!(stock_side.0, 0, "stock only searches straight up");
    assert!(stock_sunlit.0 > 0, "stock falsely freezes sunlit road behind the bumper");
    // Wide catches the side-cast shadow and the deep lower-edge shadow, while leaving sunlit road behind the bumper alone.
    assert!(wide_side.0 * 10 > wide_side.1 * 8, "wide catches side-cast shadow: {wide_side:?}");
    assert!(wide_deep.0 * 10 > wide_deep.1 * 8, "wide catches deep lower-edge shadow: {wide_deep:?}");
    assert_eq!(wide_sunlit.0, 0, "wide must not freeze sunlit road behind the bumper: {wide_sunlit:?}");
    // A uniform static building shadow across the lower road (`road < thresh`) must never be dragged along with the car.
    let shade = |i: u32| ((if region(i).0 == 0 { road.sees(((i % SIZE[0]) as f32 + 0.5) / SIZE[0] as f32, ((i / SIZE[0]) as f32 + 0.5) / SIZE[1] as f32).0 } else { 0.06 } * 1023.0) as u32) * 0x10_0401 | 3 << 30;
    fill(&gpu, &picture, format, SIZE, &(0..all).map(shade).collect::<Vec<_>>());
    let mut distances = Distances { wide: true, ..Distances::default() };
    let mut made = Err(String::new());
    gpu.run(|list| distances.keep(list, &picture).unwrap());
    gpu.run(|list| made = distances.record(list, &copies, &picture, &words_of, SIZE));
    let got = words(&gpu, &made.unwrap()[1], DXGI_FORMAT_R16G16_FLOAT, SIZE);
    let dragged = (0..all).filter(|&i| region(i).0 != 0 && got[i as usize] != moved[i as usize]).count();
    assert_eq!(dragged, 0, "wide dragged static building shadow pixels with the car: {dragged}");
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

/// `XIAOHU_NATIVE_FSR_SHOTS` is off by default; when enabled, `FsrShots::record` writes `fsr-<frame>-{0-real,1-made-of-1,2-real}.png`
/// with distinct previous, generated, and current frames and no D3D12 debug-layer complaints.
#[test]
fn fsr_shots_is_off_by_default_and_writes_fsr_prefixed_png_set() {
    if std::env::var_os(FSR_SHOTS_SWITCH).is_none() {
        assert!(shots::Shots::wanted_for(FSR_SHOTS_SWITCH, "fsr", "FSR").is_none());
    }
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [64, 4];
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let dir = std::env::temp_dir().join(format!("xiaohu-fsr-shots-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let made = |rgba: u32, flags| {
        let tex = generate::texture(&gpu.device, &plain(SIZE, format, flags)).unwrap();
        fill(&gpu, &tex, format, SIZE, &vec![rgba; (SIZE[0] * SIZE[1]) as usize]);
        tex
    };
    let pic_a = made(0xFF00_00FF, D3D12_RESOURCE_FLAG_NONE);
    let gen_ab = made(0xFF00_FF00, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let pic_b = made(0xFFFF_0000, D3D12_RESOURCE_FLAG_NONE);
    let mut fsr_shots = FsrShots::new(shots::Shots::to_as("fsr", "FSR", dir.clone(), 2));
    // SAFETY: `gpu.run` provides an open list and waits for completion; textures are in `COMMON`.
    gpu.run(|list| unsafe { fsr_shots.record(list, &pic_a, std::slice::from_ref(&gen_ab), false, 1) });
    // SAFETY: as above.
    gpu.run(|list| unsafe { fsr_shots.record(list, &pic_b, std::slice::from_ref(&gen_ab), false, 1) });
    // SAFETY: as above; `reset = true` flushes `waits` (`runs = 1 -> 0`) without taking a set on a cut.
    gpu.run(|list| unsafe { fsr_shots.record(list, &pic_b, std::slice::from_ref(&gen_ab), true, 1) });

    let paths = ["fsr-2-0-real.png", "fsr-2-1-made-of-1.png", "fsr-2-2-real.png"].map(|name| dir.join(name));
    let complete = |p: &Path| {
        std::fs::read(p).ok().filter(|b| b.len() > 20 && &b[..8] == b"\x89PNG\r\n\x1a\n" && b.ends_with(b"IEND\xae\x42\x60\x82"))
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline && !paths.iter().all(|p| complete(p).is_some()) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let bytes = paths.map(|p| complete(&p).unwrap_or_else(|| panic!("incomplete or missing {}", p.display())));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(bytes[0] != bytes[1] && bytes[1] != bytes[2] && bytes[0] != bytes[2], "0-real, 1-made-of-1, and 2-real must differ");
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}
