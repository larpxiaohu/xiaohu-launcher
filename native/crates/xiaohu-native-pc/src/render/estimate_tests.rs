//! The light estimate behind programs of the tests' that have the sums of the engine's.
use xiaohu_native_game::settings::Light;

use super::super::super::records;
use super::super::estimate::{ROLES, Role, Wanted, set};
use super::*;

const SCENE: u8 = 0;
const WRITTEN: u8 = 1;
const SIZE: u32 = 8;

const KEEPS: &str = "RWTexture2D<float3> o : register(u0, space2);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) { o[p] = float3(2, 1, 0.5); }";
const RESOLVES: &str = "RWTexture2D<uint> o : register(u0, space2); Texture2D<float> depth : register(t0, space2);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) { o[p] = depth[p] < 0 ? 1 : 0x12345678; }";
/// The same as a program of ours has it that takes the depth from the heap by its number: nothing of it is at a register.
const RESOLVES_BY_NUMBER: &str = "RWTexture2D<uint> o : register(u0, space2);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) { o[p] = 0x12345678; }";
/// Under the open sky: 6 from everywhere, five times what the surfaces send out. As the engine does it, a tenth of that comes to what its picture had, and that
/// is what we wrote there.
const RESOLVES_OPEN: &str = "RWTexture2D<uint> o : register(u0, space2); Texture2D<float> depth : register(t0, space2);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) {
        uint was = depth[p] < 0 ? 1 : o[p];
        uint m = uint(min(0.9 * float(was & 511) * exp2(float(was >> 27) - 24.0) + 0.6, 7.9) * 64.0 + 0.5);
        o[p] = (18u << 27) | (m << 18) | (m << 9) | m; }";
const MISSES: &str = "RWTexture2D<float3> o : register(u0, space2);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) { o[p] = 1; }";
const AIR: &str = "RWTexture3D<float3> o : register(u0, space2);
    [numthreads(8, 8, 8)] void main(uint3 p : SV_DispatchThreadID) { o[p] = 100; }";
/// The same as the engine has it: what is there already stays, and light is added.
const ADDS_LAMPS: &str = "RWTexture3D<float3> o : register(u0, space2);
    [numthreads(8, 8, 8)] void main(uint3 p : SV_DispatchThreadID) { o[p] = o[p] + 8; }";
/// The light of the probes is a sky's, 40 from everywhere, where WHERE says so, else nought; what is reflected of it is SHINE.
const GATHERS: &str = "RWTexture2D<uint> probes : register(u0, space2); RWTexture2D<float3> shine : register(u1, space2); Texture2D<float> depth : register(t0, space2);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) {
        probes[p] = depth[p] < 0 ? 1 : (WHERE) ? (22u << 27) | (160u << 18) | (160u << 9) | 160u : 0;
        shine[p] = SHINE; }";
const NOTHING: &str = "[numthreads(1, 1, 1)] void main() {}";
/// Draws nothing, but has the picture it reads.
const DRAWS_NOTHING: &str = "Texture2D<float4> colours : register(t0, space2);
    float4 main(float4 at : SV_Position) : SV_Target { if (colours[uint2(at.xy)].x < 2) discard; return 1; }";
const SHOWS: &str = "Texture2D<uint> whole : register(t0, space2); Texture2D<float4> flat : register(t1, space2); Texture3D<float4> deep : register(t2, space2);
    RWByteAddressBuffer o : register(u4, space1);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) {
        uint at = 64 * (p.y * 8 + p.x);
        o.Store(at, whole[p]); o.Store4(at + 16, asuint(flat[p])); o.Store4(at + 32, asuint(deep[uint3(p, 4)])); }";

fn shape(format: u32, flags: u32, deep: u32) -> [u32; 14] {
    [if deep > 1 { 4 } else { 3 }, 0, 0, 0, SIZE, 0, SIZE, deep | 1 << 16, format, 1, 0, 0, flags, 0]
}

/// A desk with a program of each role, and pictures for them.
struct Room {
    d: Desk,
    programs: Vec<usize>,
    /// Of the light's bits, the light, the reflections, the air, the depth: the objects.
    pictures: [usize; 5],
    /// The texel [`Room::shows`] looks at, down and across.
    middle: usize,
}
const LIGHT_BITS: usize = 0;
const KEPT: usize = 1;
const REFLECTED: usize = 2;
const DEEP: usize = 3;
const FAR: usize = 4;

impl Room {
    fn new(by_number: bool) -> Option<Room> {
        Room::lit(by_number, AIR)
    }

    /// `air`: the program that lights the air.
    fn lit(by_number: bool, air: &'static str) -> Option<Room> {
        Room::of(KEEPS, if by_number { RESOLVES_BY_NUMBER } else { RESOLVES }, by_number, false, air, NOTHING)
    }

    fn with(resolves: &str, by_number: bool, half: bool) -> Option<Room> {
        Room::of(KEEPS, resolves, by_number, half, AIR, NOTHING)
    }

    /// Where the probes have a sky's light, and how much is reflected of it.
    fn shining(place: &str, shine: &str) -> Option<Room> {
        Room::shining_by(KEEPS, place, shine)
    }

    /// The same with surfaces that send out what `keeps` says.
    fn shining_by(keeps: &str, place: &str, shine: &str) -> Option<Room> {
        Room::of(keeps, RESOLVES, false, false, AIR, &GATHERS.replace("WHERE", place).replace("SHINE", shine))
    }

    /// `keeps`: the program that says what the surfaces send out. With `half` the picture of the reflections is half as large as the others, as the engine's is.
    fn of(keeps: &str, resolves: &str, by_number: bool, half: bool, air: &str, gathers: &str) -> Option<Room> {
        Room::of_as(keeps, resolves, by_number, half, air, gathers, None)
    }

    fn of_as(keeps: &str, resolves: &str, by_number: bool, half: bool, air: &str, gathers: &str, resolves_sum: Option<u64>) -> Option<Room> {
        let sources = [keeps, resolves, MISSES, air, NOTHING, SHOWS, gathers].map(|s| ("cs_6_0", s)).into_iter().chain([("vs_6_0", PLACES), ("ps_6_0", DRAWS_NOTHING)]);
        let code: Vec<_> = sources.map_while(|(profile, s)| compiled(profile, s)).collect();
        let Ok([keeps, resolves, misses, air, nothing, shows, gathers, places, draws]) = <[Vec<u8>; 9]>::try_from(code) else { return None };
        let (scene, written) = (u32::from(SCENE), u32::from(WRITTEN));
        let of = |srvs, uavs| Data { srvs, uavs, ..Data::of(COMPUTE) };
        // (Beside the depth such a program names what it writes, and an entry that comes first and shows no depth.)
        let depth = |uavs| match by_number {
            true => Data { slot_views: vec![[scene, 0], [scene, 80], [written, 22]], ..of(vec![], uavs) },
            false => of(vec![[0, scene, 80, 2]], uavs),
        };
        let sums = |role| ROLES.iter().find(|r| r.1 == role).unwrap().0;
        let all = [
            (sums(Role::Keeps), of(vec![], vec![[0, written, 2, 2]]), keeps),
            (resolves_sum.unwrap_or_else(|| sums(Role::Resolves)), depth(vec![[0, written, 22, 2]]), resolves),
            (sums(Role::Misses), of(vec![], vec![[0, written, 13, 2]]), misses),
            (sums(Role::Air), of(vec![], vec![[0, written, 4, 4]]), air),
            (sums(Role::Measures), of(vec![], vec![]), nothing),
            (0x60, Data { roots: [vec![], vec![], vec![4]], ..of(vec![[0, scene, 0, 2], [1, scene, 1, 2], [2, scene, 2, 4]], vec![]) }, shows),
            (sums(Role::Gathers), of(vec![[0, scene, 80, 2]], vec![[0, written, 15, 2], [1, written, 12, 2]]), gathers),
        ];
        let mut objects: Vec<Object> = all.iter().map(|p| Object { programs: vec![(5, p.0)], parts: vec![] }).collect();
        let count = objects.len();
        let mut all: Vec<_> = all.into_iter().map(|(sum, data, code)| (sum, 3, 0, data.written(), code)).collect();
        let vertex = Data { words: vec![[0, u32::from(CONSTANTS), FROM_CONSTANTS, 1]], ..Data::of(VERTEX) };
        all.push((0x51, 1, 0, vertex.written(), places));
        for (role, entry) in [(Role::MirrorColours, 73), (Role::MirrorSky, 0)] {
            let sum = sums(role);
            all.push((sum, 2, 0, Data { srvs: vec![[0, scene, entry, 2]], ..Data::of(PIXEL) }.written(), draws.clone()));
            objects.push(drawing(3, sum, false));
        }
        let mut d = Desk::new("estimate", &all, &objects)?;
        d.r.estimate.without_rays.store(true, Relaxed);

        let mut shapes = [shape(42, UNORDERED, 1), shape(26, UNORDERED, 1), shape(26, UNORDERED, 1), shape(26, UNORDERED, 8), shape(40, DEPTH, 1)];
        if half {
            [4, 6].iter().for_each(|&side| shapes[REFLECTED][side] = SIZE / 2);
        }
        let mut pictures = shapes.map(|s| api::plain(s, 0));
        // (What clears look at is the engine's object.)
        let (far, api, _) = d.texture(40, DEPTH, 1, false, 0);
        pictures[FAR] = api;
        put(far + 0x12, 1u16);
        let words = |format: u32, deep: bool, unordered: bool| match (deep, unordered) {
            (false, false) => [format, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0],
            (true, false) => [format, 8, 0x1688, 0, 0, 1, 0, 0, 0, 0],
            (false, true) => [format, 4, 0, 0, 0, 0, 0, 0, 0, 0],
            (true, true) => [format, 8, 0, 0, 8, 0, 0, 0, 0, 0],
        };
        for (i, &object) in pictures.iter().enumerate() {
            let format = if i == FAR { 41 } else { shapes[i][8] };
            for unordered in [false, true].into_iter().take(if i == FAR { 1 } else { 2 }) {
                let slot = 40 + 2 * i as u32 + u32::from(unordered);
                put(d.record(slot), records::of_object(unordered, Name::of(object), Some(&words(format, i == DEEP, unordered)), 0).unwrap());
                // SAFETY: the record written above.
                unsafe { d.r.views.record(slot, d.record(slot) as u64) };
            }
            d.rec.first_use(object, [0xffff; 3], i != FAR);
        }
        // The bytes of two places' light.
        let bytes = api::buffer(RESULTS + 0x8000, 4096);
        put(d.record(60), records::of_object(true, Name::of(bytes), Some(&[39, 1, 0, 0, 28, 0, 0, 0, 1, 0]), 0).unwrap());
        // SAFETY: as above.
        unsafe { d.r.views.record(60, d.record(60) as u64) };

        let scene = d.layout(127, &[(4, 80), (4, 125), (6, 0), (8, 1), (10, 2)], &[], &[]);
        let written = d.layout(23, &[], &[(2, 22), (2, 15), (4, 2), (6, 12), (6, 13), (8, 4), (10, 3)], &[]);
        let programs = (1..=count)
            .map(|object| {
                let p = d.m.take(0x130);
                put(p + 0xe8, [scene, written]);
                put(p + 0x108, [SCENE, WRITTEN, 0xff, 0xff]);
                put(p + 0x112, [4u8, 1]);
                put(p + 0x120, object);
                p
            })
            .collect();
        for (slot, record) in [(4, 48), (6, 40), (8, 42), (10, 46)] {
            d.bind(0, slot, d.record(record));
        }
        for (slot, record) in [(2, 41), (4, 43), (6, 45), (8, 47), (10, 60)] {
            d.bind(1, slot, d.record(record));
        }
        d.set(Pipe::Compute.values().3, RESULTS);
        // All of the picture at one depth: 0.02 of it, five metres away.
        let tracker = d.m.take(0x200);
        put(tracker + 0x84, 0.02f32);
        let trackers = d.m.of([tracker, tracker]);
        put(d.r.engine.trackers, trackers);
        let deep = d.onto(far, pictures[FAR], true, None);
        d.set(at::DEPTH, deep);
        // SAFETY: the context's thread.
        unsafe { d.rec.clear(0, true, false) };
        d.rec.texture_barrier([4, 6], pictures[FAR], [u32::MAX, 0, 0, 0, 0, 0]);
        Some(Room { d, programs, pictures, middle: if half { 2 } else { 4 } })
    }

    fn run(&mut self, program: usize, first: u32) {
        self.d.set(Pipe::Compute.values().1, first);
        self.d.set(at::PROGRAM, self.programs[program]);
        self.d.raise(engine::table_bits(0) | engine::table_bits(1));
        // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread.
        unsafe { self.d.rec.dispatch([1, 1, 1], None) };
    }

    /// The light's bits, and the picture `of`, at a texel in the middle.
    fn shows(&mut self, of: usize) -> (u32, [f32; 3], [f32; 3]) {
        self.d.bind(0, 8, self.d.record(40 + 2 * of as u32));
        for p in &self.pictures[..FAR] {
            self.d.rec.texture_barrier([3, 6], *p, [u32::MAX, 0, 0, 0, 0, 0]);
        }
        self.run(5, 0);
        let all = self.d.results(64 * 16);
        for p in &self.pictures[..FAR] {
            self.d.rec.texture_barrier([6, 3], *p, [u32::MAX, 0, 0, 0, 0, 0]);
        }
        let at = &all[16 * (self.middle * 8 + self.middle)..];
        let three = |i: usize| std::array::from_fn(|c| f32::from_bits(at[i + c]));
        (at[0], three(4), three(8))
    }
}

/// A mirror's view: its mask is made from its colours, then its sky is drawn. What is in the picture of its light after that, in a row of it.
fn mirrored(room: &mut Room, colour: u32) -> Vec<u32> {
    let d = &mut room.d;
    let [colours, target] = [colour, 0].map(|_| api::plain(shape(28, TARGET, 1), 0));
    // (Both begin as what the engine clears them to.)
    let tracker = d.m.take(0x200);
    put(d.r.engine.trackers, d.m.of([tracker, tracker]));
    let onto = [colours, target].map(|o| d.onto(0, o, false, None));
    let texture = d.texture(28, TARGET, 1, false, 0).0;
    d.set(at::TARGET_COUNT, 1u32);
    d.set(at::DEPTH, 0usize);
    for (view, value) in [(onto[1], [0f32, 0.0, 0.0, 0.5]), (onto[0], [1.0, 0.5, 0.0, 1.0])] {
        put(view + 8, texture);
        put(tracker + 0x84, value);
        d.set(at::TARGETS, [view, 0]);
        d.raise(engine::TARGETS);
        // SAFETY: the context's thread, as all here.
        unsafe { d.rec.clear(1, false, false) };
    }
    for (slot, object, format) in [(70, colours, colour), (71, target, 28)] {
        put(d.record(slot), records::of_object(false, Name::of(object), Some(&[format, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0]), 0).unwrap());
        // SAFETY: the record written above.
        unsafe { d.r.views.record(slot, d.record(slot) as u64) };
    }
    let whole = [u32::MAX, 0, 0, 0, 0, 0];
    d.rec.texture_barrier([2, 6], colours, whole);

    let table = d.layout(74, &[(12, 73), (12, 0)], &[], &[]);
    let layout = d.m.take(0x90);
    put(layout + 0x30, table);
    put(layout + 0x50, [SCENE, 0xff, 0xff, 0xff]);
    put(layout + 0x56, [CONSTANTS, 2]);
    d.set(at::LAYOUT, layout);
    d.bind(0, 12, d.record(70));
    d.set(Pipe::Graphics.values().1, [0u32, 0.5f32.to_bits()]);
    d.set(at::TARGETS, [onto[1], 0]);
    d.set(at::VIEWPORT, [0f32, 0.0, 8.0, 8.0, 0.0, 1.0]);
    // The mirror takes the left half of its picture.
    d.set(at::SCISSOR, [0i32, 0, 4, 8]);
    d.set(at::TOPOLOGY, 4u8);
    d.write(HIGH, &[-1f32, 1.0, 3.0, 1.0, -1.0, -3.0].map(f32::to_bits));
    d.write(HIGH + 0x100, &[0; 16]);
    let buffers = [(HIGH, 3u32, 8u16), (HIGH + 0x100, 3, 16)].map(|(address, count, stride)| {
        let o = d.m.take(0x40);
        put(o + 0x38, address);
        put(o + 8, count);
        put(o + 0xc, stride);
        o
    });
    d.set(at::VERTEX, buffers);
    d.set(at::VERTEX_COUNT, 2u32);
    d.set(at::VERTEX_PLACE, [8u64, 16]);
    for object in [8usize, 9] {
        let p = d.m.take(0x40);
        put(p + 0x1d, 0x80u8);
        put(p + 0x38, object);
        d.set(at::PIPELINE, p);
        d.raise(engine::PIPELINE | engine::TARGETS | engine::table_bits(0));
        // SAFETY: the context is as the engine leaves it before a draw.
        unsafe { d.rec.draw(Work::Vertices { count: 3, instances: 1, first: 0 }) };
    }
    d.rec.texture_barrier([2, 6], target, whole);
    d.bind(0, 8, d.record(71));
    room.run(5, 0);
    let all = room.d.results(64 * 16);
    (0..8).map(|x| std::array::from_fn::<_, 4, _>(|c| ((f32::from_bits(all[16 * (3 * 8 + x) + 4 + c]) * 255.0).round() as u32) << (8 * c)).iter().sum()).collect()
}

/// The light in R9G9B9E5.
fn unpacked(v: u32) -> [f32; 3] {
    let by = ((v >> 27) as f32 - 24.0).exp2();
    [0, 9, 18].map(|at| (v >> at & 511) as f32 * by)
}

const USUAL: Wanted = Wanted { share: 0.8, neutral: 0.0, reflections: 0.0, air: 1.0, mirror: 1.0 };

fn choose(w: Wanted) {
    let of = [(Light::Estimate, w.share), (Light::Neutral, w.neutral), (Light::Reflections, w.reflections), (Light::Air, w.air), (Light::Mirror, w.mirror)];
    of.into_iter().for_each(|(l, v)| set(l, Some(v.into())));
}

/// This one is there by itself, so its programs have to be: an empty file would only make the fault come back, and nobody would have seen why.
#[test]
fn the_programs_for_shine_in_rooms_were_compiled() {
    assert!(super::super::estimate::has_shine(), "make estimate_tell_rooms.dxil and estimate_hold_shine.dxil first: see the head of shaders/estimate_shine.hlsl");
}

/// This one is there by itself on NVIDIA's cards, and without its programs the log alone would say that it is not.
#[test]
fn the_programs_that_gather_in_less_time_were_compiled() {
    assert!(super::super::estimate_quick::has_quick(), "make the four programs first: see the head of shaders/estimate_quick.hlsl");
}

/// (All in one test: the choices are the program's, not a renderer's.)
#[test]
fn what_rays_would_find_is_estimated() {
    set(Light::Air, None);
    assert_eq!(Wanted::now(), USUAL, "as it is without a choice");
    let Some(mut room) = Room::new(false) else { return };
    // Off: all is as the engine's programs leave it, but for what rays without a hit reflect.
    choose(Wanted { share: 0.0, ..USUAL });
    (0..5).for_each(|p| room.run(p, 0));
    let (light, reflected, air) = room.shows(REFLECTED);
    assert_eq!((light, reflected, air), (0x1234_5678, [0.0; 3], [100.0; 3]), "{}", room.d.r.line());
    // Of water: that is the sky, which stays.
    room.run(2, 2);
    assert_eq!(room.shows(REFLECTED).1, [1.0; 3]);

    // Before any light is kept the engine's stays; after two frames there is an estimate in its colour, no brighter than the surfaces are.
    choose(USUAL);
    room.run(1, 0);
    assert_eq!(room.shows(LIGHT_BITS).0, 0x1234_5678);
    for _ in 0..3 {
        (0..5).for_each(|p| room.run(p, 0));
        room.d.r.frame();
    }
    let (light, kept, air) = room.shows(KEPT);
    let light = unpacked(light);
    assert_eq!(kept, [2.0, 1.0, 0.5], "the engine's own light is only read");
    assert!(light[0] > 0.2 && light[0] <= 2.0, "{light:?}");
    assert!((light[0] / light[1] - 2.0).abs() < 0.1 && (light[1] / light[2] - 2.0).abs() < 0.1, "{light:?}");
    // The air scatters no more than the light around, which is 1.2 bright.
    assert!(air[0] > 0.5 && air[0] < 1.5, "{air:?}");
    assert_eq!(room.shows(REFLECTED).1, [0.0; 3]);
    // Two places' light was measured: three times the light around at least.
    let half = |v: u32| {
        let v = v & 0xffff;
        (1.0 + (v & 1023) as f32 / 1024.0) * ((v >> 10) as f32 - 15.0).exp2()
    };
    room.run(4, 2);
    let measured = room.d.memory(RESULTS + 0x8000, 14 * 3);
    let want = 2.0 * 0.8 * 3.0 * 3.544_907_7;
    for at in [0, 14] {
        assert!((half(measured[at]) / want - 1.0).abs() < 0.01 && (half(measured[at] >> 16) / want - 0.5).abs() < 0.01, "{:x?}", &measured[at..at + 2]);
    }
    assert_eq!(measured[28..], [0; 14], "a third nobody measured");

    // Half of the light around in the air, and more light with another share.
    choose(Wanted { share: 0.4, air: 0.5, ..USUAL });
    (0..5).for_each(|p| room.run(p, 0));
    let (less, _, thin) = room.shows(KEPT);
    assert!((unpacked(less)[0] / light[0] - 0.5).abs() < 0.05, "{less:x} for {light:?}");
    assert!((thin[0] / air[0] - 0.5).abs() < 0.05, "{thin:?} for {air:?}");
    // The air as the engine has it.
    choose(Wanted { air: 0.0, ..USUAL });
    room.run(3, 0);
    assert_eq!(room.shows(KEPT).2, [100.0; 3]);
    // The same light everywhere.
    choose(Wanted { neutral: 0.3, ..USUAL });
    room.run(1, 0);
    let even = unpacked(room.shows(KEPT).0);
    assert!(even.iter().zip([0.3, 0.294, 0.282]).all(|(a, b)| (a - b).abs() < 0.002), "{even:?}");
    // The estimate in reflections; the depth is not of twice the size here, so it is that of the light around.
    choose(Wanted { reflections: 1.0, ..USUAL });
    room.run(2, 1);
    let seen = room.shows(REFLECTED).1;
    assert!(seen[0] > 0.5 && seen[0] < 2.1 && (seen[0] / seen[1] - 2.0).abs() < 0.1, "{seen:?}");
    // A mirror's view gets a tenth of the light around (2, 1, 0.5) on its colours (1, 0.5, 0), where the mirror is; its alpha stays.
    choose(Wanted { share: 0.1, ..USUAL });
    let lit = mirrored(&mut room, 28);
    let near = |a: u32, b: u32| (0..32).step_by(8).all(|at| (a >> at & 255).abs_diff(b >> at & 255) <= 2);
    assert!(near(lit[1], 0x8000_0633) && near(lit[6], 0x8000_0000), "{lit:08x?} {}", room.d.r.line());
    choose(Wanted { mirror: 0.0, share: 0.1, ..USUAL });
    assert!(mirrored(&mut room, 28).iter().all(|p| near(*p, 0x8000_0000)));
    choose(USUAL);
    room.d.quiet();
    drop(room);

    // The same light where the program has no register for the depth, but takes it by its number.
    let Some(mut room) = Room::new(true) else { return };
    for _ in 0..3 {
        (0..2).for_each(|p| room.run(p, 0));
        room.d.r.frame();
    }
    let by_number = unpacked(room.shows(KEPT).0);
    assert!(by_number.iter().zip(light).all(|(a, b)| (a - b).abs() < 0.02), "{by_number:?} for {light:?}: {}", room.d.r.line());
    room.d.quiet();

    // Lamps' light in the air: held down with the rest behind the program that adds it, and whole where the rest is held down before that program.
    for (whole, least, most) in [(false, 0.5, 1.5), (true, 8.25, 9.75)] {
        let Some(mut room) = Room::lit(false, ADDS_LAMPS) else { return };
        room.d.r.estimate.lamps_whole.store(whole, Relaxed);
        for _ in 0..4 {
            (0..4).for_each(|p| room.run(p, 0));
            room.d.r.frame();
        }
        let air = room.shows(KEPT).2;
        assert!(air.iter().all(|a| (least..most).contains(a)), "lamps whole: {whole}: {air:?}, {}", room.d.r.line());
        // Without a cap both leave the air as the engine has it.
        choose(Wanted { air: 0.0, ..USUAL });
        room.run(3, 0);
        let more = room.shows(KEPT).2;
        assert!((more[0] - air[0] - 8.0).abs() < 0.3, "{more:?} after {air:?}");
        choose(USUAL);
        room.d.quiet();
    }

    // The same light where four pixels at one depth share the dear part of it.
    if !super::super::estimate::has_shared() {
        // (Whoever builds makes it first: see the head of `shaders/estimate.hlsl`, entry `raise_shared`.)
        return eprintln!("shaders/estimate_raise_shared.dxil was never compiled: not tested");
    }
    let Some(mut room) = Room::new(false) else { return };
    room.d.r.estimate.shared.store(true, Relaxed);
    for _ in 0..3 {
        (0..2).for_each(|p| room.run(p, 0));
        room.d.r.frame();
    }
    let shared = unpacked(room.shows(KEPT).0);
    assert!(shared.iter().zip(light).all(|(a, b)| (a - b).abs() < 0.02), "{shared:?} for {light:?}: {}", room.d.r.line());
    room.d.quiet();
    drop(room);

    // Gathered at half of the points in a frame: after two of them every point has its light.
    if super::super::estimate::has_half() {
        let Some(mut room) = Room::new(false) else { return };
        room.d.r.estimate.half.store(true, Relaxed);
        for _ in 0..4 {
            (0..2).for_each(|p| room.run(p, 0));
            room.d.r.frame();
        }
        let half = unpacked(room.shows(KEPT).0);
        assert!(half.iter().zip(light).all(|(a, b)| (a - b).abs() < 0.02), "{half:?} for {light:?}: {}", room.d.r.line());
        room.d.quiet();
    }

    // The same light whether one thread gathers a point or four, at all of the points and at half of them. (Which of the two it was so far goes by the card.)
    if super::super::estimate_quick::has_quick() {
        for (on, half) in [(false, false), (false, true), (true, false), (true, true)] {
            let Some(mut room) = Room::new(false) else { return };
            room.d.r.estimate.quick.on.store(on, Relaxed);
            room.d.r.estimate.half.store(half && super::super::estimate::has_half(), Relaxed);
            for _ in 0..4 {
                (0..2).for_each(|p| room.run(p, 0));
                room.d.r.frame();
            }
            let quick = unpacked(room.shows(KEPT).0);
            assert!(quick.iter().zip(light).all(|(a, b)| (a - b).abs() < 0.02), "{quick:?} for {light:?}, four threads: {on}, half: {half}: {}", room.d.r.line());
            room.d.quiet();
        }
    }

    // From cells in two levels: the light of the full sum within 2 % on an even wall, and within 4 % with a bright corner
    // outside the near part (at all points and at half of them).
    if super::super::estimate_hier::has_hier() {
        for half in [false, true] {
            let Some(mut room) = Room::new(false) else { return };
            room.d.r.estimate.hier.on.store(true, Relaxed);
            room.d.r.estimate.half.store(half && super::super::estimate::has_half(), Relaxed);
            for _ in 0..4 {
                (0..2).for_each(|p| room.run(p, 0));
                room.d.r.frame();
            }
            let hier = unpacked(room.shows(KEPT).0);
            assert!(hier.iter().zip(light).all(|(a, b)| (a - b).abs() <= 0.02 * b.max(0.01)), "{hier:?} for {light:?}, half: {half}: {}", room.d.r.line());
            room.d.quiet();
        }
        const LAMP_CORNER: &str = "RWTexture2D<float3> o : register(u0, space2);
            [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) { o[p] = (p.x < 2 && p.y < 2) ? float3(8, 6, 4) : float3(0.4, 0.3, 0.2); }";
        let run_lamp = |hier: bool| -> Option<[f32; 3]> {
            let mut room = Room::of(LAMP_CORNER, RESOLVES, false, false, AIR, NOTHING)?;
            room.d.r.estimate.hier.on.store(hier, Relaxed);
            for _ in 0..4 {
                (0..2).for_each(|p| room.run(p, 0));
                room.d.r.frame();
            }
            let out = unpacked(room.shows(KEPT).0);
            room.d.quiet();
            Some(out)
        };
        if let (Some(full), Some(hier)) = (run_lamp(false), run_lamp(true)) {
            assert!(hier.iter().zip(full).all(|(a, b)| (a - b).abs() <= 0.04 * b.max(0.01)), "lamp corner: {hier:?} vs full {full:?}");
        }
    }

    // `raise_shared_fast`: bit-for-bit identical to `raise_shared` on all non-sky pixels.
    if super::super::estimate::has_shared() && super::super::estimate::has_raise_fast() {
        let run_raise = |fast: bool| -> Option<u32> {
            let mut room = Room::of_as(KEEPS, RESOLVES, false, false, AIR, NOTHING, Some(super::super::super::gather_rest::MIXES))?;
            room.d.r.estimate.shared.store(true, Relaxed);
            room.d.r.estimate.raise_fast.store(fast, Relaxed);
            for _ in 0..3 {
                (0..2).for_each(|p| room.run(p, 0));
                room.d.r.frame();
            }
            let raw = room.shows(KEPT).0;
            room.d.quiet();
            Some(raw)
        };
        if let (Some(base), Some(fast)) = (run_raise(false), run_raise(true)) {
            assert_eq!(fast, base, "raise_shared_fast {fast:#010x} != raise_shared {base:#010x}");
        }
    }

    // With the contrast of rooms: this wall is lit the same everywhere and has no creases, so its mean is the light near it, and nothing changes.
    let Some(mut room) = Room::new(false) else { return };
    room.d.r.estimate.contrast.store(true, Relaxed);
    for _ in 0..3 {
        (0..2).for_each(|p| room.run(p, 0));
        room.d.r.frame();
    }
    let even = unpacked(room.shows(KEPT).0);
    assert!(even.iter().zip(light).all(|(a, b)| (a - b).abs() < 0.02), "{even:?} for {light:?}: {}", room.d.r.line());
    room.d.quiet();
    drop(room);

    // What things reflect of the probes' light, 1.18 bright all around. A picture whose surfaces have next to nothing from the probes is a room: a place in it that has
    // the sky's light all the same reflects what is around. Under the open sky, which lights all there is, it stays, unless it is far too bright for that.
    if super::super::estimate::has_shine() {
        let places = [("all(p / 2 == 2)", "20", true, [2.0f32, 1.0, 0.5]), ("all(p / 2 == 2)", "20", false, [20.0; 3]), ("true", "20", true, [20.0; 3]), ("true", "120", true, [2.0, 1.0, 0.5])];
        // (Each a second time with what the picture is like asked once, if that was compiled: the same is to come out.)
        let ways = if super::super::estimate::has_shine_once() { &[false, true][..] } else { &[false][..] };
        for (&once, (place, shine, held, want)) in ways.iter().flat_map(|once| places.into_iter().map(move |one| (once, one))) {
            let Some(mut room) = Room::shining(place, shine) else { return };
            room.d.r.estimate.shine.store(held, Relaxed);
            room.d.r.estimate.once.store(once, Relaxed);
            // Before there are any points: as the engine has it.
            room.run(6, 0);
            let first = room.shows(REFLECTED).1;
            assert!(first.iter().all(|v| (v / shine.parse::<f32>().unwrap() - 1.0).abs() < 0.02), "{first:?}");
            for _ in 0..3 {
                (0..2).for_each(|p| room.run(p, 0));
                room.d.r.frame();
            }
            room.run(6, 0);
            let seen = room.shows(REFLECTED).1;
            assert!(seen.iter().zip(want).all(|(a, b)| (a / b - 1.0).abs() < 0.1), "{seen:?}, not {want:?}, for {place} with {shine}: {}", room.d.r.line());
            room.d.quiet();
        }
        // A lamp on the screen is narrow: it is reflected, but gives next to no light. That stays in a room too.
        let Some(mut room) = Room::shining("false", "20") else { return };
        room.d.r.estimate.shine.store(true, Relaxed);
        for _ in 0..3 {
            (0..2).for_each(|p| room.run(p, 0));
            room.d.r.frame();
        }
        room.run(6, 0);
        let seen = room.shows(REFLECTED).1;
        assert!(seen.iter().all(|v| (v / 20.0 - 1.0).abs() < 0.02), "{seen:?}: {}", room.d.r.line());
        room.d.quiet();
    }

    // A dark room by night, a thousandth as bright: its sky is under 0.02 and stays without the part for that (which is the fault), and with it goes. So does a
    // single point with no light of the probes under it to speak of, by day too, while a lamp's reflection stays whole to its corner. Under the open sky
    // nothing goes.
    if super::super::estimate::has_shine() && super::super::estimate::has_grains() {
        const NIGHT: &str = "RWTexture2D<float3> o : register(u0, space2);
            [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) { o[p] = float3(0.002, 0.001, 0.0005); }";
        let (dark, lit) = ([0.002f32, 0.001, 0.0005], [2.0f32, 1.0, 0.5]);
        for (keeps, place, shine, grains, want) in [
            (NIGHT, "all(p / 2 == 2)", "0.018", false, [0.018f32; 3]),
            (NIGHT, "all(p / 2 == 2)", "0.018", true, dark),
            (NIGHT, "true", "0.018", true, [0.018; 3]),
            (KEEPS, "false", "all(p == 4) ? 20 : 0", false, [20.0; 3]),
            (KEEPS, "false", "all(p == 4) ? 20 : 0", true, lit),
            (KEEPS, "false", "20", true, [20.0; 3]),
            (KEEPS, "false", "all(p >= 4) ? 20 : 0", true, [20.0; 3]),
        ] {
            let Some(mut room) = Room::shining_by(keeps, place, shine) else { return };
            room.d.r.estimate.shine.store(true, Relaxed);
            room.d.r.estimate.grains.store(grains, Relaxed);
            for _ in 0..3 {
                (0..2).for_each(|p| room.run(p, 0));
                room.d.r.frame();
            }
            room.run(6, 0);
            let seen = room.shows(REFLECTED).1;
            assert!(seen.iter().zip(want).all(|(a, b)| (a / b - 1.0).abs() < 0.1), "{seen:?}, not {want:?}, for {place} with {shine}, {grains}: {}", room.d.r.line());
            room.d.quiet();
        }
    }

    // A room that the engine takes for outdoors as a whole: the probes have the sky's light everywhere, 20 is no more than a street has, and it stays (above). With
    // what the picture shows it is known for a room after some seconds, for all there is lies five metres away, and then what is around is reflected. Not at once,
    // and a lamp stays as it was.
    if super::super::estimate::has_shine() && super::super::estimate::has_sight() {
        for (place, frames, want) in [("true", 10, [20.0f32; 3]), ("true", 500, [2.0, 1.0, 0.5]), ("false", 500, [20.0; 3])] {
            let Some(mut room) = Room::shining(place, "20") else { return };
            room.d.r.estimate.shine.store(true, Relaxed);
            room.d.r.estimate.sight.store(true, Relaxed);
            for _ in 0..3 {
                (0..2).for_each(|p| room.run(p, 0));
                room.d.r.frame();
            }
            for _ in 0..frames {
                room.run(6, 0);
                room.d.r.frame();
            }
            let seen = room.shows(REFLECTED).1;
            assert!(seen.iter().zip(want).all(|(a, b)| (a / b - 1.0).abs() < 0.1), "{seen:?}, not {want:?}, for {place} after {frames}: {}", room.d.r.line());
            room.d.quiet();
        }
    }

    // Where the sky is told from a room, rays without a hit bring its light (1, 1, 1) to what is under it. In a room, where the engine's own light has none of
    // the sky, they bring three quarters of the light around (2, 1, 0.5), on paint as on windows. Water keeps its sky.
    if !super::super::estimate::has_open() {
        return eprintln!("shaders/estimate_open_sky.dxil and those that go with it were never compiled: not tested");
    }
    for (resolves, want) in [(RESOLVES, [1.5f32, 0.75, 0.375]), (RESOLVES_OPEN, [1.0; 3])] {
        let Some(mut room) = Room::with(resolves, false, true) else { return };
        room.d.r.estimate.open.store(true, Relaxed);
        // Before anything is known of the place: nothing, as without it.
        room.run(2, 0);
        assert_eq!(room.shows(REFLECTED).1, [0.0; 3], "{}", room.d.r.line());
        for _ in 0..40 {
            (0..2).for_each(|p| room.run(p, 0));
            room.d.r.frame();
        }
        for layer in [0, 1] {
            room.run(2, layer);
            let seen = room.shows(REFLECTED).1;
            assert!(seen.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.05), "{seen:?}, not {want:?}, layer {layer}: {}", room.d.r.line());
        }
        room.run(2, 2);
        assert_eq!(room.shows(REFLECTED).1, [1.0; 3]);
        room.d.quiet();
    }

    // The light itself: in a room it is that of before. Under the open sky the engine's own stays, 6 from everywhere, but no more than four times the light around,
    // which is 0.944 bright.
    for (resolves, want) in [(RESOLVES, [1.6f32, 0.8, 0.4]), (RESOLVES_OPEN, [3.777; 3])] {
        let Some(mut room) = Room::with(resolves, false, false) else { return };
        room.d.r.estimate.sky.store(true, Relaxed);
        for _ in 0..40 {
            (0..2).for_each(|p| room.run(p, 0));
            room.d.r.frame();
        }
        let seen = unpacked(room.shows(KEPT).0);
        assert!(seen.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.05), "{seen:?}, not {want:?}: {}", room.d.r.line());
        room.d.quiet();
    }

    // With the guard for what is under a roof: this wall faces the eye and nothing stands above it in the picture, so it counts as open, where the guard
    // keeps four fifths of the sky's light: 0.99 of it in each frame, for the engine blends into what we wrote, and here that is held at four times the light
    // around each time. (The two programs that look for a cover are made by this card and run in front of the one that keeps the light.)
    let Some(mut room) = Room::with(RESOLVES_OPEN, false, false) else { return };
    room.d.r.estimate.sky.store(true, Relaxed);
    room.d.r.estimate.guard.store(true, Relaxed);
    for _ in 0..40 {
        (0..2).for_each(|p| room.run(p, 0));
        room.d.r.frame();
    }
    let seen = unpacked(room.shows(KEPT).0);
    assert!(seen.iter().all(|a| (a - 0.99 * 3.777).abs() < 0.05), "{seen:?} with the guard: {}", room.d.r.line());
    room.d.quiet();

    // With what is behind the eye made up for: this wall faces it, so it has no less light than before, and never more than what is around.
    let Some(mut room) = Room::new(false) else { return };
    room.d.r.estimate.behind.store(true, Relaxed);
    for _ in 0..3 {
        (0..2).for_each(|p| room.run(p, 0));
        room.d.r.frame();
    }
    let seen = unpacked(room.shows(KEPT).0);
    assert!(seen.iter().zip(light).all(|(a, b)| *a > b - 0.02 && *a <= 2.0), "{seen:?} for {light:?}: {}", room.d.r.line());
    room.d.quiet();
}
