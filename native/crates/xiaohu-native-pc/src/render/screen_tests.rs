//! What the window shows, read back from its buffers, for a window nobody sees.
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};
use windows::core::w;

use super::super::testgpu::{Gpu, committed};
use super::*;

/// Keeps what the window shows of every frame.
#[derive(Clone, Default)]
struct Every(Arc<Mutex<Vec<Shot>>>);

impl Shots for Every {
    fn wants(&self, _: u64) -> bool {
        true
    }
    fn take(&self, _: u64, shot: Shot) {
        lock(&self.0).push(shot);
    }
}

struct Never;

impl Shots for Never {
    fn wants(&self, _: u64) -> bool {
        false
    }
    fn take(&self, _: u64, _: Shot) {
        unreachable!()
    }
}

fn hidden([width, height]: [u32; 2]) -> Option<usize> {
    // SAFETY: a plain creation, with a class of the system's.
    unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP, 0, 0, width as i32, height as i32, None, None, None, None) }
        .ok()
        .map(|w| w.0 as usize)
}

#[test]
fn streamlines_pictures_wait_for_the_refresh_if_the_player_wants_no_tears() {
    // Tears are fine: nobody waits, but for the player's own row.
    assert_eq!((interval(true, true, 0, false), interval(true, true, 1, false), interval(true, true, 3, false)), (0, 1, 1));
    // They are not.
    assert_eq!((interval(true, true, 0, true), interval(true, true, 2, true)), (1, 1));
    // A thread of ours sees to the time, or Streamline cannot wait.
    assert_eq!((interval(true, false, 0, true), interval(true, false, 1, true)), (0, 0));
    // No pictures between: the window's buffers see to the tears.
    assert_eq!((interval(false, false, 0, true), interval(false, true, 2, false)), (0, 2));
}

/// A texture of the engine's object `object` with these texels of four bytes.
fn texture(gpu: &Gpu, all: &Textures, object: usize, [width, height]: [u32; 2], format: u32, texel: impl Fn(u32, u32) -> u32) -> Arc<Tex> {
    let tex = all.of(object, &[3, 0, 0, 0, width, 0, height, 1 | 1 << 16, format, 1, 0, 0, 5, 0]).unwrap();
    fill(gpu, &tex.resource, [width, height], format, texel);
    tex
}

fn fill(gpu: &Gpu, into: &ID3D12Resource, [width, height]: [u32; 2], format: u32, texel: impl Fn(u32, u32) -> u32) {
    let pitch = (4 * width).next_multiple_of(256);
    let from = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, u64::from(pitch * height), D3D12_RESOURCE_FLAG_NONE);
    let place = |r: &ID3D12Resource, kind, what| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer nobody releases.
        pResource: unsafe { std::mem::transmute_copy(r) },
        Type: kind,
        Anonymous: what,
    };
    // SAFETY: rows inside the buffer, a copy of all of them, run before the buffer goes.
    unsafe {
        let mut p = std::ptr::null_mut();
        from.Map(0, None, Some(&mut p)).unwrap();
        for y in 0..height {
            for x in 0..width {
                p.cast::<u8>().add((pitch * y + 4 * x) as usize).cast::<u32>().write(texel(x, y));
            }
        }
        let rows = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT(format as i32), Width: width, Height: height, Depth: 1, RowPitch: pitch },
        };
        let to = place(into, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 });
        let of = place(&from, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: rows });
        gpu.run(|l| l.CopyTextureRegion(&to, 0, 0, 0, &of, None));
    }
}

/// Panels over pictures of 16 x 8, new ones with every fourth picture; none over others. (Pixels are drawn four at a time: the first one's edges go
/// through such fours.)
fn panels(size: [u32; 2]) -> Vec<Arc<Pane>> {
    static ASKED: Mutex<(u32, Vec<Arc<Pane>>)> = Mutex::new((0, Vec::new()));
    if size != [16, 8] {
        return Vec::new();
    }
    let (n, now) = &mut *lock(&ASKED);
    if n.is_multiple_of(4) {
        *now = vec![Arc::new(panel([3, 1], [5, 3], *n)), Arc::new(panel([12, 6], [8, 8], *n))];
    }
    *n += 1;
    // (The first two pictures have none.)
    if *n > 2 { now.clone() } else { Vec::new() }
}

/// A panel whose texels cover nothing, half, all.
fn panel(at: [u32; 2], size: [u32; 2], n: u32) -> Pane {
    let texels = (0..size[0] * size[1]).map(|i| [0, 0x8020_4060, 0xff00_0000 | (n & 63) << 18 | i][i as usize % 3]).collect();
    Pane { at, size, texels }
}

fn plane(object: &usize, colours: u32) -> Plane {
    Plane { token: 0, count: 1, resources: object, part: [0; 2], colours, rest: [0; 7] }
}

fn at(s: &Shot, x: u32, y: u32) -> u32 {
    let i = s.pitch * y as usize + 4 * x as usize;
    u32::from_le_bytes(s.rows[i..i + 4].try_into().unwrap())
}

/// Colours eight bits each, red first.
fn eight(c: u32) -> [i32; 3] {
    [c & 255, c >> 8 & 255, c >> 16 & 255].map(|c| c as i32)
}

fn ten(c: u32) -> [i32; 3] {
    [c & 1023, c >> 10 & 1023, c >> 20 & 1023].map(|c| c as i32)
}

fn near(a: [i32; 3], b: [i32; 3], by: i32) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= by)
}

#[test]
fn the_window_shows_the_picture_and_the_interface_over_it() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let every = Every::default();
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(every.clone()), hidden, panels).unwrap();
    // (The present draws on the queue itself: what fills the textures has to be there first, as the engine's lists are.)
    let (scene, over, large, unknown) = (0x100usize, 0x200usize, 0x300usize, 0x400usize);
    let picture = |x: u32, y: u32| 0xff00_0000 | x * 15 | y * 30 << 8 | (x ^ y) * 9 << 16;
    // Nothing, half of a colour, all of one.
    let interface = |x: u32, _: u32| [0, 0x8000_4020, 0xff30_60c0, 0][x as usize % 4];
    let _held = [
        texture(&gpu, &textures, scene, [16, 8], 28, picture),
        texture(&gpu, &textures, over, [16, 8], 29, interface),
        texture(&gpu, &textures, large, [32, 24], 24, |x, y| 3 << 30 | x * 33 | y * 40 << 10 | 1023 << 20),
    ];
    // SAFETY: pictures of the test's, there for the calls.
    let show = |planes: &[Plane]| unsafe { screen.show(planes.len() as u32, planes.as_ptr()) };
    show(&[plane(&scene, 0), plane(&over, 0)]);
    show(&[plane(&scene, 0)]);
    show(&[plane(&large, 0)]);
    show(&[plane(&unknown, 0)]);
    show(&[]);
    let shots = lock(&every.0);
    let kinds: Vec<_> = shots.iter().map(|s| (s.size, s.format, s.white)).collect();
    let (eights, tens) = (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM);
    assert_eq!(kinds, [([16, 8], eights, 0.0), ([16, 8], eights, 0.0), ([32, 24], tens, 0.0)], "{}", screen.line());
    for (x, y) in (0..16).flat_map(|x| (0..8).map(move |y| (x, y))) {
        let (under, i) = (eight(picture(x, y)), interface(x, y));
        let left = 1.0 - f64::from(i >> 24) / 255.0;
        let mut want = under;
        want.iter_mut().zip(eight(i)).for_each(|(u, i)| *u = (f64::from(*u) * left).round() as i32 + i);
        assert!(near(eight(at(&shots[0], x, y)), want, 1), "{x} {y}: {:x?} for {want:x?}", at(&shots[0], x, y));
        assert_eq!(at(&shots[1], x, y), picture(x, y), "{x} {y}");
    }
    assert_eq!(ten(at(&shots[2], 31, 23)), [31 * 33, 23 * 40, 1023]);
    // As a picture of eight bits a colour.
    let rows = plain(&shots[2]).unwrap();
    let i = shots[2].pitch * 23 + 4 * 31;
    assert_eq!(rows[i..i + 4], [255, (23.0 * 40.0 / 1023.0 * 255.0f64).round() as u8, 255, 255]);
    drop(shots);
    // Panels of ours lie over both, texel for texel, each picture with its own; what goes beyond the picture is not seen.
    for _ in 0..12 {
        show(&[plane(&scene, 0), plane(&over, 0)]);
    }
    let shots = lock(&every.0);
    for (i, shot) in shots.iter().enumerate().skip(3) {
        // (That many pictures of this size came before: two, and those of this loop.)
        let n = (i as u32 - 1) / 4 * 4;
        for (x, y) in (0..16).flat_map(|x| (0..8).map(move |y| (x, y))) {
            let mut want = eight(at(&shots[0], x, y));
            for (from, size) in [([3, 1], [5, 3]), ([12, 6], [8, 8])] {
                let Some([px, py]) = x.checked_sub(from[0]).zip(y.checked_sub(from[1])).map(|(x, y)| [x, y]).filter(|p| p[0] < size[0] && p[1] < size[1]) else { continue };
                let t = panel(from, size, n).texels[(py * size[0] + px) as usize];
                let left = 1.0 - f64::from(t >> 24) / 255.0;
                let over = [t >> 16 & 255, t >> 8 & 255, t & 255].map(|c| c as i32);
                want.iter_mut().zip(over).for_each(|(w, o)| *w = (f64::from(*w) * left).round() as i32 + o);
            }
            assert!(near(eight(at(shot, x, y)), want, 1), "picture {i}, {x} {y}: {:x} for {want:x?}", at(shot, x, y));
        }
    }
    let sheets = lock(&screen.0).sheets.len();
    assert!(sheets <= 2 * IN_THE_AIR, "{sheets} sheets");
    let line = screen.line();
    assert!(line.contains("15 frames shown, 13 with something laid over") && line.contains("16x8 of format 28"), "{line}");
    assert!(line.contains("nothing was drawn into its picture\": 1"), "{line}");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn presents_go_round_with_few_lists_and_let_go_of_what_they_showed() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let (first, second) = (0x100usize, 0x200usize);
    let one = texture(&gpu, &textures, first, [64, 32], 28, |x, y| x * y);
    let two = texture(&gpu, &textures, second, [64, 32], 28, |x, _| x);
    let before = (Arc::strong_count(&one), Arc::strong_count(&two));
    // SAFETY: as above.
    let show = |object: &usize| unsafe { screen.show(1, &raw const *Box::leak(Box::new(plane(object, 0)))) };
    show(&first);
    assert_eq!(Arc::strong_count(&one), before.0 + 1, "the list still reads it, as far as anybody knows");
    for _ in 0..4 * IN_THE_AIR {
        show(&second);
    }
    let s = &mut *lock(&screen.0);
    assert!(s.air.all.len() <= IN_THE_AIR && s.shown == 4 * IN_THE_AIR as u64 + 1, "{} lists, {:?}", s.air.all.len(), s.whys);
    s.air.settle(&s.queue).unwrap();
    assert!(Arc::strong_count(&two) <= before.1 + IN_THE_AIR);
    assert_eq!(Arc::strong_count(&one), before.0, "its list ran, and was used again");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// While pictures only rest, or stand aside for want of memory, the window keeps the queue it has; without one it gets none for that.
#[test]
fn the_window_keeps_its_queue_while_pictures_stand_aside() {
    let stands = |asked: u32, each: Result<u32, &str>| (asked, generate::Generator::Dlss, each.map_err(str::to_owned));
    let needs = |there, asked, each, aside| needs_front(there, &stands(asked, each), aside);
    assert_eq!([needs(false, 1, Ok(1), false), needs(true, 1, Ok(0), false), needs(true, 1, Err("full"), true)], [true; 3]);
    assert_eq!([needs(false, 1, Ok(0), false), needs(false, 1, Err("full"), true)], [false; 2]);
    // Turned off, or none are to be had.
    assert_eq!([needs(true, 0, Ok(0), true), needs(true, 1, Err("no such library"), false)], [false; 2]);
}

/// What a list had goes when it has run, though nobody begins that list again.
#[test]
fn lists_that_ran_let_go_when_they_are_told_to() {
    let Some(gpu) = Gpu::get() else { return };
    let mut air = Air::new(&gpu.device).unwrap();
    let had = Arc::new(());
    let n = air.open(&gpu.device).unwrap();
    air.all[n].keeps.push(Box::new(had.clone()));
    air.fly(n, &gpu.queue).unwrap();
    air.wait(air.n).unwrap();
    assert_eq!(Arc::strong_count(&had), 2);
    air.lets_go();
    assert_eq!(Arc::strong_count(&had), 1);
    // `settle` lets go by itself once the card is through.
    let n = air.open(&gpu.device).unwrap();
    air.all[n].keeps.push(Box::new(had.clone()));
    air.fly(n, &gpu.queue).unwrap();
    air.settle(&gpu.queue).unwrap();
    assert_eq!(Arc::strong_count(&had), 1);
}

/// Our thread shows them with the screen's lock in its hand: whatever the player's row says, it waits for no refresh.
#[test]
fn pictures_of_ours_never_wait_for_a_refresh_and_do_not_tear_with_v_sync() {
    for asked in 0..=4 {
        let interval = interval(true, false, asked, false);
        assert_eq!(interval, 0, "V-Sync {asked}");
        assert_eq!(way(interval, true, asked > 0), if asked == 0 { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }, "V-Sync {asked}");
    }
    // Without pictures between it is as the row says; a window that cannot go past the refresh never does.
    assert_eq!((interval(false, false, 1, false), way(1, true, false)), (1, DXGI_PRESENT(0)));
    assert_eq!([way(0, true, false), way(0, false, false)], [DXGI_PRESENT_ALLOW_TEARING, DXGI_PRESENT(0)]);
}

/// Windows says no to another size now and then (a screen that changes its mode, an overlay): there is always something to draw into.
#[test]
fn a_size_that_is_refused_leaves_the_buffers_there_were() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let scene = 0x100usize;
    let _held = texture(&gpu, &textures, scene, [64, 32], 28, |x, y| 0xff00_0000 | x | y << 8);
    // SAFETY: a picture of the test's, there for the calls.
    let show = || unsafe { screen.show(1, &plane(&scene, 0)) };
    show();
    {
        let mut s = lock(&screen.0);
        s.settle().unwrap();
        let chain = s.chain.as_mut().unwrap();
        // (No window's buffers are as large as that.)
        let why = chain.change(&gpu.device, [100_000, 32], chain.format).unwrap_err();
        assert_eq!((chain.size, chain.targets.len()), ([64, 32], BUFFERS as usize), "{why}; asked once more: {:?}", chain.take(&gpu.device));
    }
    show();
    // Even those may be lost: then there are new ones.
    lock(&screen.0).chain.as_mut().unwrap().targets.clear();
    show();
    let s = lock(&screen.0);
    assert_eq!((s.shown, s.chain.as_ref().unwrap().targets.len(), s.whys.clone()), (3, BUFFERS as usize, Default::default()));
}

/// An error between a list's beginning and its way to the card left it open for good: each frame after that took it again, and none was shown.
#[test]
fn a_list_that_was_begun_and_never_sent_holds_up_no_frame() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let object = 0x100usize;
    let _one = texture(&gpu, &textures, object, [64, 32], 28, |x, y| x * y);
    // SAFETY: as above.
    let show = || unsafe { screen.show(1, &plane(&object, 0)) };
    show();
    for _ in 0..2 * IN_THE_AIR {
        let mut s = lock(&screen.0);
        let device = s.device.clone();
        s.air.open(&device).unwrap();
        drop(s);
        show();
    }
    let mut s = lock(&screen.0);
    assert!(s.shown == 2 * IN_THE_AIR as u64 + 1 && s.whys.is_empty() && s.air.all.len() <= IN_THE_AIR, "{} shown, {:?}", s.shown, s.whys);
    // And a signal that never comes is waited for no longer than is said.
    let (n, began) = (s.air.n + 1, Instant::now());
    assert!(s.air.wait_for(n, Duration::from_millis(50)).is_err() && began.elapsed() < Duration::from_secs(5));
    let queue = s.queue.clone();
    s.air.settle(&queue).unwrap();
    drop(s);
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// An overlay, say, that keeps the window's buffers when they go: other ones are to be seen all the same.
#[test]
fn a_window_whose_old_buffers_somebody_holds_shows_new_ones() {
    // (The same one each time it is asked for, as the game's is.)
    fn the_window(size: [u32; 2]) -> Option<usize> {
        static ONE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        *ONE.get_or_init(|| hidden(size))
    }
    let Some(gpu) = Gpu::get() else { return };
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), the_window, |_| Vec::new()).unwrap();
    let scene = 0x100usize;
    let _held = texture(&gpu, &textures, scene, [64, 32], 28, |x, y| 0xff00_0000 | x | y << 8);
    // SAFETY: a picture of the test's, there for the calls.
    let show = || (0..5).for_each(|_| unsafe { screen.show(1, &plane(&scene, 0)) });
    let anew = || {
        let mut s = lock(&screen.0);
        s.settle().unwrap();
        s.let_go();
    };
    let state = || {
        let s = lock(&screen.0);
        (s.chain.as_ref().map(|c| (c._lies.is_some(), c.size, c.presents.get())), s.whys.clone())
    };
    show();
    assert_eq!(state(), (Some((false, [64, 32], 5)), Default::default()));
    let somebody = lock(&screen.0).chain.as_ref().unwrap().swap.clone();
    anew();
    show();
    assert_eq!(state(), (Some((true, [64, 32], 5)), Default::default()), "they lie on it");
    // Once more, and when the others are gone it has its own again.
    anew();
    show();
    assert_eq!(state(), (Some((true, [64, 32], 5)), Default::default()));
    drop(somebody);
    anew();
    show();
    assert_eq!(state(), (Some((false, [64, 32], 5)), Default::default()));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// The present's draw into a target of the test's own, which is read back.
fn drawn(gpu: &Gpu, pass: &mut Pass, size: [u32; 2], format: DXGI_FORMAT, white: f32, under: &Tex, bright: bool, over: Option<&Tex>) -> Shot {
    drawn_on(gpu, pass, Canvas::of(size, None), format, white, under, bright, over)
}

#[allow(clippy::too_many_arguments)]
fn drawn_on(gpu: &Gpu, pass: &mut Pass, canvas: Canvas, format: DXGI_FORMAT, white: f32, under: &Tex, bright: bool, over: Option<&Tex>) -> Shot {
    drawn_moved(gpu, pass, canvas, format, white, under, bright, over, None)
}

#[allow(clippy::too_many_arguments)]
fn drawn_moved(gpu: &Gpu, pass: &mut Pass, canvas: Canvas, format: DXGI_FORMAT, white: f32, under: &Tex, bright: bool, over: Option<&Tex>, moved: Option<Moved>) -> Shot {
    let size = canvas.size;
    // SAFETY: a target of the test's with its view; lists run before anything goes.
    unsafe {
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: size[0].into(),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let device: ID3D12Device10 = gpu.device.cast().unwrap();
        let mut target: Option<ID3D12Resource> = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        device
            .CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_RENDER_TARGET, None, None, None, &mut target)
            .unwrap();
        let target = target.unwrap();
        let views = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() };
        let views: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&views).unwrap();
        let view = views.GetCPUDescriptorHandleForHeapStart();
        gpu.device.CreateRenderTargetView(&target, None, view);
        let mut read = None;
        let laid = Laid {
            under: Part { texture: &under.resource, format: DXGI_FORMAT(under.format as i32), bright },
            over: over.map(|o| Part { texture: &o.resource, format: DXGI_FORMAT(o.format as i32), bright: false }),
            moved,
            white,
        };
        gpu.run(|l| {
            pass.draw(&gpu.device, l, 0, view, canvas, [under.title.width as u32, under.title.height], format, &laid, true).unwrap();
            barrier(l, &target, Use::Target, Use::CopiedFrom);
            read = Some(read_back(&gpu.device, l, &target).unwrap());
        });
        let (bytes, rows) = read.unwrap();
        Shot { size, format, pitch: rows.RowPitch as usize, rows: mapped(&bytes).unwrap(), white }
    }
}

const PLAIN: Wanted = Wanted { exposure: 0.0, warmth: 0.0, lift: 0.0, scale: 1.0, at_edge: false, radar: true };

/// An icon that went 40 texels in a frame is 20 back in the picture between, and gone from where it stands in the interface; all else is as ever, also
/// where the picture has black around it and on a screen in HDR.
#[test]
fn an_icon_that_hangs_on_the_world_is_drawn_on_its_way() {
    use super::super::world_icons::tests::{fill, interface, looked};
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [1920, 1080];
    let textures = Textures::new(&gpu.device).unwrap();
    let [under, over] = [(0x100, vec![0xff20_2020; (SIZE[0] * SIZE[1]) as usize]), (0x200, interface(&[[940, 500], [1500, 300]]))].map(|(object, texels)| {
        let tex = textures.of(object, &[3, 0, 0, 0, SIZE[0], 0, SIZE[1], 1 | 1 << 16, 28, 1, 0, 0, 5, 0]).unwrap();
        fill(&gpu, &tex.resource, &texels);
        tex
    });
    let moves = looked(&gpu, &[&[[900, 500], [1500, 300]], &[[940, 500], [1500, 300]]]);
    let mut pass = Pass::new(&gpu.device).unwrap();
    pass.wanted = || PLAIN;
    for (canvas, format, white) in [
        (Canvas::of(SIZE, None), DXGI_FORMAT_R8G8B8A8_UNORM, 0.0),
        (Canvas::of(SIZE, Some([2560, 1080])), DXGI_FORMAT_R8G8B8A8_UNORM, 0.0),
        (Canvas::of(SIZE, None), DXGI_FORMAT_R10G10B10A2_UNORM, 150.0),
    ] {
        let mut shows = |moved| drawn_moved(&gpu, &mut pass, canvas, format, white, &under, false, Some(&over), moved);
        let ever = shows(None);
        let still = shows(Some(Moved { moves: &moves, way_back: 0.0 }));
        // (Laid over in one draw or in two: at an edge that covers in part, the picture under it was rounded once more. A step apart at the most.)
        let as_shown = if white > 0.0 { ten } else { eight };
        for (y, x) in (0..canvas.size[1]).flat_map(|y| (0..canvas.size[0]).map(move |x| (y, x))) {
            let (is, want) = (at(&still, x, y), at(&ever, x, y));
            assert!(is == want || near(as_shown(is), as_shown(want), 1), "no way back: the picture as ever, but {x}, {y} of {canvas:?}: {is:x} for {want:x}");
        }
        let half = shows(Some(Moved { moves: &moves, way_back: 0.5 }));
        let [left, top] = canvas.at;
        for (y, x) in (0..SIZE[1]).step_by(7).flat_map(|y| (0..SIZE[0]).map(move |x| (y, x))) {
            let round = (890..=970).contains(&x) && (470..=530).contains(&y);
            // Round the icon everything is 20 to the left; elsewhere it stands.
            let from = if round { x + 20 } else { x };
            let (is, want) = (at(&half, left + x, top + y), at(&ever, left + from, top + y));
            assert!(near(as_shown(is), as_shown(want), 1), "{x}, {y} of {canvas:?}: {is:x} for {want:x}");
        }
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// The radar's corner gets smaller, larger or goes to the edge; the rest of the interface stays where it is.
#[test]
fn the_radar_has_a_size_and_a_place_of_its_own() {
    let Some(gpu) = Gpu::get() else { return };
    const PLANE: [u32; 2] = [64, 36];
    const RADAR: u32 = 0xff20_c040;
    const REST: u32 = 0xff80_1010;
    let textures = Textures::new(&gpu.device).unwrap();
    // The radar fills x 2..10, y 29..34; something else is in the upper right corner.
    let interface = |x: u32, y: u32| match (x, y) {
        (2..10, 29..34) => RADAR,
        (56.., ..8) => REST,
        _ => 0,
    };
    let under = texture(&gpu, &textures, 0x100, PLANE, 28, |_, _| 0xff00_0000);
    let wide = texture(&gpu, &textures, 0x300, [64, 24], 28, |_, _| 0xff00_0000);
    let over = texture(&gpu, &textures, 0x200, PLANE, 28, interface);
    let mut pass = Pass::new(&gpu.device).unwrap();
    let mut look = |under: &Tex, size: [u32; 2], wanted: fn() -> Wanted| {
        pass.wanted = wanted;
        drawn(&gpu, &mut pass, size, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, under, false, Some(&over))
    };
    let count = |s: &Shot, c: u32| (0..s.size[0]).flat_map(|x| (0..s.size[1]).map(move |y| (x, y))).filter(|&(x, y)| at(s, x, y) == c).count();
    let shot = look(&under, PLANE, || PLAIN);
    assert_eq!((count(&shot, RADAR), count(&shot, REST)), (40, 64));
    // Half as large, from the lower left corner: x 1..5, y 32.5..35.
    let shot = look(&under, PLANE, || Wanted { scale: 0.5, ..PLAIN });
    assert_eq!((at(&shot, 2, 34), at(&shot, 6, 33), at(&shot, 3, 30)), (RADAR, 0xff00_0000, 0xff00_0000));
    assert_eq!(count(&shot, REST), 64);
    // Half as large again: x 3..15, y 25.5..33.
    let shot = look(&under, PLANE, || Wanted { scale: 1.5, ..PLAIN });
    assert_eq!((at(&shot, 13, 27), at(&shot, 13, 31), at(&shot, 1, 30), count(&shot, REST)), (RADAR, RADAR, 0xff00_0000, 64));
    // No radar: a menu may have something there.
    let shot = look(&under, PLANE, || Wanted { scale: 1.5, radar: false, ..PLAIN });
    assert_eq!(count(&shot, RADAR), 40);
    // On a wider picture the interface keeps its shape in the middle, and the radar goes to the edge if it is to.
    let shot = look(&wide, [64, 24], || PLAIN);
    assert_eq!((at(&shot, 14, 21), at(&shot, 4, 21), at(&shot, 50, 2), at(&shot, 60, 2)), (RADAR, 0xff00_0000, REST, 0xff00_0000));
    let shot = look(&wide, [64, 24], || Wanted { at_edge: true, ..PLAIN });
    assert_eq!((at(&shot, 14, 21), at(&shot, 4, 21), at(&shot, 50, 2)), (0xff00_0000, RADAR, REST));
    // In a car it is wider, x 1..15, y 27..35, and all of it goes along.
    let wider = texture(&gpu, &textures, 0x400, PLANE, 28, |x, y| if (1..15).contains(&x) && (27..35).contains(&y) { RADAR } else { 0 });
    pass.wanted = || Wanted { scale: 0.5, ..PLAIN };
    let shot = drawn(&gpu, &mut pass, PLANE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under, false, Some(&wider));
    assert_eq!((at(&shot, 6, 33), at(&shot, 8, 33), at(&shot, 13, 33), at(&shot, 14, 27), at(&shot, 2, 27)), (RADAR, 0xff00_0000, 0xff00_0000, 0xff00_0000, 0xff00_0000));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A window of another shape has black beside the picture, which stays as it is, and the interface lies on it as before.
#[test]
fn a_canvas_has_black_around_the_picture() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [16, 8];
    let textures = Textures::new(&gpu.device).unwrap();
    let picture = |x: u32, y: u32| 0xff00_0040 | x * 15 << 8 | y * 30 << 16;
    let under = texture(&gpu, &textures, 0x100, SIZE, 28, picture);
    let over = texture(&gpu, &textures, 0x200, SIZE, 28, |x, _| if x == 3 { 0xff30_60c0 } else { 0 });
    let mut pass = Pass::new(&gpu.device).unwrap();
    pass.wanted = || PLAIN;
    let canvas = Canvas { size: [24, 12], at: [4, 2], picture: SIZE };
    let shot = drawn_on(&gpu, &mut pass, canvas, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under, false, Some(&over));
    for (x, y) in (0..24).flat_map(|x| (0..12).map(move |y| (x, y))) {
        let want = match (x, y) {
            (7, 2..10) => 0xff30_60c0,
            (4..20, 2..10) => picture(x - 4, y - 2),
            _ => 0xff00_0000,
        };
        assert_eq!(at(&shot, x, y), want, "{x} {y}");
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A larger picture than the window is for: a pixel is the mean of what is under it, as light.
#[test]
fn a_larger_picture_is_brought_to_the_window_as_light() {
    let Some(gpu) = Gpu::get() else { return };
    let textures = Textures::new(&gpu.device).unwrap();
    // Black and white in turn; the last columns are one colour.
    let under = texture(&gpu, &textures, 0x100, [24, 12], 28, |x, y| if x >= 18 { 0xff40_8020 } else { [0xff00_0000, 0xffff_ffff][(x + y) as usize % 2] });
    let mut pass = Pass::new(&gpu.device).unwrap();
    pass.wanted = || PLAIN;
    let mut look = |size| drawn(&gpu, &mut pass, size, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under, false, None);
    // Half of the light is 186 of 255, not 128.
    let half = look([12, 6]);
    assert!(near(eight(at(&half, 3, 3)), [186; 3], 1) && at(&half, 11, 5) == 0xff40_8020, "{:x}", at(&half, 3, 3));
    // One and a half: the corner has all of one texel, half of two and a quarter of one.
    let part = look([16, 8]);
    let light = |of: f64| (of.powf(1.0 / 2.2) * 255.0).round() as i32;
    assert!(near(eight(at(&part, 0, 0)), [light(1.0 / 2.25); 3], 1) && at(&part, 15, 7) == 0xff40_8020, "{:x}", at(&part, 0, 0));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A step in the picture gets steeper, what is even stays, and so does the interface; the next draw sharpens nothing again.
#[test]
fn the_last_draw_sharpens_the_picture_and_not_the_interface() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [16, 8];
    let textures = Textures::new(&gpu.device).unwrap();
    let step = |x: u32, _: u32| if x < 8 { 0xff40_4040u32 } else { 0xff80_8080 };
    let under = texture(&gpu, &textures, 0x100, SIZE, 28, step);
    let over = texture(&gpu, &textures, 0x200, SIZE, 28, |x, y| match (y, x) {
        (0, ..8) => 0xff20_2020,
        (0, _) => 0xffe0_e0e0,
        _ => 0,
    });
    let mut pass = Pass::new(&gpu.device).unwrap();
    pass.wanted = || PLAIN;
    pass.sharp = 1.0;
    let sharp = drawn(&gpu, &mut pass, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under, false, Some(&over));
    let plain = drawn(&gpu, &mut pass, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under, false, Some(&over));
    for y in 1..8 {
        // (Reckoned by hand from RCAS's formula: about 51 and 140.)
        let [dark, light] = [7, 8].map(|x| eight(at(&sharp, x, y))[0]);
        assert!((48..56).contains(&dark) && (136..144).contains(&light), "{dark} {light}");
        for x in (0..7).chain(9..16) {
            assert!(near(eight(at(&sharp, x, y)), eight(step(x, y)), 1), "{x}, {y}: {:x}", at(&sharp, x, y));
        }
        (0..16).for_each(|x| assert_eq!(at(&plain, x, y), step(x, y)));
    }
    (0..16).for_each(|x| assert_eq!(at(&sharp, x, 0), at(&plain, x, 0), "the interface"));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// What sharpening costs in the last draw. (`sharpening_by_itself` in `sharpen_tests.rs` says what the pass takes that it saves.)
#[test]
#[ignore = "a measurement, for by hand"]
fn the_last_draw_with_and_without_sharpening() {
    let Some(gpu) = Gpu::get() else { return };
    const TIMES: u32 = 400;
    let format = DXGI_FORMAT_R10G10B10A2_UNORM;
    let textures = Textures::new(&gpu.device).unwrap();
    for size in [[2560u32, 1440], [3840, 2160]] {
        let under = texture(&gpu, &textures, 0x100, size, 24, |x, y| 0xc000_0000 | (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) & 0x3fff_ffff);
        let over = texture(&gpu, &textures, 0x200, size, 28, |_, _| 0);
        let into = generate::texture(&gpu.device, &generate::plain(size, format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)).unwrap();
        let mut pass = Pass::new(&gpu.device).unwrap();
        pass.wanted = || PLAIN;
        let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() };
        // SAFETY: a view of a live texture in a heap with room for it; the lists run before anything goes.
        unsafe {
            let views: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&desc).unwrap();
            let view = views.GetCPUDescriptorHandleForHeapStart();
            gpu.device.CreateRenderTargetView(&into, None, view);
            // (The first of each only warms up.)
            for (round, sharp) in [0.0f32, 0.2, 0.0, 0.2, 0.0, 0.2].into_iter().enumerate() {
                let began = Instant::now();
                gpu.run(|l| {
                    target(l, &into, true);
                    for _ in 0..TIMES {
                        let laid = Laid {
                            under: Part { texture: &under.resource, format, bright: false },
                            over: Some(Part { texture: &over.resource, format: DXGI_FORMAT_R8G8B8A8_UNORM, bright: false }),
                            moved: None,
                            white: 0.0,
                        };
                        pass.sharp = sharp;
                        pass.draw(&gpu.device, l, 0, view, Canvas::of(size, None), size, format, &laid, true).unwrap();
                    }
                    target(l, &into, false);
                });
                if round > 1 {
                    println!("{size:?}, sharpened {sharp}: {:.4} ms a draw", began.elapsed().as_secs_f64() * 1000.0 / f64::from(TIMES));
                }
            }
        }
    }
}

/// The picture gets brighter as light does, on either kind of screen, and what lies over it stays as it is.
#[test]
fn the_picture_is_brighter_under_the_interface() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [16, 4];
    let textures = Textures::new(&gpu.device).unwrap();
    let grey = |x: u32, _: u32| 0xff00_0000 | (x * 16) * 0x01_0101;
    let under = texture(&gpu, &textures, 0x100, SIZE, 28, grey);
    let over = texture(&gpu, &textures, 0x200, SIZE, 28, |_, y| if y == 0 { 0xff30_60c0 } else { 0 });
    let mut pass = Pass::new(&gpu.device).unwrap();
    pass.wanted = || Wanted { exposure: 1.0, ..PLAIN };
    let shot = drawn(&gpu, &mut pass, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under, false, Some(&over));
    for x in 0..16 {
        let want = ((f64::from(x * 16) / 255.0).powf(2.2) * 2.0).min(1.0).powf(1.0 / 2.2) * 255.0;
        assert!(near(eight(at(&shot, x, 2)), [want.round() as i32; 3], 1), "{x}: {:x} for {want}", at(&shot, x, 2));
        assert_eq!(at(&shot, x, 0), 0xff30_60c0, "the interface");
    }
    // White of 100 nits is one of 200.
    let ten_bits = DXGI_FORMAT_R10G10B10A2_UNORM;
    let shot = drawn(&gpu, &mut pass, SIZE, ten_bits, 100.0, &over, false, None);
    let mut twice = Pass::new(&gpu.device).unwrap();
    twice.wanted = || PLAIN;
    let want = drawn(&gpu, &mut twice, SIZE, ten_bits, 200.0, &over, false, None);
    assert!(near(ten(at(&shot, 3, 0)), ten(at(&want, 3, 0)), 1), "{:?} for {:?}", ten(at(&shot, 3, 0)), ten(at(&want, 3, 0)));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A cooler picture loses its yellow, a warmer one gets some; grey stays as bright, on either kind of screen, and what lies over it as it is.
#[test]
fn the_picture_is_cooler_or_warmer_under_the_interface() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [16, 4];
    let textures = Textures::new(&gpu.device).unwrap();
    let under = texture(&gpu, &textures, 0x100, SIZE, 28, |x: u32, _: u32| 0xff00_0000 | (x * 12) * 0x01_0101);
    let over = texture(&gpu, &textures, 0x200, SIZE, 28, |_, y| if y == 0 { 0xff30_60c0 } else { 0 });
    let mut pass = Pass::new(&gpu.device).unwrap();
    for (wanted, warmth) in [((|| Wanted { warmth: -1.0, ..PLAIN }) as fn() -> Wanted, -1.0), (|| Wanted { warmth: 0.5, ..PLAIN }, 0.5)] {
        pass.wanted = wanted;
        let shot = drawn(&gpu, &mut pass, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under, false, Some(&over));
        let tint = Wanted { warmth, ..PLAIN }.tint(false).map(f64::from);
        let weighed = tint[0] * 0.2126 + tint[1] * 0.7152 + tint[2] * 0.0722;
        assert!((weighed - 1.0).abs() < 1e-5 && (tint[2] > tint[0]) == (warmth < 0.0), "{tint:?}");
        for x in 0..16 {
            let light = (f64::from(x * 12) / 255.0).powf(2.2);
            let want = tint.map(|t| ((light * t).min(1.0).powf(1.0 / 2.2) * 255.0).round() as i32);
            assert!(near(eight(at(&shot, x, 2)), want, 1), "{x}: {:x} for {want:?}", at(&shot, x, 2));
            assert_eq!(at(&shot, x, 0), 0xff30_60c0, "the interface");
        }
    }
    // In HDR: white of 100 nits has less red and more blue than before.
    let white = texture(&gpu, &textures, 0x300, SIZE, 28, |_, _| 0xffff_ffff);
    let ten_bits = DXGI_FORMAT_R10G10B10A2_UNORM;
    let mut shown = |wanted: fn() -> Wanted| {
        pass.wanted = wanted;
        ten(at(&drawn(&gpu, &mut pass, SIZE, ten_bits, 100.0, &white, false, None), 3, 1))
    };
    let [plain, cool] = [shown(|| PLAIN), shown(|| Wanted { warmth: -1.0, ..PLAIN })];
    assert!(cool[0] < plain[0] - 10 && cool[2] > plain[2] + 10, "{plain:?} {cool:?}");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// Dark parts get lighter and bright ones do not, nor does the interface; in HDR dark pixels lift while black and >= 40 nits stay unchanged.
#[test]
fn dark_parts_of_the_picture_are_lifted() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [16, 4];
    let textures = Textures::new(&gpu.device).unwrap();
    let under = texture(&gpu, &textures, 0x100, SIZE, 28, |x: u32, _: u32| 0xff00_0000 | (x * 16) * 0x01_0101);
    let over = texture(&gpu, &textures, 0x200, SIZE, 28, |_, y| if y == 0 { 0xff00_0000 } else { 0 });
    let mut pass = Pass::new(&gpu.device).unwrap();
    pass.wanted = || Wanted { lift: 0.3, ..PLAIN };
    let shot = drawn(&gpu, &mut pass, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under, false, Some(&over));
    for x in 0..16 {
        let had = f64::from(x * 16) / 255.0;
        let want = (had + 0.3 * (1.0 - 2.0 * had).max(0.0).powi(2)) * 255.0;
        assert!(near(eight(at(&shot, x, 2)), [want.round() as i32; 3], 1), "{x}: {:x} for {want}", at(&shot, x, 2));
        assert_eq!(at(&shot, x, 0), 0xff00_0000, "the interface");
    }
    let mut plain = Pass::new(&gpu.device).unwrap();
    plain.wanted = || PLAIN;
    let ten_bits = DXGI_FORMAT_R10G10B10A2_UNORM;
    let [bright, want] = [&mut pass, &mut plain].map(|p| drawn(&gpu, p, SIZE, ten_bits, 100.0, &under, false, None));
    let chan = |word: u32| word & 0x3ff;
    // Pure black stays pure black; dark non-zero HDR pixels lift; bright pixels (x=12: (192/255)^2.2 * 100 ~ 53.5 nits >= 40 nits) stay unchanged.
    assert_eq!(at(&bright, 0, 2), at(&want, 0, 2), "black stays black in HDR");
    assert!(
        (1..6).any(|x| chan(at(&bright, x, 2)) > chan(at(&want, x, 2))),
        "dark HDR pixels are lifted"
    );
    assert_eq!(
        chan(at(&bright, 12, 2)),
        chan(at(&want, 12, 2)),
        "bright HDR pixels stay unchanged"
    );
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// The other way on an ordinary screen (`XIAOHU_NATIVE_SHADOW_LIFT_KEEPS_BLACK`): black and bright parts stay to the bit, and what is between them gets
/// lighter without passing what was lighter before. Without a lift, and in HDR, all is as the usual program draws it.
#[test]
fn dark_parts_can_be_lifted_with_black_left_black() {
    if !has_black() {
        return eprintln!("not all of shaders/screen_*texel_black.dxil were compiled: not tested");
    }
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [128, 4];
    let textures = Textures::new(&gpu.device).unwrap();
    let under = texture(&gpu, &textures, 0x100, SIZE, 28, |x: u32, _: u32| 0xff00_0000 | (x * 2) * 0x01_0101);
    let eight_bits = DXGI_FORMAT_R8G8B8A8_UNORM;
    let mut pass = Pass::new(&gpu.device).unwrap();
    pass.black = true;
    pass.wanted = || Wanted { lift: 0.3, ..PLAIN };
    let shot = drawn(&gpu, &mut pass, SIZE, eight_bits, 0.0, &under, false, None);
    let grey = |x: u32| at(&shot, x, 2) & 0xff;
    assert_eq!(grey(0), 0, "black");
    for x in 1..SIZE[0] {
        assert!(grey(x) >= grey(x - 1), "{x}: {} after {}", grey(x), grey(x - 1));
        // (124 of 255 is just over a fifth of white, as light.)
        assert!(if x >= 62 { grey(x) == x * 2 } else { grey(x) >= x * 2 }, "{x}: {}", grey(x));
    }
    // Two stops at the dark end: 20 of 255 becomes 20 * 4^(1/2.2).
    assert!(grey(10).abs_diff(38) <= 1, "{}", grey(10));
    let mut usual = Pass::new(&gpu.device).unwrap();
    usual.black = false;
    for (wanted, format, white) in [((|| PLAIN) as fn() -> Wanted, eight_bits, 0.0), (|| Wanted { lift: 0.3, ..PLAIN }, DXGI_FORMAT_R10G10B10A2_UNORM, 100.0)] {
        for sharp in [0.0, 0.5] {
            // (Nothing is sharpened in HDR.)
            if white > 0.0 && sharp > 0.0 {
                continue;
            }
            let [own, want] = [&mut pass, &mut usual].map(|p| {
                (p.wanted, p.sharp) = (wanted, sharp);
                drawn(&gpu, p, SIZE, format, white, &under, false, None)
            });
            let as_shown = if white > 0.0 { ten } else { eight };
            for x in 0..SIZE[0] {
                // (Of two programs that reckon alike the compiler may round one otherwise: a step at the most.)
                assert!(near(as_shown(at(&own, x, 2)), as_shown(at(&want, x, 2)), 1), "{x}, {white} nits, sharpened {sharp}: {:x} for {:x}", at(&own, x, 2), at(&want, x, 2));
            }
        }
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// On a screen in HDR: the engine's picture is made for it, the interface is not.
#[test]
fn an_interface_for_an_ordinary_screen_is_brought_to_a_bright_one() {
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [16, 4];
    const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R10G10B10A2_UNORM;
    let textures = Textures::new(&gpu.device).unwrap();
    let scene = |x: u32, y: u32| 3 << 30 | x * 60 | y * 200 << 10 | 700 << 20;
    // White, grey, colours; one that covers half of what is under it, one that is not there.
    let colours = [0xffff_ffffu32, 0xff80_8080, 0xff10_90e0, 0xffff_0000, 0x8040_2010, 0];
    let under = texture(&gpu, &textures, 0x100, SIZE, 24, scene);
    let over = texture(&gpu, &textures, 0x200, SIZE, 28, |x, _| *colours.get(x as usize).unwrap_or(&0));
    let mut pass = Pass::new(&gpu.device).unwrap();
    // SAFETY: a target of the test's with its view; lists run before anything goes.
    let mut drawn = |white: f32, under: &Tex, bright: bool, over: Option<&Tex>| unsafe {
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: SIZE[0].into(),
            Height: SIZE[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let device: ID3D12Device10 = gpu.device.cast().unwrap();
        let mut target: Option<ID3D12Resource> = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        device
            .CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_RENDER_TARGET, None, None, None, &mut target)
            .unwrap();
        let target = target.unwrap();
        let views = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() };
        let views: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&views).unwrap();
        let view = views.GetCPUDescriptorHandleForHeapStart();
        gpu.device.CreateRenderTargetView(&target, None, view);
        let mut read = None;
        gpu.run(|l| {
            let part = |t: &'static ID3D12Resource, format: u32, bright| Part { texture: t, format: DXGI_FORMAT(format as i32), bright };
            // (They outlive the call.)
            let lent = |t: &Tex| std::mem::transmute::<&ID3D12Resource, &'static ID3D12Resource>(&t.resource);
            let laid = Laid { under: part(lent(under), under.format, bright), over: over.map(|o| part(lent(o), o.format, false)), moved: None, white };
            pass.draw(&gpu.device, l, 0, view, Canvas::of(SIZE, None), SIZE, FORMAT, &laid, true).unwrap();
            barrier(l, &target, Use::Target, Use::CopiedFrom);
            read = Some(read_back(&gpu.device, l, &target).unwrap());
        });
        let (bytes, rows) = read.unwrap();
        Shot { size: SIZE, format: FORMAT, pitch: rows.RowPitch as usize, rows: mapped(&bytes).unwrap(), white }
    };
    // 100 nits are 0.50808 of the scale, in every colour.
    let shot = drawn(100.0, &under, true, Some(&over));
    assert_eq!(ten(at(&shot, 0, 0)), [520; 3], "white");
    // Seen as an ordinary screen shows it, the interface has its own colours again, and the picture is as it was where nothing covers it.
    let seen = plain_up_to(&shot, 1.0).unwrap();
    for (x, c) in colours.iter().enumerate().take(4) {
        let there = u32::from_le_bytes(seen[4 * x..4 * x + 4].try_into().unwrap());
        assert!(near(eight(there), eight(*c), 2), "{x}: {there:x} for {c:x}");
    }
    for y in 0..4 {
        assert_eq!(at(&shot, 5, y) & 0x3fff_ffff, scene(5, y) & 0x3fff_ffff);
        assert_eq!(at(&shot, 15, y) & 0x3fff_ffff, scene(15, y) & 0x3fff_ffff);
    }
    // Half a colour over half of what is under it: what it would be alone, as much of it as covers.
    let nits = |c: f64| {
        let p = (c / 10000.0).powf(0.1593017578125);
        ((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p)).powf(78.84375)
    };
    let covers = 128.0 / 255.0;
    let l = [0x10, 0x20, 0x40].map(|c| (f64::from(c) / 128.0).powf(2.2));
    let wide = [[0.6274039, 0.3292830, 0.0433131], [0.0690973, 0.9195404, 0.0113623], [0.0163914, 0.0880133, 0.8955953]]
        .map(|m| m.iter().zip(l).map(|(m, l)| m * l).sum::<f64>());
    let under_it = ten(scene(4, 2));
    let want: [i32; 3] =
        std::array::from_fn(|i| (nits(wide[i] * 100.0) * covers * 1023.0 + f64::from(under_it[i]) * (1.0 - covers)).round() as i32);
    assert!(near(ten(at(&shot, 4, 2)), want, 2), "{:?} for {want:?}", ten(at(&shot, 4, 2)));
    // A picture that is not made for such a screen (its menus while it starts) is brought there as well.
    let shot = drawn(100.0, &over, false, None);
    assert_eq!(ten(at(&shot, 0, 0)), [520; 3]);
    // And on an ordinary screen nothing is done to anything.
    let shot = drawn(0.0, &under, false, None);
    assert_eq!(at(&shot, 7, 3), scene(7, 3));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// The driver's own library makes pictures between ours and the window shows them all, in turn. Only with `XIAOHU_NATIVE_DLSSG=1` (the library stays for the
/// whole process), on a card that has it; `XIAOHU_NATIVE_DLSSG=neural`: of what neural rendering makes of ours; `XIAOHU_NATIVE_DLSSG=fsr`: by AMD's library, from
/// the folder `XIAOHU_NATIVE_FSR_PATH` names; `XIAOHU_NATIVE_DLSSG=xess`: by Intel's, from the folder `XIAOHU_NATIVE_XESS_PATH` names, at the window's own present.
#[test]
fn a_library_makes_pictures_between_those_of_a_window() {
    use super::super::{dlss, fsr, generate, neural, nvidia_files};
    let how = std::env::var("XIAOHU_NATIVE_DLSSG").unwrap_or_default();
    let (neural_too, amds) = (how == "neural", how == "fsr");
    let intels = how == "xess";
    if how != "1" && !neural_too && !amds && !intels {
        return;
    }
    const SIZE: [u32; 2] = [1280, 720];
    let gpu = Gpu::get().unwrap();
    if amds {
        fsr::install(&gpu.device);
        generate::ask_generator(Some(2));
    } else if intels {
        xess::install(&gpu.device);
        generate::ask_generator(Some(5));
    } else {
        println!("{:?}", dlss::prepare(&gpu.device, &nvidia_files::folders()));
    }
    neural::ask(neural_too);
    generate::ask(std::env::var("XIAOHU_NATIVE_DLSSG_EACH").ok().and_then(|n| n.parse().ok()).unwrap_or(1));
    let each = generate::wanted().unwrap();
    assert!(each > 0);
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let make = |object: usize, format, flags| textures.of(object, &[3, 0, 0, 0, SIZE[0], 0, SIZE[1], 1 | 1 << 16, format, 1, 0, 0, flags, 0]).unwrap();
    let (scene, over) = (0x100usize, 0x200usize);
    let _held = [make(scene, 24, 5), make(over, 28, 5)];
    let (depth, vectors) = (make(0x300, 40, 2), make(0x400, 34, 5));
    let show = |planes: &[Plane]| unsafe { screen.show(planes.len() as u32, planes.as_ptr()) };
    let planes = [plane(&scene, 0), plane(&over, 0)];
    for n in 0..40u64 {
        // (Now and then a tick's frame is never drawn, and a menu's have none.)
        if intels && !(20..30).contains(&n) {
            if n % 7 == 3 {
                super::super::reflex::a_tick(false);
            }
            super::super::reflex::a_tick(true);
        }
        // (Ten in the middle are a menu's.)
        if !(20..30).contains(&n) {
            let mut inputs = None;
            gpu.run(|l| inputs = generate::copied(l, &depth, &vectors, generate::tests::SAID_LARGE));
            let mut inputs = inputs.unwrap_or_else(|| panic!("{:?}", generate::wanted()));
            inputs.view = Some(generate::tests::view_at(n as f32 * 0.1));
            if neural_too {
                let mut same = None;
                gpu.run(|l| same = neural::copied(l, &depth, &vectors, generate::tests::SAID_LARGE, Some(&inputs.copies)));
                neural::recorded(1 << 40 | n, same.unwrap());
                neural::ran(1 << 40 | n);
            }
            generate::recorded(1 << 40 | n, inputs);
            generate::ran(1 << 40 | n);
        }
        show(&planes);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let shown = frames::with_generated();
    if intels {
        let s = lock(&screen.0);
        println!("{} of the engine's, {shown:?} shown in the last second; {:?}; {:?}; {}", s.shown, s.whys, s.chain.as_ref().and_then(|c| c.intel.as_ref()).map(xess::Proxy::line), generate::status());
        assert!(s.shown == 40 && s.whys.is_empty() && s.chain.as_ref().is_some_and(|c| c.intel.is_some()), "{:?}", s.whys);
        drop(s);
        let told = super::super::reflex::line();
        println!("{told:?}");
        assert!(told.is_some_and(|l| l.starts_with("XeLL: ") && l.ends_with("; 0 calls refused")));
        // Another one is chosen, and it again: the window's buffers are made anew each time.
        for who in [2, 5, 2, 5] {
            generate::ask_generator(Some(who));
            (0..3).for_each(|_| show(&planes));
            assert_eq!(lock(&screen.0).chain.as_ref().is_some_and(|c| c.intel.is_some()), who == 5);
        }
        // A wider window: black beside the picture, in buffers of another size.
        generate::ask_generator(Some(5));
        lock(&screen.0).inside = Some([1720, 720]);
        for n in 0..12u64 {
            let mut inputs = None;
            gpu.run(|l| inputs = generate::copied(l, &depth, &vectors, generate::tests::SAID_LARGE));
            let mut inputs = inputs.unwrap_or_else(|| panic!("{:?}", generate::wanted()));
            inputs.view = Some(generate::tests::view_at(n as f32 * 0.1));
            generate::recorded(2 << 40 | n, inputs);
            generate::ran(2 << 40 | n);
            show(&planes);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let s = lock(&screen.0);
        let line = s.chain.as_ref().and_then(|c| c.intel.as_ref()).map(xess::Proxy::line);
        println!("with black beside it: {line:?}; {:?}", s.whys);
        drop(s);
        generate::ask(0);
        (0..3).for_each(|_| show(&planes));
        let s = lock(&screen.0);
        assert!(s.whys.is_empty() && s.chain.as_ref().is_some_and(|c| c.intel.is_none()), "{:?}", s.whys);
        drop(s);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
        return;
    }
    let s = lock(&screen.0);
    println!("{} of the engine's, {} made, {shown:?} shown in the last second; {:?}", s.shown, s.generated.made(), s.whys);
    // The first of all and the first after the menu have nothing before them.
    assert_eq!((s.shown, s.generated.made()), (40, 28 * u64::from(each)), "{:?}", s.whys);
    assert!(s.whys.is_empty(), "{:?}", s.whys);
    drop(s);
    if neural_too {
        assert_eq!(neural::tests::state(), ("it works on the picture as shown".to_owned(), 30));
        neural::ask(false);
    }
    println!("{}", generate::status());
    // Off: all of it goes, and frames are shown as they are.
    generate::ask(0);
    show(&planes);
    assert_eq!(lock(&screen.0).generated.made(), 28 * u64::from(each));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A card that has all it can do, with the processor two frames ahead of it as the engine is: the pictures between two frames come in even steps all the
/// same. `XIAOHU_NATIVE_DLSSG_EACH`: so many to a frame; `XIAOHU_NATIVE_DLSSG_LOAD`: milliseconds of the card's to a frame; `XIAOHU_NATIVE_DLSSG_LONG`: half of them are
/// programs that take so many milliseconds in one piece, as large effects do.
#[test]
#[ignore = "keeps the card busy for some seconds, on one with DLSS frame generation: by name, alone"]
fn generated_pictures_come_evenly_on_a_busy_card() {
    use super::super::{dlss, nvidia_files};
    let number = |name: &str, or: u32| std::env::var(name).ok().and_then(|n| n.parse().ok()).unwrap_or(or);
    let (each, load) = (number("XIAOHU_NATIVE_DLSSG_EACH", 1), f64::from(number("XIAOHU_NATIVE_DLSSG_LOAD", 26)));
    const AHEAD: usize = 2;
    const LISTS: usize = AHEAD + 2;
    let gpu = Gpu::get().unwrap();
    println!("{:?}", dlss::prepare(&gpu.device, &nvidia_files::folders()));
    generate::ask(each);
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let make = |object: usize, size: [u32; 2], format, flags| textures.of(object, &[3, 0, 0, 0, size[0], 0, size[1], 1 | 1 << 16, format, 1, 0, 0, flags, 0]).unwrap();
    let (scene, over) = (0x100usize, 0x200usize);
    let _held = [make(scene, [1920, 1080], 28, 5), make(over, [1920, 1080], 28, 5)];
    let (depth, vectors) = (make(0x300, [1280, 720], 40, 2), make(0x400, [1280, 720], 34, 5));
    // The work: copies in the card's own memory, as many as take so long.
    const BYTES: u64 = 64 << 20;
    let [from, to] = [0; 2].map(|_| committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, BYTES, D3D12_RESOURCE_FLAG_NONE));
    let works = |l: &ID3D12GraphicsCommandList7, times: u32| {
        // SAFETY: copies inside both buffers, which live longer than the card has them.
        (0..times).for_each(|_| unsafe { l.CopyBufferRegion(&to, 0, &from, 0, BYTES) });
    };
    let mut takes = 0.0;
    for _ in 0..3 {
        let began = Instant::now();
        gpu.run(|l| works(l, 100));
        takes = began.elapsed().as_secs_f64() * 10.0;
    }
    let long = f64::from(number("XIAOHU_NATIVE_DLSSG_LONG", 5));
    let slow = (long > 0.0).then(|| Slow::new(&gpu, long)).flatten();
    let pieces = if slow.is_some() { (load / 2.0 / long).round().max(1.0) as u32 } else { 0 };
    let times = ((load - f64::from(pieces) * long) / takes).round().max(1.0) as u32;
    // SAFETY: plain creations.
    let (fence, lists): (ID3D12Fence, Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList7)>) = unsafe {
        let list = |_| {
            let a: ID3D12CommandAllocator = gpu.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let l: ID3D12GraphicsCommandList = gpu.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
            l.Close().unwrap();
            (a, l.cast().unwrap())
        };
        (gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap(), (0..LISTS).map(list).collect())
    };
    let began = Instant::now();
    const FRAMES: u64 = 200;
    for n in 0..FRAMES {
        // SAFETY: lists of ours, begun again once the card is through with them.
        let inputs = unsafe {
            if n >= AHEAD as u64 {
                fence.SetEventOnCompletion(n + 1 - AHEAD as u64, Default::default()).unwrap();
            }
            let (a, l) = &lists[n as usize % LISTS];
            a.Reset().unwrap();
            l.Reset(a, None).unwrap();
            works(l, times);
            (0..pieces).for_each(|_| slow.iter().for_each(|s| s.record(l)));
            let inputs = generate::copied(l, &depth, &vectors, generate::tests::SAID_LARGE);
            l.Close().unwrap();
            gpu.queue.ExecuteCommandLists(&[Some(l.cast().unwrap())]);
            gpu.queue.Signal(&fence, n + 1).unwrap();
            inputs
        };
        if let Some(mut inputs) = inputs {
            inputs.view = Some(generate::tests::view_at(n as f32 * 0.1));
            generate::recorded(1 << 40 | n, inputs);
            generate::ran(1 << 40 | n);
        }
        let planes = [plane(&scene, 0), plane(&over, 0)];
        // SAFETY: pictures of the test's, there for the call.
        unsafe { screen.show(2, planes.as_ptr()) };
    }
    let took = began.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;
    // (The card may still be at the last of the lists, which go away with this function.)
    // SAFETY: a fence of ours. (Without an event the call itself waits.)
    unsafe { fence.SetEventOnCompletion(FRAMES, Default::default()) }.unwrap();
    let s = lock(&screen.0);
    let mut gaps = s.generated.gaps();
    assert!(!gaps.is_empty(), "no pictures were made: {:?}", generate::status());
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    let close = gaps.iter().filter(|&&gap| gap < mean / 2.0).count() * 100 / gaps.len();
    gaps.sort_by(f64::total_cmp);
    let at = |part: usize| gaps[(gaps.len() - 1) * part / 100];
    println!(
        "{}x, {times} copies of {takes:.3} ms, a frame every {took:.1} ms: {} pictures {mean:.1} ms apart, 10 % after less than {:.1}, half after {:.1}, 10 % after more than {:.1}, {close} of 100 too close; {} made; {:?}",
        each + 1, gaps.len(), at(10), at(50), at(90), s.generated.made(), s.whys
    );
    println!("{pieces} pieces of {long} ms; the card was late with {}", s.generated.late());
    let said = gpu.complaints();
    assert!(s.whys.is_empty() && said.is_empty(), "{}", said.join(" | "));
    // (Half of them, when they went to the card behind the engine's lists; a fifth at 6x, when they were drawn as late as they were shown.)
    assert!(close <= 10 && gaps.len() as f64 > 0.8 * s.generated.made() as f64, "{close} of 100");
}

/// One long piece of work for the card.
struct Slow {
    signature: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    into: ID3D12Resource,
    rounds: u32,
}

impl Slow {
    const GROUPS: u32 = 2048;

    /// One that takes `ms`; nothing without a compiler here.
    fn new(gpu: &Gpu, ms: f64) -> Option<Slow> {
        let code = super::super::pipelines::tests::compiled(
            "cs_6_0",
            "[RootSignature(\"UAV(u0), RootConstants(num32BitConstants=1, b0)\")] [numthreads(64, 1, 1)]
            void main(uint3 at : SV_DispatchThreadID) { float x = at.x; for (uint n = 0; n < rounds; ++n) x = sin(x) * 1.7 + n; to.Store(at.x * 4, asuint(x)); }"
                .replacen("[Root", "RWByteAddressBuffer to : register(u0); cbuffer C : register(b0) { uint rounds; }; [Root", 1)
                .as_str(),
        )?;
        let into = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, u64::from(Self::GROUPS) * 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        // SAFETY: plain creations; the program holds its own signature, and lives for the calls.
        let mut slow = unsafe {
            let signature = gpu.device.CreateRootSignature(0, &code).unwrap();
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC { CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() }, ..Default::default() };
            Slow { signature, pipeline: gpu.device.CreateComputePipelineState(&desc).unwrap(), into, rounds: 1000 }
        };
        // (The card needs a moment until it runs at its full clock.)
        for _ in 0..6 {
            let began = Instant::now();
            gpu.run(|l| (0..8).for_each(|_| slow.record(l)));
            let took = began.elapsed().as_secs_f64() * 1000.0 / 8.0;
            slow.rounds = (f64::from(slow.rounds) * (ms / took).clamp(0.1, 10.0)).round().max(1.0) as u32;
        }
        Some(slow)
    }

    fn record(&self, l: &ID3D12GraphicsCommandList7) {
        // SAFETY: an open list; all of it lives longer than the card has it.
        unsafe {
            l.SetComputeRootSignature(&self.signature);
            l.SetPipelineState(&self.pipeline);
            l.SetComputeRootUnorderedAccessView(0, self.into.GetGPUVirtualAddress());
            l.SetComputeRoot32BitConstant(1, self.rounds, 0);
            l.Dispatch(Self::GROUPS, 1, 1);
            l.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
        }
    }
}

/// Streamline itself, on a window nobody sees: it makes pictures at our presents, stops and begins again, takes buffers of another size, and once it is
/// left alone the same window shows pictures without it, and our own generator goes on. It stays for the whole process, so this runs by itself:
/// `XIAOHU_NATIVE_STREAMLINE_DIR` and `XIAOHU_NATIVE_DLSS_PATH` name the folder with its files, on a card with DLSS frame generation, and
/// `XIAOHU_NATIVE_FG_BACKEND=streamline` chooses it.
#[test]
#[ignore = "loads NVIDIA's Streamline into the process: by name, alone"]
fn streamline_makes_pictures_and_leaves_the_window_to_ours() {
    use super::super::{dlss, nvidia_files};
    xiaohu_native_core::logging::init();
    // SAFETY: plain questions.
    let card = unsafe { CreateDXGIFactory1::<IDXGIFactory1>().unwrap().EnumAdapters1(0).unwrap().GetDesc1().unwrap() };
    let name = String::from_utf16_lossy(&card.Description).trim_end_matches('\0').to_owned();
    generate::ask(1);
    streamline::tests::in_front();
    streamline::before_device(&card, &name);
    println!("{name}: {}", streamline::status());
    let mut gpu = Gpu::get().unwrap();
    gpu.queue = streamline::device_made(&gpu.device).expect("Streamline's queue");
    // (As at a start: our own NGX comes after its.)
    println!("{:?}", dlss::prepare(&gpu.device, &nvidia_files::folders()));
    let textures = Arc::new(Textures::new(&gpu.device).unwrap());
    let screen = Screen::new(&gpu.device, gpu.queue.clone(), textures.clone(), Box::new(Never), hidden, |_| Vec::new()).unwrap();
    let make = |object: usize, size: [u32; 2], format, flags| textures.of(object, &[3, 0, 0, 0, size[0], 0, size[1], 1 | 1 << 16, format, 1, 0, 0, flags, 0]).unwrap();
    let (scene, over, large) = (0x100usize, 0x200usize, 0x500usize);
    let _held = [make(scene, [1280, 720], 24, 5), make(over, [1280, 720], 28, 5), make(large, [1920, 1080], 24, 5)];
    let (depth, vectors) = (make(0x300, [1280, 720], 40, 2), make(0x400, [1280, 720], 34, 5));
    let mut n = 0u64;
    // How many of so many presents generated.
    let mut goes = |of: &usize, times: u32, world: bool| {
        (0..times).filter(|_| {
            if world {
                let mut inputs = None;
                gpu.run(|l| inputs = generate::copied(l, &depth, &vectors, generate::tests::SAID_LARGE));
                if let Some(mut inputs) = inputs {
                    inputs.view = Some(generate::tests::view_at(n as f32 * 0.1));
                    generate::recorded(1 << 40 | n, inputs);
                    generate::ran(1 << 40 | n);
                }
            }
            n += 1;
            let planes = [plane(of, 0), plane(&over, 0)];
            // SAFETY: pictures of the test's, there for the call.
            unsafe { screen.show(2, planes.as_ptr()) };
            std::thread::sleep(std::time::Duration::from_millis(10));
            streamline::on()
        })
        .count()
    };
    let world = goes(&scene, 70, true);
    println!("in the world: {world} of 70; {:?}; {:?}", streamline::line(), streamline::does());
    let menu = goes(&scene, 5, false);
    generate::ask(0);
    let off = goes(&scene, 5, true);
    generate::ask(1);
    let larger = goes(&large, 20, true);
    println!("menu {menu}, off {off}, larger {larger}; {:?}", streamline::line());
    // A window of another shape: black above and below the picture, then beside it, then none.
    let mut barred = [[1280, 800], [1600, 720], [1280, 720]].map(|inside| {
        lock(&screen.0).inside = Some(inside);
        let on = goes(&scene, 80, true);
        println!("in a window of {inside:?}: {on} of 80; {:?}; {}", streamline::line(), streamline::status());
        on
    });
    barred.sort_unstable();
    let state = || {
        let s = lock(&screen.0);
        (s.chain.as_ref().map(|c| (c.through, c.buffers)), s.generated.made(), s.whys.clone())
    };
    let through = state();
    streamline::retire("the test says so");
    let after = goes(&scene, 20, true);
    let own = state();
    println!("through {through:?}, after it {after}, ours {own:?}, our own way: {:?}", generate::wanted());
    let said = gpu.complaints();
    assert_eq!((through.0, menu, off, after), (Some((true, streamline::BUFFERS)), 0, 0, 0));
    assert!(world >= 60 && larger >= 15 && barred[0] >= 70, "{world} {larger} {barred:?}");
    assert_eq!(own.0, Some((false, BUFFERS)));
    assert!(own.1 > 0 || generate::wanted().is_err(), "ours makes them");
    assert!(own.2.is_empty() && said.is_empty(), "{:?} {}", own.2, said.join(" | "));
}

/// Whoever shows pictures ends the game when the card's device is gone, and only then. (In a process of its own, which ends by it, and on Windows' own
/// software card.)
#[test]
fn the_game_ends_when_the_device_is_gone() {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
    const CHILD: &str = "XIAOHU_NATIVE_TEST_GONE";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let ended = std::process::Command::new(std::env::current_exe().unwrap()).args([&name, "--exact", "--nocapture"]).env(CHILD, "1").output().unwrap();
        let said = String::from_utf8_lossy(&ended.stdout);
        assert!(said.contains("there: goes on") && !said.contains("gone: goes on"), "{said}");
        assert_eq!(ended.status.code(), Some(0x887A_0005_u32 as i32), "{said}");
        return;
    }
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain creations.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let soft: IDXGIAdapter = factory.EnumWarpAdapter().unwrap();
        D3D12CreateDevice(&soft, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
    }
    let device = device.unwrap();
    ends_if_gone(&device, "a test's failure");
    let mut air = Air::new(&device).unwrap();
    assert!(crate::render::crash::here().is_ok());
    println!("there: goes on");
    // SAFETY: a device of this process alone, which has no other use for it.
    unsafe { device.cast::<ID3D12Device5>().unwrap().RemoveDevice() };
    // (No list is begun for a present, and no library is called: `stops` is what the thread says that finds the card gone.)
    crate::render::crash::stops();
    assert_eq!((air.open(&device).err().as_deref(), crate::render::crash::here()), (Some("the card is gone"), Err("the card is gone".into())));
    ends_if_gone(&device, "a test's failure");
    println!("gone: goes on");
}

/// Sky and water by day were one white in the file, though the screen showed them.
#[test]
fn a_bright_picture_keeps_what_is_above_white() {
    let code = |nits: f64| {
        let p = (nits / 10000.0f64).powf(0.1593017578125);
        ((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p)).powf(78.84375)
    };
    let grey = |nits: f64, top: f64| dimmed([code(nits); 3], 100.0, top)[1];
    // (Nothing above white: every one as it is.)
    assert!((grey(100.0, 1.0) - 1.0).abs() < 1e-3 && (grey(300.0, 1.0) - 1.0).abs() < 1e-9);
    // Up to half of white nothing changes, above it brighter stays brighter, and the brightest is white.
    assert!((grey(40.0, 4.0) - grey(40.0, 1.0)).abs() < 1e-9);
    let steps = [50.0, 100.0, 200.0, 300.0, 400.0].map(|nits| grey(nits, 4.0));
    assert!(steps.windows(2).all(|s| s[1] > s[0] + 0.02), "{steps:?}");
    assert!((steps[4] - 1.0).abs() < 1e-3, "{steps:?}");
    // How bright it gets: a tenth of the picture is at four times white; a single texel does not count.
    let shot = |bright: usize| {
        let word = |nits: f64| (0..3).fold(0u32, |w, i| w | ((code(nits) * 1023.0).round() as u32) << (10 * i));
        let rows = (0..34_000).flat_map(|i| word(if i < bright { 400.0 } else { 20.0 }).to_le_bytes()).collect();
        Shot { size: [340, 100], format: DXGI_FORMAT_R10G10B10A2_UNORM, pitch: 4 * 340, rows, white: 100.0 }
    };
    assert!((brightest(&shot(3_400)) - 4.0).abs() < 0.1, "{}", brightest(&shot(3_400)));
    assert_eq!(brightest(&shot(1)), 1.0);
    assert_eq!(brightest(&Shot { white: 0.0, ..shot(3_400) }), 1.0);
}

/// `XIAOHU_NATIVE_DEBAND=1` is off by default, uses its own ordinary and sharpened `DEBAND=1` shaders with static `±1`-step triangular dither on
/// 8- and 10-bit output, keeps pure black and pure white untouched, leaves the interface untouched, skips when `skip_dither` is set, and falls back
/// to today's shaders on `BLACK`, `CRISP`, `GRADE`, `MOVED`, and full-float targets.
#[test]
fn deband_is_off_by_default_and_dithers_within_one_step_preserving_black_white_and_ui() {
    assert!(has_deband(), "shaders/screen_*texel_deband.dxil must be compiled");
    if std::env::var_os("XIAOHU_NATIVE_DEBAND").is_none() {
        assert!(!debands());
    }
    assert!(deband_format(DXGI_FORMAT_R8G8B8A8_UNORM));
    assert!(deband_format(DXGI_FORMAT_B8G8R8A8_UNORM));
    assert!(deband_format(DXGI_FORMAT_R10G10B10A2_UNORM));
    assert!(!deband_format(DXGI_FORMAT_R16G16B16A16_FLOAT));
    let Some(gpu) = Gpu::get() else { return };
    const SIZE: [u32; 2] = [32, 16];
    let textures = Textures::new(&gpu.device).unwrap();
    // 8-bit SDR: rows 0..4 pure black, 4..8 pure white, 8..16 mid-grey (128); opaque interface on x == 0.
    let under_sdr = texture(&gpu, &textures, 0x9700, SIZE, 28, |_, y| match y {
        0..4 => 0xff00_0000,
        4..8 => 0xffff_ffff,
        _ => 0xff80_8080,
    });
    let over_sdr = texture(&gpu, &textures, 0x9701, SIZE, 28, |x, _| if x == 0 { 0xff40_80c0 } else { 0 });
    let mut pass_stock = Pass::new(&gpu.device).unwrap();
    pass_stock.wanted = || PLAIN;
    let mut pass_deband = Pass::new(&gpu.device).unwrap();
    pass_deband.wanted = || PLAIN;
    pass_deband.deband = true;

    let stock_sdr = drawn(&gpu, &mut pass_stock, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under_sdr, false, Some(&over_sdr));
    let deb_sdr = drawn(&gpu, &mut pass_deband, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under_sdr, false, Some(&over_sdr));
    let deb_sdr2 = drawn(&gpu, &mut pass_deband, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under_sdr, false, Some(&over_sdr));
    let (mut lo, mut hi) = (0usize, 0usize);
    for y in 0..SIZE[1] {
        // Opaque interface at x == 0 is laid after dither and must stay untouched.
        assert_eq!(at(&deb_sdr, 0, y), at(&stock_sdr, 0, y), "interface at (0,{y})");
        for x in 1..SIZE[0] {
            // Static: two draws produce identical bits.
            assert_eq!(at(&deb_sdr, x, y), at(&deb_sdr2, x, y), "static at ({x},{y})");
            let rgb = eight(at(&deb_sdr, x, y));
            match y {
                0..4 => assert_eq!(rgb, [0, 0, 0], "black at ({x},{y})"),
                4..8 => assert_eq!(rgb, [255, 255, 255], "white at ({x},{y})"),
                _ => {
                    assert!(near(rgb, [128, 128, 128], 1), "within 1 step at ({x},{y}): {rgb:?}");
                    assert_eq!(rgb[0], rgb[1], "achromatic at ({x},{y})");
                    assert_eq!(rgb[1], rgb[2], "achromatic at ({x},{y})");
                    lo += usize::from(rgb[0] == 127);
                    hi += usize::from(rgb[0] == 129);
                }
            }
        }
    }
    assert!(lo > 0 && hi > 0, "expected both -1 and +1 steps on mid-grey: lo={lo} hi={hi}");

    // `skip_dither` falls back to stock for one draw alone (for captures, FG inputs, and resize fallbacks).
    pass_deband.skip_dither = true;
    let skipped = drawn(&gpu, &mut pass_deband, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under_sdr, false, Some(&over_sdr));
    for y in 0..SIZE[1] {
        for x in 0..SIZE[0] {
            assert_eq!(at(&skipped, x, y), at(&stock_sdr, x, y), "skip_dither at ({x},{y})");
        }
    }
    let after_skip = drawn(&gpu, &mut pass_deband, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under_sdr, false, Some(&over_sdr));
    for y in 0..SIZE[1] {
        for x in 0..SIZE[0] {
            assert_eq!(at(&after_skip, x, y), at(&deb_sdr, x, y), "skip_dither resets at ({x},{y})");
        }
    }

    // Sharpened deband path (`SHARP_DEBAND`): black and white stay exact, mid-grey stays within 1 step.
    pass_deband.sharp = 0.5;
    let deb_sharp = drawn(&gpu, &mut pass_deband, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under_sdr, false, Some(&over_sdr));
    for x in 1..SIZE[0] {
        assert_eq!(eight(at(&deb_sharp, x, 1)), [0, 0, 0], "sharp black at {x}");
        assert_eq!(eight(at(&deb_sharp, x, 5)), [255, 255, 255], "sharp white at {x}");
        assert!(near(eight(at(&deb_sharp, x, 12)), [128, 128, 128], 1), "sharp mid at {x}");
    }

    // 10-bit HDR (`TEN_BITS`): black (0), white (1023), and mid PQ (512).
    let pack10 = |v: u32| (3 << 30) | v | (v << 10) | (v << 20);
    let under_hdr = texture(&gpu, &textures, 0x9702, SIZE, 24, |_, y| match y {
        0..4 => pack10(0),
        4..8 => pack10(1023),
        _ => pack10(512),
    });
    let deb_hdr = drawn(&gpu, &mut pass_deband, SIZE, DXGI_FORMAT_R10G10B10A2_UNORM, 150.0, &under_hdr, true, None);
    let (mut hlo, mut hhi) = (0usize, 0usize);
    for y in 0..SIZE[1] {
        for x in 0..SIZE[0] {
            let rgb = ten(at(&deb_hdr, x, y));
            match y {
                0..4 => assert_eq!(rgb, [0, 0, 0], "HDR black at ({x},{y})"),
                4..8 => assert_eq!(rgb, [1023, 1023, 1023], "HDR white at ({x},{y})"),
                _ => {
                    assert!(near(rgb, [512, 512, 512], 1), "HDR mid at ({x},{y}): {rgb:?}");
                    hlo += usize::from(rgb[0] == 511);
                    hhi += usize::from(rgb[0] == 513);
                }
            }
        }
    }
    assert!(hlo > 0 && hhi > 0, "expected both -1 and +1 steps on 10-bit HDR mid: hlo={hlo} hhi={hhi}");

    // Fallback when `black` / `crisp` / `grade` is active: matches today's shader bit-for-bit.
    let mut pass_black = Pass::new(&gpu.device).unwrap();
    pass_black.wanted = || PLAIN;
    pass_black.black = true;
    pass_black.deband = true;
    let black_shot = drawn(&gpu, &mut pass_black, SIZE, DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under_sdr, false, Some(&over_sdr));
    for y in 0..SIZE[1] {
        for x in 0..SIZE[0] {
            assert_eq!(at(&black_shot, x, y), at(&stock_sdr, x, y), "black fallback at ({x},{y})");
        }
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn async_capture_is_off_by_default_and_converts_rows_in_one_pass() {
    if std::env::var_os("XIAOHU_NATIVE_PC_CAPTURE_ASYNC").is_none() {
        assert!(!capture_async());
    }
    // Two rows of 2 pixels with 256-byte row pitch and an unpadded last row (as D3D12 readbacks are).
    let mut rows = vec![0u8; 256 + 8];
    rows[0..8].copy_from_slice(&[10, 20, 30, 255, 40, 50, 60, 255]);
    rows[256..264].copy_from_slice(&[70, 80, 90, 255, 100, 110, 120, 255]);
    assert_eq!(
        rgb_from_rows([2, 2], DXGI_FORMAT_R8G8B8A8_UNORM, 256, 0.0, &rows),
        Some(vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120])
    );
    assert_eq!(
        rgb_from_rows([2, 2], DXGI_FORMAT_B8G8R8A8_UNORM, 256, 0.0, &rows),
        Some(vec![30, 20, 10, 60, 50, 40, 90, 80, 70, 120, 110, 100])
    );
    // 10-bit SDR and HDR (white = 100 nits) match legacy plain() + RGB packing byte-for-byte.
    let w0: u32 = 1023 | (512 << 10) | (0 << 20);
    let w1: u32 = 0 | (1023 << 10) | (256 << 20);
    let hdr_rows: Vec<u8> = [w0, w1].into_iter().flat_map(u32::to_le_bytes).collect();
    for white in [0.0f32, 100.0f32] {
        let legacy: Vec<u8> = plain(&Shot { size: [2, 1], format: DXGI_FORMAT_R10G10B10A2_UNORM, pitch: 8, rows: hdr_rows.clone(), white })
            .unwrap()
            .chunks_exact(4)
            .flat_map(|t| [t[0], t[1], t[2]])
            .collect();
        assert_eq!(rgb_from_rows([2, 1], DXGI_FORMAT_R10G10B10A2_UNORM, 8, white, &hdr_rows), Some(legacy));
    }
    assert_eq!(rgb_from_rows([2, 2], DXGI_FORMAT_R8G8B8A8_UNORM, 256, 0.0, &rows[..256]), None);
    assert_eq!(rgb_from_rows([2, 1], DXGI_FORMAT_R16G16B16A16_FLOAT, 16, 0.0, &rows), None);
    assert_eq!(rgb_from_rows([2, 1], DXGI_FORMAT_R8G8B8A8_UNORM, 4, 0.0, &rows), None);
}

#[test]
fn async_capture_bounds_in_flight_slots() {
    let s1 = AsyncShotSlot::try_take().expect("first slot");
    let s2 = AsyncShotSlot::try_take().expect("second slot");
    assert!(AsyncShotSlot::try_take().is_none(), "third request falls back to sync");
    drop(s1);
    let s3 = AsyncShotSlot::try_take().expect("slot freed");
    drop((s2, s3));
}

/// With `XIAOHU_NATIVE_UI_CRISP=1` (`screen_*texel_crisp.dxil`), a 4K-to-1080p/1440p downscaled UI plane averages the whole pixel footprint (so thin
/// 1-texel prompt strokes never drop out), and HDR UI compositing blends in linear light while preserving additive glow hue instead of clipping to white.
#[test]
fn ui_crisp_filters_downscaled_prompts_and_keeps_hdr_glow_hue() {
    assert!(has_crisp(), "shaders/screen_*texel_crisp.dxil must be compiled");
    if std::env::var_os("XIAOHU_NATIVE_UI_CRISP").is_none() {
        assert!(!ui_crisp());
    }
    let Some(gpu) = Gpu::get() else { return };
    let textures = Textures::new(&gpu.device).unwrap();
    // 1. Thin 1-texel white horizontal & vertical strokes on a 2x-larger (64x32 -> 32x16, 4K->1080p ratio) MipLevels=1 UI plane.
    // On an odd texel column (x=17), a single bilinear tap at pixel center (x_dst=8 -> uv=8.5/32 -> texel 17.0, sampling 16.5 & 17.5)
    // vs pixel x_dst=8 at 1.5x (48x24 -> 32x16) aliases unevenly; at 2x (64x32 -> 32x16), a 1-texel white line at x=16, y=8..24
    // has center at 16.5 while pixel 8 center sits at 17.0 (boundary between 16 and 17), and a 1-texel line at x=18 (center 18.5)
    // with 1-tap at 4x (128x64 -> 32x16, ultrawide/HUD-scale 50%) is completely missed by 1-tap and preserved by 4-tap.
    let under_sdr = texture(&gpu, &textures, 0x9100, [32, 16], 28, |_, _| 0xff00_0000);
    // 1-texel white vertical stroke at x=32 of a 128x64 UI plane (simulating 4K UI at 50% / HUD scale downscale):
    // dst pixel 8 covers source texels 32..36; its center is at source x=34.0, so a 1-tap bilinear sample reads texels 33 & 34 (zero!).
    let over_4x = texture(&gpu, &textures, 0x9200, [128, 64], 28, |x, _| if x == 32 { 0xffff_ffff } else { 0 });
    let mut pass_stock = Pass::new(&gpu.device).unwrap();
    pass_stock.wanted = || PLAIN;
    let mut pass_crisp = Pass::new(&gpu.device).unwrap();
    pass_crisp.wanted = || PLAIN;
    pass_crisp.crisp = true;
    let shot_stock = drawn(&gpu, &mut pass_stock, [32, 16], DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under_sdr, false, Some(&over_4x));
    let shot_crisp = drawn(&gpu, &mut pass_crisp, [32, 16], DXGI_FORMAT_R8G8B8A8_UNORM, 0.0, &under_sdr, false, Some(&over_4x));
    assert_eq!(eight(at(&shot_stock, 8, 8))[0], 0, "1-tap drops thin stroke at outer quarter of pixel");
    assert!(eight(at(&shot_crisp, 8, 8))[0] > 40, "4-tap crisp preserves thin stroke: {:?}", eight(at(&shot_crisp, 8, 8)));

    // 2. HDR UI compositing (10-bit PQ, paper white = 200 nits):
    //    (a) 50% translucent white (128, 128, 128, 128) over dark 5-nit HDR scene: linear blend = 0.5*5 + 0.5*200 = 102.5 nits,
    //        whereas PQ-space blend crushes it to ~32 nits.
    //    (b) Premultiplied orange additive hold-ring glow (R=200, G=100, B=0, A=20) and pure additive (R=200, G=100, B=0, A=0):
    //        stock `brought()` divides by alpha (clamping R,G to 1.0 -> washed-out yellow/white, and deleting A=0 completely),
    //        while `over_hdr()` preserves the orange hue (R > 3*G, B near 0) in both cases.
    let pq_code = |nits: f64| -> u32 {
        let p = (nits / 10000.0f64).powf(0.1593017578125);
        let v = ((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p)).powf(78.84375);
        let c = (v * 1023.0).round() as u32;
        c | (c << 10) | (c << 20) | (3 << 30)
    };
    let dark_hdr = pq_code(5.0);
    let under_hdr = texture(&gpu, &textures, 0x9300, [16, 8], 24, |_, _| dark_hdr);
    let over_hdr = texture(&gpu, &textures, 0x9400, [16, 8], 28, |x, _| match x {
        0..4 => 0x8080_8080,  // 50% translucent white
        4..8 => 0x1400_64C8,  // premult orange glow with low alpha (R=200, G=100, B=0, A=20)
        8..12 => 0x0000_64C8, // pure additive orange glow (R=200, G=100, B=0, A=0)
        _ => 0,
    });
    let hdr_stock = drawn(&gpu, &mut pass_stock, [16, 8], DXGI_FORMAT_R10G10B10A2_UNORM, 200.0, &under_hdr, true, Some(&over_hdr));
    let hdr_crisp = drawn(&gpu, &mut pass_crisp, [16, 8], DXGI_FORMAT_R10G10B10A2_UNORM, 200.0, &under_hdr, true, Some(&over_hdr));
    let nits_at = |shot: &Shot, x: u32| -> [f64; 3] {
        let [r, g, b] = ten(at(shot, x, 4)).map(|v| f64::from(v) / 1023.0);
        [r, g, b].map(|c| {
            let p = c.powf(1.0 / 78.84375);
            10000.0 * ((p - 0.8359375).max(0.0) / (18.8515625 - 18.6875 * p)).powf(1.0 / 0.1593017578125)
        })
    };
    let mid_stock = nits_at(&hdr_stock, 2)[1];
    let mid_crisp = nits_at(&hdr_crisp, 2)[1];
    // Linear target ~102.5 nits; stock PQ-space blend drops to ~32 nits.
    assert!(mid_stock < 45.0, "stock PQ-space blend crushes mid-alpha: {mid_stock}");
    assert!((mid_crisp - 102.5).abs() < 6.0, "crisp blends in linear nits: {mid_crisp}");
    // Premultiplied orange glow (A=20): stock clips R & G to 1.0 (equal R and G in BT.709 -> yellow-white washout); crisp keeps R >> G.
    let glow_stock = nits_at(&hdr_stock, 6);
    let glow_crisp = nits_at(&hdr_crisp, 6);
    assert!(glow_crisp[0] > glow_crisp[1] * 2.0, "crisp preserves orange glow hue: {glow_crisp:?} (stock={glow_stock:?})");
    // Pure additive orange glow (A=0): stock deletes it completely (stays 5 nits); crisp adds the orange glow cleanly.
    let add_stock = nits_at(&hdr_stock, 10);
    let add_crisp = nits_at(&hdr_crisp, 10);
    assert!((add_stock[0] - 5.0).abs() < 1.0, "stock deletes A=0 additive glow: {add_stock:?}");
    assert!(add_crisp[0] > 80.0 && add_crisp[0] > add_crisp[1] * 2.0, "crisp preserves A=0 additive glow: {add_crisp:?}");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// Pre-laid ready pictures copied into the window buffer match today's direct draw pixel for pixel:
/// with interface, a panel, black bars at the sides, in SDR and HDR, and at 3x (three draws in one list, with RCAS sharpening).
#[test]
fn ready_pictures_match_drawn_pictures_bit_for_bit() {
    let Some(gpu) = Gpu::get() else { return };
    const PIC: [u32; 2] = [32, 16];
    const WIN: [u32; 2] = [48, 16];
    let canvas = Canvas::of(PIC, Some(WIN));
    assert_eq!(canvas.size, WIN, "side bars present");
    let textures = Textures::new(&gpu.device).unwrap();
    let pane = Arc::new(panel([10, 3], [8, 5], 1));
    let over = texture(&gpu, &textures, 0x9500, PIC, 28, |x, y| match (x, y) {
        (2..8, 2..6) => 0xff20_c040,
        (20..28, 10..14) => 0x8040_2080,
        _ => 0,
    });
    let make_win = |format: DXGI_FORMAT| unsafe {
        let desc = generate::plain(WIN, format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        let device: ID3D12Device10 = gpu.device.cast().unwrap();
        let mut buf: Option<ID3D12Resource> = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_PRESENT, None, None, None, &mut buf).unwrap();
        let buf = buf.unwrap();
        let views: ID3D12DescriptorHeap = gpu
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() })
            .unwrap();
        let view = views.GetCPUDescriptorHandleForHeapStart();
        gpu.device.CreateRenderTargetView(&buf, None, view);
        (buf, views, view)
    };
    let mut pass = Pass::new(&gpu.device).unwrap();
    pass.wanted = || PLAIN;
    let home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_PRESENT);
    // 2x SDR, 2x HDR (150 nits), and 3x SDR with RCAS sharpening (three distinct pictures laid in one command list).
    for (case_idx, (format, tex_fmt, bright, white, sharp, each)) in [
        (DXGI_FORMAT_R8G8B8A8_UNORM, 28u32, false, 0.0f32, 0.0f32, 1u32),
        (DXGI_FORMAT_R10G10B10A2_UNORM, 24u32, true, 150.0f32, 0.0f32, 1u32),
        (DXGI_FORMAT_R8G8B8A8_UNORM, 28u32, false, 0.0f32, 0.25f32, 2u32),
    ]
    .into_iter()
    .enumerate()
    {
        let count = each as usize + 1;
        let pics: Vec<Arc<Tex>> = (0..count)
            .map(|k| {
                let obj = 0x9600 + case_idx * 16 + k;
                texture(&gpu, &textures, obj, PIC, tex_fmt, |x, y| {
                    if tex_fmt == 24 {
                        3 << 30 | ((x * 24 + k as u32 * 90) & 1023) | (((y * 40 + 120) & 1023) << 10) | (500 << 20)
                    } else {
                        0xff00_0000 | ((x * 7 + k as u32 * 50) & 255) | (((y * 12 + k as u32 * 30) & 255) << 8) | ((120 + k as u32 * 40) << 16)
                    }
                })
            })
            .collect();
        let ready = generated::ReadySet::new(&gpu.device, WIN, format, each, 0, 0).unwrap();
        let (win_buf, _win_views, win_view) = make_win(format);
        let over_part = Some(Part { texture: &over.resource, format: DXGI_FORMAT_R8G8B8A8_UNORM, bright: false });
        // Way A: lay all `1 + each` pictures in ONE command list into `ready`, then copy each into `win_buf`.
        let mut sheets_ready = Vec::new();
        let sheet_ready = Sheet::of(&mut sheets_ready, &gpu.device, &pane, [0, 0], 0).unwrap();
        gpu.run(|l| {
            for (k, pic) in pics.iter().enumerate() {
                let laid = Laid { under: Part { texture: &pic.resource, format, bright }, over: over_part, moved: None, white };
                pass.sharp = sharp;
                // SAFETY: open list; all textures and sheets live until `gpu.run` finishes.
                unsafe {
                    target(l, &ready.pictures[k], true);
                    pass.draw(&gpu.device, l, pass_pair(0, k), ready.rtvs[k], canvas, PIC, format, &laid, k == each as usize).unwrap();
                    pass.lay(&gpu.device, l, format, &pane, sheet_ready, white).unwrap();
                    target(l, &ready.pictures[k], false);
                }
            }
        });
        let mut ready_shots = Vec::with_capacity(count);
        for k in 0..count {
            let mut read = None;
            gpu.run(|l| unsafe {
                copy_into(l, &ready.pictures[k], &win_buf);
                turn(l, &win_buf, home, Use::CopiedFrom.api());
                read = Some(read_back(&gpu.device, l, &win_buf).unwrap());
                barrier(l, &win_buf, Use::CopiedFrom, Use::Shown);
            });
            let (bytes, rows) = read.unwrap();
            ready_shots.push(Shot { size: WIN, format, pitch: rows.RowPitch as usize, rows: mapped(&bytes).unwrap(), white });
        }
        // Way B: direct draw + panel into `win_buf` for each picture, compared pixel-for-pixel.
        let mut sheets_direct = Vec::new();
        let sheet_direct = Sheet::of(&mut sheets_direct, &gpu.device, &pane, [0, 0], 1).unwrap();
        for (k, pic) in pics.iter().enumerate() {
            let laid = Laid { under: Part { texture: &pic.resource, format, bright }, over: over_part, moved: None, white };
            let mut read = None;
            pass.sharp = sharp;
            gpu.run(|l| unsafe {
                barrier(l, &win_buf, Use::Shown, Use::Target);
                pass.draw(&gpu.device, l, FRONT_PASS_PAIR as u32, win_view, canvas, PIC, format, &laid, true).unwrap();
                pass.lay(&gpu.device, l, format, &pane, sheet_direct, white).unwrap();
                barrier(l, &win_buf, Use::Target, Use::CopiedFrom);
                read = Some(read_back(&gpu.device, l, &win_buf).unwrap());
                barrier(l, &win_buf, Use::CopiedFrom, Use::Shown);
            });
            let (bytes, rows) = read.unwrap();
            let direct = Shot { size: WIN, format, pitch: rows.RowPitch as usize, rows: mapped(&bytes).unwrap(), white };
            for y in 0..WIN[1] {
                for x in 0..WIN[0] {
                    assert_eq!(at(&ready_shots[k], x, y), at(&direct, x, y), "case {case_idx} pic {k} at ({x},{y})");
                }
            }
        }
        if each == 2 {
            let (px, py) = (canvas.at[0] + 12, canvas.at[1] + 8);
            assert_ne!(at(&ready_shots[0], px, py), at(&ready_shots[1], px, py), "3x slots must not alias (0 vs 1)");
            assert_ne!(at(&ready_shots[1], px, py), at(&ready_shots[2], px, py), "3x slots must not alias (1 vs 2)");
        }
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}
