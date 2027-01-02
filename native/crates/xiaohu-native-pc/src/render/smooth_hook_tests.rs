//! The filters behind programs of the tests' that have the sums of the engine's steps, and their textures where those have them.
use super::super::super::{records, rr};
use super::super::super::smooth::tests::{ONE, axes, constants, direction, red};
use super::super::super::smooth::{ask_fog, ask_water};
use super::*;

const SCENE: u8 = 0;
const PASS: u8 = 1;

/// Light in stripes: one column in four is four times as bright.
const FOG: &str = "RWTexture2D<uint> light : register(u0, space2); RWTexture2D<float4> clear : register(u1, space2); RWTexture2D<float> far : register(u2, space2);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) {
        bool fresh = p.x % 4 == 1; light[p] = fresh ? 0x90000100 | 256 << 9 | 256 << 18 : 0x80000100 | 256 << 9 | 256 << 18;
        clear[p] = float4(fresh ? 0.25 : 0.75, 0, 0, 1); far[p] = 5; }";
/// Flat water, and rays whose light is 2 everywhere; the step's own picture is 7.
const WATER: &str = "RWTexture2D<uint> rays : register(u0, space2); RWTexture2D<float2> went : register(u1, space2); RWTexture2D<float3> light : register(u2, space2);
    RWTexture2D<float4> faces : register(u3, space2); RWTexture2D<float4> faced : register(u4, space2); RWTexture2D<float> far : register(u5, space2);
    RWTexture2D<float> bright : register(u6, space2); RWTexture2D<uint> lit : register(u7, space2);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) {
        rays[p] = UP; went[p] = 10; light[p] = 2; faces[p] = faced[p] = float4(0, 8, 128, 16) / 255; far[p] = 0.02; bright[p] = 1; lit[p] = 7; }";
const SHOWS: &str = "Texture2D<uint> whole : register(t0, space2); Texture2D<float4> flat : register(t1, space2); RWByteAddressBuffer o : register(u4, space1);
    [numthreads(8, 8, 1)] void main(uint2 p : SV_DispatchThreadID) { uint at = 32 * (p.y * 8 + p.x); o.Store(at, whole[p]); o.Store4(at + 16, asuint(flat[p])); }";

/// A desk, the engine's step, and textures for it.
struct Step {
    d: Desk,
    programs: [usize; 2],
    pictures: Vec<usize>,
}

impl Step {
    /// `textures`: the format of each, how large it is, the entry the step writes it at, and the one it reads it at (that of the first table: 100
    /// and up).
    fn new(name: &str, sum: u64, source: &str, textures: &[(u32, u32, u32, Option<u32>)], bytes: &[(u32, u32)], constant: &[(u32, u32)]) -> Option<Step> {
        let code: Vec<_> = [source, SHOWS].iter().map_while(|s| compiled("cs_6_0", s)).collect();
        let Ok([step, shows]) = <[Vec<u8>; 2]>::try_from(code) else { return None };
        let of = |srvs, uavs| Data { srvs, uavs, ..Data::of(COMPUTE) };
        let written = (0..).zip(textures).map(|(i, t)| [i, u32::from(PASS), t.2, 2]).collect();
        let shown = Data { roots: [vec![], vec![], vec![4]], ..of(vec![[0, u32::from(SCENE), 0, 2], [1, u32::from(SCENE), 1, 2]], vec![]) };
        let all = [(sum, 3, 0, of(vec![], written).written(), step), (0x60, 3, 0, shown.written(), shows)];
        let mut d = Desk::new(name, &all, &[sum, 0x60].map(|s| Object { programs: vec![(5, s)], parts: vec![] }))?;

        let mut pictures = vec![];
        let (mut read, mut write) = ([vec![(16, 0), (18, 1)], vec![]], vec![]);
        for (i, &(format, size, at, seen)) in textures.iter().enumerate() {
            let object = api::plain([3, 0, 0, 0, size, 0, size, 1 | 1 << 16, format, 1, 0, 0, UNORDERED, 0], 0);
            for unordered in [false, true] {
                let slot = 40 + 2 * i as u32 + u32::from(unordered);
                let words = if unordered { [format, 4, 0, 0, 0, 0, 0, 0, 0, 0] } else { [format, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0] };
                put(d.record(slot), records::of_object(unordered, Name::of(object), Some(&words), 0).unwrap());
                // SAFETY: the record written above.
                unsafe { d.r.views.record(slot, d.record(slot) as u64) };
                d.bind(usize::from(unordered), 2 * i, d.record(slot));
            }
            write.push((2 * i as u32, at));
            if let Some(entry) = seen {
                read[usize::from(entry < 80)].push((2 * i as u32, entry));
            }
            d.rec.first_use(object, [0xffff; 3], true);
            pictures.push(object);
        }
        let mut raw = vec![];
        for (i, &(entry, at)) in (20..).zip(bytes) {
            put(d.record(60 + i), records::of_object(true, Name::of(api::buffer(HIGH + u64::from(at), 4096)), Some(&[39, 1, 0, 0, 28, 0, 0, 0, 1, 0]), 0).unwrap());
            // SAFETY: as above.
            unsafe { d.r.views.record(60 + i, d.record(60 + i) as u64) };
            d.bind(0, i as usize, d.record(60 + i));
            raw.push((i, entry));
        }
        read[0].extend(raw);
        let of_table = |table: bool| -> Vec<_> { (0..).step_by(2).zip(constant).filter(|(_, c)| (c.0 < 80) == table).map(|(slot, c)| (slot, c.0)).collect() };
        for (slot, &(_, at)) in (0..).step_by(2).zip(constant) {
            d.constants(slot, HIGH + u64::from(at), 480);
        }
        let scene = d.layout(130, &read[0], &[], &of_table(false));
        let pass = d.layout(40, &read[1], &write, &of_table(true));
        let programs = [1usize, 2].map(|object| {
            let p = d.m.take(0x130);
            put(p + 0xe8, [scene, pass]);
            put(p + 0x108, [SCENE, PASS, 0xff, 0xff]);
            put(p + 0x112, [4u8, 1]);
            put(p + 0x120, object);
            p
        });
        d.set(Pipe::Compute.values().3, RESULTS);
        Some(Step { d, programs, pictures })
    }

    fn run(&mut self, program: usize) {
        self.d.set(at::PROGRAM, self.programs[program]);
        self.d.raise(engine::table_bits(0) | engine::table_bits(1));
        // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread.
        unsafe { self.d.rec.dispatch([1, 1, 1], None) };
    }

    /// The step runs. After that a row in the middle of two of its textures: a word, and the first of four numbers.
    fn row(&mut self, whole: usize, flat: usize) -> Vec<(u32, f32)> {
        self.run(0);
        for (slot, i) in [(16, whole), (18, flat)] {
            self.d.bind(0, slot, self.d.record(40 + 2 * i as u32));
            self.d.rec.texture_barrier([3, 6], self.pictures[i], [u32::MAX, 0, 0, 0, 0, 0]);
        }
        self.run(1);
        let all = self.d.results(8 * 64);
        for i in [whole, flat] {
            self.d.rec.texture_barrier([6, 3], self.pictures[i], [u32::MAX, 0, 0, 0, 0, 0]);
        }
        (0..8).map(|x| 8 * (4 * 8 + x)).map(|at| (all[at], f32::from_bits(all[at + 4]))).collect()
    }
}

#[test]
fn fog_is_evened_out_behind_the_step_that_makes_it() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let textures = [(42, 8, 22, None), (24, 8, 25, None), (41, 8, 30, Some(15))];
    let Some(mut step) = Step::new("fog", 0x982f_3ccc_d5c0_4294, FOG, &textures, &[], &[]) else { return };
    // Off: as the step leaves it.
    let row = step.row(0, 1);
    assert!((0..8).all(|x| (red(row[x].0) - if x % 4 == 1 { 4.0 } else { 1.0 }).abs() < 0.01), "{row:x?}");
    ask_fog(true);
    let row = step.row(0, 1);
    ask_fog(false);
    assert!((2..6).all(|x| (red(row[x].0) - 1.75).abs() < 0.01 && (row[x].1 - 0.625).abs() < 0.002), "{row:x?}");
    // Another program with the same textures is left alone.
    assert!((red(step.row(0, 1)[1].0) - 4.0).abs() < 0.01);
    step.d.quiet();
}

#[test]
fn water_is_gathered_behind_the_step_that_resolves_it() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let textures = [
        (42, 4, 30, Some(6)),
        (34, 4, 31, Some(2)),
        (26, 4, 32, Some(13)),
        (28, 8, 33, Some(12)),
        (28, 8, 34, Some(10)),
        (41, 8, 35, Some(4)),
        (41, 8, 36, Some(86)),
        (42, 8, 18, None),
    ];
    let source = WATER.replace("UP", &format!("{}", direction([0.0, 0.8, 0.6])));
    let Some(mut step) = Step::new("water", 0x9a33_a94e_2820_9a2f, &source, &textures, &[(22, 0x3000)], &[(19, 0x1000), (129, 0x2000)]) else { return };
    let sight = axes(0.6, 0.0);
    let camera = constants(sight, [0.0, 0.0, 2.0], (sight, [0.0, 0.0, 2.0]));
    step.d.write(HIGH + 0x1000, &camera.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect::<Vec<_>>());
    step.d.write(HIGH + 0x2000, &[0; 120]);
    step.d.write(HIGH + 0x3000, &[2f32, 1.0].map(f32::to_bits));
    // On by default: gathers the half-grid water rays behind CS_TemporalResolve2_Water.
    let rows = [step.row(7, 3), step.row(7, 3)];
    for row in rows {
        assert!(row.iter().all(|w| (red(w.0) - 4.0).abs() < 0.03), "{row:x?}");
    }
    // Opt-out (`XIAOHU_NATIVE_WATER_FILTER=0`) leaves the engine's own output untouched.
    ask_water(false);
    assert!(step.row(7, 3).iter().all(|w| w.0 == 7));
    // Ray Reconstruction does it itself, but only where DLSS makes the pictures: chosen with another upscaler it leaves this one its work.
    let _rays = rr::MEASURES.lock().unwrap_or_else(|e| e.into_inner());
    let there = rr::there();
    rr::ask(true);
    rr::offered(Ok(()));
    ask_water(true);
    let own = step.row(7, 3);
    rr::made_by(false);
    let others = step.row(7, 3);
    rr::made_by(true);
    rr::ask(false);
    rr::offered(there);
    assert!(own.iter().all(|w| w.0 == 7), "{own:x?}");
    assert!(others.iter().all(|w| (red(w.0) - 4.0).abs() < 0.03), "{others:x?}");
    step.d.quiet();
}
