//! The sun's shadow in tiles for every other pixel (`render/sun_chequered.rs`), on the card: in the pictures `sun.rs` makes up for the program for every pixel,
//! and against the title's own two.
use super::super::sun_chequered::{PLAIN, PLAIN_PROGRAM, TINTED, TINTED_PROGRAM};
use super::super::testgpu::Gpu;
use super::sun::{BEHIND, Before, DEPTH, KIND, MAP, NOTHING, OPEN, Registers, Said, Scene, TILES, about, every_tile, made_up, numbers};

/// As the sources have their inputs, by the number of a picture in `sun.rs`.
const PLAIN_AT: Registers =
    Registers { read: &[0, 3, 4, 5, 11, 12, 8, 6, 7, 9, 10, 13, 14, 15, 16, 17, 18, 2, 1, 19, 20, 21, 22, 23, TILES], raw: [2, 0, 1, 3] };
const TINTED_AT: Registers =
    Registers { read: &[0, 1, 3, 2, 4, 5, 11, 12, 8, 6, 7, 9, 10, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, TILES], raw: [2, 0, 1, 3] };

const BOTH: [(&str, &[u8], &Registers); 2] = [("plain", PLAIN_PROGRAM, &PLAIN_AT), ("tinted", TINTED_PROGRAM, &TINTED_AT)];

/// Where the frame's number is: a raw buffer of the root, and a word of it.
const FRAME: (usize, usize) = (9, 380);

#[test]
fn a_caster_takes_the_light_and_one_that_lets_it_through_gives_it_a_colour() {
    let Some(gpu) = Gpu::get() else { return };
    let size = [128, 128];
    let red = Before { clear: 0.3, colour: [1.0, 0.25, 0.0], ..OPEN };
    // Quarters: nothing, a caster, one that lets red through, and both.
    let mut s = Scene::of(size, &every_tile(size), |x, y| match (x < MAP / 2, y < MAP / 2) {
        (true, true) => OPEN,
        (false, true) => Before { caster: 0.3, ..OPEN },
        (true, false) => red,
        (false, false) => Before { caster: 0.2, ..red },
    });
    for (what, code, at) in BOTH {
        for frame in [0, 1] {
            s.root[FRAME.0][FRAME.1] = frame;
            let said = s.run_with(&gpu, code, at);
            // (Pixels of both kinds: those that are worked out, and those beside them.)
            for d in [0, 1, 5, 6, 11] {
                about(&s.says(&said, [24 + d, 88]), &[1.0; 4], &format!("{what}, {frame}: nothing before it"));
                about(&s.says(&said, [88 + d, 88])[..1], &[0.0], &format!("{what}, {frame}: a caster"));
                about(&s.says(&said, [24 + d, 24]), &[1.0, 1.0, 0.25, 0.0], &format!("{what}, {frame}: red"));
                about(&s.says(&said, [88 + d, 24])[..1], &[0.0], &format!("{what}, {frame}: a caster before red"));
            }
        }
    }
}

/// (As with the program for every pixel: a tile's column has nine bits here.)
#[test]
fn they_light_every_pixel_of_the_tiles_their_list_names() {
    let Some(gpu) = Gpu::get() else { return };
    let (size, tiles) = ([4160, 128], [[3, 5], [0, 1], [255, 6], [256, 2], [259, 7]]);
    let s = Scene::of(size, &tiles, |_, _| OPEN);
    for (what, code, at) in BOTH {
        let said = s.run_with(&gpu, code, at);
        for (i, light) in said.light.iter().enumerate() {
            let [x, y] = [i as u32 % size[0], i as u32 / size[0]];
            let lit = tiles.contains(&[x / 16, y / 16]);
            assert!(if lit { is_lit(f32::from_bits(*light)) } else { *light == NOTHING }, "{what}: {x} {y}");
            assert_eq!(said.colour[i * 4] != NOTHING, lit, "{what}: {x} {y}");
        }
    }
}

fn is_lit(light: f32) -> bool {
    assert!(light > 0.99 || light < 0.01, "{light}");
    light > 0.99
}

/// From column 65 on there is sky, which has no light of the sun's. The pair 64 and 65 lies on both sides of its edge.
fn beside_the_sky(size: [u32; 2]) -> Scene {
    let mut s = Scene::of(size, &every_tile(size), |_, _| OPEN);
    for i in 0..(size[0] * size[1]) as usize {
        let is_sky = i as u32 % size[0] >= 65;
        s.put(BEHIND, i, &[(1.0f32 - 1.0 / if is_sky { 500.0 } else { 10.0 }).to_bits()]);
        s.put(KIND, i, &[0, if is_sky { 7 } else { 0 }]);
    }
    s
}

#[test]
fn a_partner_at_another_depth_is_worked_out_by_itself() {
    let Some(gpu) = Gpu::get() else { return };
    let size = [128, 32];
    for (what, code, at) in BOTH {
        for frame in [6, 7] {
            let mut s = beside_the_sky(size);
            s.root[FRAME.0][FRAME.1] = frame;
            let light = |s: &Scene, said: &Said, x: u32, y: u32| s.says(said, [x, y]);
            let said = s.run_with(&gpu, code, at);
            for y in 0..size[1] {
                // (The one that is worked out first has the colour of both.)
                let first_is_lit = (frame + y) % 2 == 0;
                let colour = if first_is_lit { [1.0; 3] } else { [0.0; 3] };
                let [lit, sky] = [64, 65].map(|x| light(&s, &said, x, y));
                about(&lit, &[1.0, colour[0], colour[1], colour[2]], &format!("{what}, {frame}, row {y}: before the sky"));
                about(&sky, &[0.0, colour[0], colour[1], colour[2]], &format!("{what}, {frame}, row {y}: the sky"));
            }
            // The title may say of each tile whether that is done there: not in this one, so the partner has what the first says.
            s.root[1][99] = 1;
            let said = s.run_with(&gpu, code, at);
            for y in 0..size[1] {
                assert_eq!([64, 65].map(|x| is_lit(light(&s, &said, x, y)[0])), [(frame + y) % 2 == 0; 2], "{what}, {frame}, row {y}");
            }
            s.read[TILES].fill(1 << 6);
            let said = s.run_with(&gpu, code, at);
            assert_eq!([64, 65].map(|x| is_lit(light(&s, &said, x, 3)[0])), [true, false], "{what}, {frame}: the tile asks for it");
        }
    }
}

/// A target may end within a pair. The title writes neither pixel where the first lies outside, so nothing may be written beside the edge either.
#[test]
fn a_pair_that_begins_outside_is_left_alone() {
    let Some(gpu) = Gpu::get() else { return };
    let size = [39, 21];
    let mut s = Scene::of(size, &every_tile(size), |_, _| OPEN);
    for (what, code, at) in BOTH {
        for frame in [0, 1] {
            s.root[FRAME.0][FRAME.1] = frame;
            let said = s.run_with(&gpu, code, at);
            for (i, light) in said.light.iter().enumerate() {
                let [x, y] = [i as u32 % size[0], i as u32 / size[0]];
                // (The last column is even, and has its turn in every other row.)
                let written = x + 1 < size[0] || (frame + y) % 2 == 0;
                assert!(if written { is_lit(f32::from_bits(*light)) } else { *light == NOTHING }, "{what}, {frame}: {x} {y}");
            }
        }
    }
}

/// Where the nearest and the farthest behind a console's wave (16 x 8 pixels) are as good as one, no pair is looked at.
#[test]
fn no_pair_is_looked_at_where_all_lies_at_one_depth() {
    let Some(gpu) = Gpu::get() else { return };
    let size = [128, 32];
    let mut s = beside_the_sky(size);
    s.read[BEHIND].fill((1.0f32 - 1.0 / 10.0).to_bits());
    for (what, code, at) in BOTH {
        let said = s.run_with(&gpu, code, at);
        for y in 0..size[1] {
            assert_eq!([64, 65].map(|x| is_lit(s.says(&said, [x, y])[0])), [y % 2 == 0; 2], "{what}, row {y}");
        }
    }
}

/// How often a partner has a light of its own, over all pairs: other than its pixel's.
fn differs(said: &Said, size: [u32; 2]) -> usize {
    let rows = said.light.chunks_exact(size[0] as usize);
    rows.flat_map(|row| row.as_chunks::<2>().0).filter(|[a, b]| a != b).count()
}

/// No value may be further from the title's. By design only one thing differs by more than rounding (`shaders/programs/sun_chequered.hlsli`, "The second look"): light
/// of at most a ten-thousandth, of which the root is stored, so a hundredth at the most. The rest is room for rounding.
const FAR: f32 = 0.011;

/// The sizes of the pictures, and how many rounds each has: whole tiles; half tiles at the right and at the bottom, as 1704x960 has them at the right; and
/// odd ones, where the last pixel of a row has no partner, or is the partner of one outside.
const SIZES: [([u32; 2], u32); 3] = [([640, 368], 24), ([632, 360], 12), ([631, 357], 12)];

/// How far two values are from each other.
fn apart(a: u32, b: u32) -> f32 {
    let [x, y] = [a, b].map(f32::from_bits);
    if a == b || x.is_nan() && y.is_nan() {
        0.0
    } else if x.is_nan() || y.is_nan() {
        f32::INFINITY
    } else {
        (x - y).abs()
    }
}

/// How the title's own two programs compare where neither has a colour to give: both are asked the same pictures, and where a sample falls on the line between
/// two places of a map, their two compilations can take different sides. So much is rounding, and ours may be as far from them as they are from each other.
#[derive(Default)]
struct Own {
    /// What the title's plain program said of each picture, and ours.
    plain: Vec<[Vec<u32>; 2]>,
    /// Lights of the title's two that are further apart than [`FAR`], and those a picture of eight bits would show.
    far: usize,
    differ: usize,
    /// Of our pixels that are far off: all, those where the title's two are far apart as well, and those where the title's other program says what ours does.
    ours: usize,
    beside_theirs: usize,
    as_the_other: usize,
}

impl Own {
    /// Picture `n`, once the tinted programs have said theirs.
    fn compare(&mut self, n: usize, theirs: &[u32], ours: &[u32]) {
        let [plain, ours_plain] = &self.plain[n];
        for i in 0..theirs.len() {
            let own = apart(plain[i], theirs[i]);
            self.far += usize::from(own > FAR);
            self.differ += usize::from(own >= 0.5 / 255.0);
            for (title, other, our) in [(plain[i], theirs[i], ours_plain[i]), (theirs[i], plain[i], ours[i])] {
                if apart(title, our) > FAR {
                    self.ours += 1;
                    self.beside_theirs += usize::from(own > FAR);
                    self.as_the_other += usize::from(apart(other, our) < 0.5 / 255.0);
                }
            }
        }
    }
}

/// Made-up pictures with everything the programs look at in them, through the title's own two and through ours. All of it runs before it fails, so the log
/// has every fault.
///
/// `XIAOHU_NATIVE_TEST_PACK=<render.pack>`.
#[test]
#[ignore = "needs the pack (a player's own, NVIDIA's)"]
fn they_say_what_the_titles_own_programs_say() {
    use super::super::desc::Stage;
    use super::super::pack::{Pack, tests::real};
    let Some(gpu) = Gpu::get() else { return };
    let pack = Pack::open(&real()).unwrap();
    let mut faults = Vec::new();
    let mut own = Own::default();
    for (hash, (what, ours, at)) in [PLAIN, TINTED].into_iter().zip(BOTH) {
        let mut picture = 0;
        let theirs = pack.program(hash, Stage::Compute).unwrap().code;
        assert!(*theirs != *ours, "{what}: this is ours already");
        assert_eq!(super::declared(&theirs), super::declared(ours), "{what}: this pack's binds something else, and stays");
        // Lit, in part, dark, in a colour, and pairs of two lights.
        let mut seen = [0; 5];
        for (size, rounds) in SIZES {
            let mut any = numbers();
            let count = (size[0] * size[1]) as usize;
            let (mut worst, mut all_off, mut all_far) = (0.0f32, 0, 0);
            for round in 0..rounds {
                let of = format!("{what} {}x{} {round}", size[0], size[1]);
                let mut s = made_up(size, round, &mut any);
                // The depths behind: one for all (no partner is worked out by itself), blocks whose edges part pairs, and every pixel another.
                for i in 0..count {
                    let beside = s.read[DEPTH][(i + 1).min(count - 1)];
                    match round % 3 {
                        0 => s.put(BEHIND, i, &[0.9f32.to_bits()]),
                        1 => s.put(BEHIND, i, &[beside]),
                        _ => {}
                    }
                }
                // Whether each tile is asked, and what it says.
                s.root[1][99] = round / 3 % 2;
                s.read[TILES].iter_mut().for_each(|tile| *tile = any() & 0xff);
                let frame = s.root[FRAME.0][FRAME.1];

                let [a, b] = [&*theirs, ours].map(|code| s.run_with(&gpu, code, at));
                if hash == PLAIN {
                    own.plain.push([a.light.clone(), b.light.clone()]);
                } else {
                    own.compare(picture, &a.light, &b.light);
                }
                picture += 1;
                // For each pixel, how far its light is off, and its colour where that is most.
                let off: Vec<[f32; 2]> = (0..count)
                    .map(|i| [apart(a.light[i], b.light[i]), (i * 4..i * 4 + 4).map(|n| apart(a.colour[n], b.colour[n])).fold(0.0, f32::max)])
                    .collect();
                worst = off.iter().flatten().copied().fold(worst, f32::max);
                // (To what a picture of eight bits shows.)
                let differ = off.iter().flatten().filter(|d| **d >= 0.5 / 255.0).count();
                let exact = off.iter().filter(|d| **d == [0.0; 2]).count();
                let far: Vec<usize> = (0..count).filter(|&i| off[i].iter().any(|d| *d > FAR)).collect();
                println!("{of}: {differ} differ, {} of them by more than {FAR}; {exact} of {count} pixels are the same to the bit; {} pairs with two lights", far.len(), differs(&a, size));
                if !far.is_empty() {
                    let place = |i: usize| [i as u32 % size[0], i as u32 / size[0]];
                    let is_first = |i: usize| place(i)[0] & 1 == (frame + place(i)[1]) & 1;
                    let in_half = |i: usize| (0..2).any(|n| place(i)[n] / 16 * 16 + 16 > size[n]);
                    let first = far.iter().filter(|&&i| is_first(i)).count();
                    let half = far.iter().filter(|&&i| in_half(i)).count();
                    println!("  far off: {first} worked out first, {} partners; {half} in tiles that are not whole", far.len() - first);
                    for &i in far.iter().take(16) {
                        let [x, y] = place(i);
                        println!("  at {x}, {y} ({}): {:?}, ours {:?}", if is_first(i) { "first" } else { "partner" }, s.says(&a, [x, y]), s.says(&b, [x, y]));
                    }
                    faults.push(format!("{of}: {} pixels are off by more than {FAR}", far.len()));
                }
                if differ * 10_000 >= count * 2 {
                    faults.push(format!("{of}: {differ} values differ"));
                }
                if a.tiles != b.tiles {
                    let n = a.tiles.iter().zip(&b.tiles).filter(|(a, b)| a != b).count();
                    faults.push(format!("{of}: {n} marks in the list of tiles are others"));
                }
                for (light, colour) in a.light.iter().zip(a.colour.as_chunks::<4>().0) {
                    let light = f32::from_bits(*light);
                    seen[usize::from(light < 0.99) + usize::from(light < 0.01)] += 1;
                    seen[3] += usize::from(colour[0] != colour[1] && light >= 0.01);
                }
                seen[4] += differs(&a, size);
                all_off += differ;
                all_far += far.len();
            }
            println!("{what} {}x{}: {all_off} differ in all, {all_far} pixels by more than {FAR}, by {worst} at the most", size[0], size[1]);
        }
        println!("{what}: lit, in part, dark, in a colour, pairs of two lights: {seen:?}");
        if seen.iter().any(|&n| n <= 50_000) {
            faults.push(format!("{what}: too little of something was in the pictures: {seen:?}"));
        }
    }
    println!(
        "the title's own two from each other: {} lights by more than {FAR}, {} that eight bits show; ours from the title's, both programs together: {} by more than {FAR}, of these {} where the title's two are far apart too, {} where its other program says what ours says",
        own.far, own.differ, own.ours, own.beside_theirs, own.as_the_other
    );
    assert!(faults.is_empty(), "{} faults:\n{}", faults.len(), faults.join("\n"));
}
