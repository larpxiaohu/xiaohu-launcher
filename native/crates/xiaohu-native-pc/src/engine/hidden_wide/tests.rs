use std::arch::x86_64::*;

use super::super::hot_loops::tests::Rng;
use super::*;

type Ours = unsafe fn(*const u16, usize, *const Record, *mut f32, [f32; 2]);

/// The two functions in each width this processor has.
fn widths() -> Vec<(&'static str, [Ours; 2])> {
    let mut all: Vec<(&'static str, [Ours; 2])> = Vec::new();
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        all.push(("eight", [eight::small, eight::large]));
    }
    if width() == Some(true) {
        all.push(("sixteen", [sixteen::small, sixteen::large]));
    } else {
        println!("this processor has no AVX-512: sixteen at a time was NOT tested");
    }
    all
}

/// So many rounds: a build for finding faults is some thirty times slower.
const ROUNDS: usize = if cfg!(debug_assertions) { 300 } else { 12_000 };

struct Dice(Rng);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0.below(n as u64) as usize
    }

    fn within(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * ((self.0.next() >> 40) as f32 / (1u64 << 24) as f32)
    }

    /// What no triangle in order has.
    fn odd(&mut self) -> f32 {
        const ODD: [f32; 18] = [
            f32::NAN, -f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.0, f32::MAX, f32::MIN, 1e30, -1e30, 3e9, -3e9, f32::MIN_POSITIVE, -f32::MIN_POSITIVE, 1e-41, -1e-41, 1.0, -0.5,
        ];
        ODD[self.below(ODD.len())]
    }

    /// Any 32 bits at all.
    fn bits(&mut self) -> f32 {
        f32::from_bits(self.0.next() as u32)
    }

    fn origin(&mut self) -> [f32; 2] {
        [32.0 * self.below(4) as f32, 24.0 * self.below(3) as f32]
    }

    /// Triangles about the tile, `reach` pixels wide at the most, one in four of them with something in it that does not belong there.
    fn records(&mut self, origin: [f32; 2], reach: f32, n: usize) -> Vec<Record> {
        let one = |dice: &mut Dice| {
            let corner = [origin[0] + dice.within(-8.0, 38.0), origin[1] + dice.within(-8.0, 30.0)];
            // (Now and then on whole and half pixels, where an edge goes through a sample.)
            let whole = dice.below(3) == 0;
            let at = |dice: &mut Dice, from: f32| {
                let x = from + dice.within(0.0, reach);
                if whole { (x * 2.0).round() / 2.0 } else { x }
            };
            let depth = [dice.within(0.0, 1.0), dice.within(-0.01, 0.01), dice.within(-0.01, 0.01)];
            let mut r = triangle([0; 3].map(|_| [at(dice, corner[0]), at(dice, corner[1])]), depth);
            match dice.below(16) {
                0 | 1 => *dice.field(&mut r) = dice.odd(),
                2 => (0..4).for_each(|_| *dice.field(&mut r) = dice.odd()),
                3 => *dice.field(&mut r) = dice.bits(),
                _ => {}
            }
            r
        };
        (0..n).map(|_| one(self)).collect()
    }

    fn field<'a>(&mut self, r: &'a mut Record) -> &'a mut f32 {
        let place = self.below(4);
        let whole = match self.below(4) {
            0 => &mut r.a,
            1 => &mut r.b,
            2 => &mut r.c,
            _ => &mut r.d,
        };
        &mut whole[place]
    }

    fn tile(&mut self) -> Box<Tile> {
        let mut tile = Box::new(Tile([0.0; TILE]));
        for sample in &mut tile.0 {
            *sample = match self.below(24) {
                0 => self.odd(),
                1 => self.bits(),
                _ => self.within(-0.25, 0.75),
            };
        }
        tile
    }

    fn list(&mut self, of: usize) -> Vec<u16> {
        (0..1 + self.below(48)).map(|_| self.below(of) as u16).collect()
    }
}

/// A triangle through three points with a plane of depth, as the title has it: what counts at a pixel is `a + b * y - c * x`.
fn triangle([p, mut q, mut r]: [[f32; 2]; 3], depth: [f32; 3]) -> Record {
    if (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]) < 0.0 {
        std::mem::swap(&mut q, &mut r);
    }
    let mut record = Record::default();
    for (k, (from, to)) in [(p, q), (q, r), (r, p)].into_iter().enumerate() {
        let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
        (record.a[k], record.b[k], record.c[k]) = (from[0] * dy - from[1] * dx, dx, dy);
    }
    (record.a[3], record.b[3], record.c[3]) = depth.into();
    let bound = |axis: usize| [p[axis].min(q[axis]).min(r[axis]).floor(), p[axis].max(q[axis]).max(r[axis])];
    let [x, y] = [0, 1].map(bound);
    record.d = [x[0], x[1], y[0], y[1]];
    record
}

fn plainly(big: bool, list: &[u16], records: &[Record], tile: &mut [f32; TILE], origin: [f32; 2]) {
    if big { plain::large(list, records, tile, origin) } else { plain::small(list, records, tile, origin) }
}

/// The first sample that differs, for the message.
fn first(a: &[f32], b: &[f32]) -> String {
    let at = a.iter().zip(b).position(|(a, b)| differ(&[*a], &[*b]) != 0);
    at.map_or("none".into(), |at| format!("sample {at} (row {}, pixel {}): {:#010x} and {:#010x}", at / ROW, at % ROW / 4, a[at].to_bits(), b[at].to_bits()))
}

#[test]
fn every_width_gives_the_plain_ones_bits() {
    for (name, ours) in widths() {
        let mut dice = Dice(Rng(0x9E37_79B9_7F4A_7C15));
        let (mut written, mut cells) = (0, 0u16);
        for round in 0..ROUNDS {
            let big = round % 2 == 1;
            let origin = dice.origin();
            // (Each function gets the other's triangles too.)
            let reach = [3.0, 40.0, 300.0][if dice.below(8) == 0 { dice.below(3) } else { usize::from(big) }];
            let records = dice.records(origin, reach, 32);
            let list = dice.list(32);
            let before = dice.tile();
            let (mut theirs, mut got) = (Box::new(Tile(before.0)), Box::new(Tile(before.0)));
            plainly(big, &list, &records, &mut theirs.0, origin);
            // SAFETY: the processor has this width, and every number of the list is one of the records.
            unsafe { ours[usize::from(big)](list.as_ptr(), list.len(), records.as_ptr(), got.0.as_mut_ptr(), origin) };
            assert_eq!(differ(&theirs.0, &got.0), 0, "{name}, round {round}, big {big}, {origin:?}: {}", first(&theirs.0, &got.0));
            written += differ(&before.0, &theirs.0);
            if big {
                cells = list.iter().fold(cells, |all, &n| all | plain::cells(&records[usize::from(n)], origin));
            }
        }
        assert!(written > 100 * ROUNDS as u64 && cells == 0xFFFF, "{name}: hardly anything was drawn: {written}, {cells:#x}");
    }
}

/// Numbers of any kind in every field at once.
#[test]
fn every_width_gives_the_plain_ones_bits_for_nonsense_too() {
    for (name, ours) in widths() {
        let mut dice = Dice(Rng(0xD1B5_4A32_D192_ED03));
        for round in 0..ROUNDS {
            let big = round % 2 == 1;
            let origin = dice.origin();
            let records: Vec<Record> = (0..8)
                .map(|_| {
                    let four = |dice: &mut Dice| [0; 4].map(|_| if dice.below(2) == 0 { dice.odd() } else { dice.within(-60.0, 60.0) });
                    Record { a: four(&mut dice), b: four(&mut dice), c: four(&mut dice), d: four(&mut dice) }
                })
                .collect();
            let list = dice.list(8);
            let before = dice.tile();
            let (mut theirs, mut got) = (Box::new(Tile(before.0)), Box::new(Tile(before.0)));
            plainly(big, &list, &records, &mut theirs.0, origin);
            // SAFETY: as above.
            unsafe { ours[usize::from(big)](list.as_ptr(), list.len(), records.as_ptr(), got.0.as_mut_ptr(), origin) };
            assert_eq!(differ(&theirs.0, &got.0), 0, "{name}, round {round}, big {big}: {}", first(&theirs.0, &got.0));
        }
    }
}

/// Nothing outside the tile is written, whatever the triangles say, and the triangles need not lie well.
#[test]
fn nothing_beside_the_tile_is_written() {
    for (name, ours) in widths() {
        let mut dice = Dice(Rng(77));
        for round in 0..ROUNDS {
            let origin = dice.origin();
            let records = dice.records(origin, 60.0, 16);
            let mut bytes = vec![0u8; 16 * size_of::<Record>() + 4];
            let shifted = bytes[4..].as_mut_ptr().cast::<Record>();
            // SAFETY: room for all of them; copied as bytes.
            unsafe { std::ptr::copy_nonoverlapping(records.as_ptr().cast::<u8>(), shifted.cast(), 16 * size_of::<Record>()) };
            let list = dice.list(16);
            let mut room = vec![7.5f32; TILE + 2 * ROW];
            // SAFETY: as above; the loads ask for no more than the title's list and records.
            unsafe { ours[round % 2](list.as_ptr(), list.len(), shifted, room.as_mut_ptr().add(ROW), origin) };
            assert!(room[..ROW].iter().chain(&room[ROW + TILE..]).all(|s| *s == 7.5), "{name}, round {round}");
        }
    }
}

/// The calls as the title makes them, with the count in 32 bits.
#[test]
fn the_calls_count_as_the_titles_functions_do() {
    let wide = width() == Some(true);
    if width().is_none() {
        return;
    }
    let ours: [Draws; 2] = if wide { [draws::<false, true>, draws::<true, true>] } else { [draws::<false, false>, draws::<true, false>] };
    let mut dice = Dice(Rng(5));
    let origin = [[32.0, 24.0], [f32::NAN; 2]];
    let records = dice.records(origin[0], 30.0, 8);
    let list = [0u16, 3, 5, 7];
    let before = dice.tile();
    for (big, ours) in ours.into_iter().enumerate() {
        let (mut theirs, mut got) = (Box::new(Tile(before.0)), Box::new(Tile(before.0)));
        plainly(big == 1, &list, &records, &mut theirs.0, origin[0]);
        // SAFETY: as the title calls it.
        unsafe { ours(list.as_ptr(), 4, records.as_ptr(), got.0.as_mut_ptr(), &origin[0]) };
        assert_eq!(differ(&theirs.0, &got.0), 0);
    }
    // None, and less than none, is nothing for the second.
    for count in [0, u32::MAX, 0x8000_0000] {
        let mut got = Box::new(Tile(before.0));
        // SAFETY: nothing is read of the list.
        unsafe { ours[1](list.as_ptr(), count, records.as_ptr(), got.0.as_mut_ptr(), &origin[0]) };
        assert_eq!(differ(&before.0, &got.0), 0);
    }
}

/// The registers in use, by the processor's own word: bit 2 the upper halves of the 256-bit ones, 5 the masks, 6 the upper halves of the first sixteen of 512
/// bits, 7 the other sixteen.
#[target_feature(enable = "xsave")]
fn in_use() -> u64 {
    // SAFETY: whoever calls this has asked whether the word can be read.
    unsafe { _xgetbv(1) }
}

#[test]
fn no_wide_register_stays_in_use() {
    if !(is_x86_feature_detected!("xsave") && __cpuid_count(0xD, 1).eax & 4 != 0) {
        println!("this processor does not tell which registers are in use: NOT tested");
        return;
    }
    let mut dice = Dice(Rng(7));
    let records = dice.records([0.0; 2], 30.0, 16);
    let list: Vec<u16> = (0..16).collect();
    for (name, ours) in widths() {
        for ours in ours {
            let mut tile = dice.tile();
            // SAFETY: as above; the word can be read.
            let (before, after) = unsafe {
                let before = in_use();
                ours(list.as_ptr(), list.len(), records.as_ptr(), tile.0.as_mut_ptr(), [0.0; 2]);
                (before, in_use())
            };
            // (Bits 5 and 7 are the processor's to clear when it sees noughts: it may keep them. The upper halves it does not.)
            assert_eq!(after & 0b0100_0100, 0, "{name}: {before:#x} {after:#x}");
            println!("{name}: in use before {before:#x}, after {after:#x}");
        }
    }
}

/// The switch holds a wide processor to eight samples, and takes nothing from one that has no more, or that has sixteen alone.
#[test]
fn eight_at_a_time_where_somebody_asks_for_it() {
    assert_eq!([(true, true), (false, true), (true, false), (false, false)].map(|(sixteen, eight)| width_of(sixteen, eight, false)), [Some(true), Some(false), Some(true), None]);
    assert_eq!([(true, true), (false, true), (true, false), (false, false)].map(|(sixteen, eight)| width_of(sixteen, eight, true)), [Some(false), Some(false), Some(true), None]);
}

#[test]
fn the_calls_name_the_functions() {
    for (at, call, function) in CALLS {
        assert_eq!(call[0], 0xE8);
        assert_eq!((at + 5).wrapping_add_signed(i32::from_le_bytes(call[1..].try_into().unwrap()) as isize), function);
    }
    assert_eq!((size_of::<Record>(), size_of::<Tile>()), (64, 0x3000));
}

#[test]
fn the_line_says_what_a_frame_has() {
    assert_eq!(says(0, [[1; 5]; 2]), None);
    assert_eq!(says(10, [[0; 5]; 2]), None);
    let line = says(10, [[1000, 20_000, 5_000_000, 2_500_000, 0], [400, 4000, 10_000_000, 7_000_000, 3]]).unwrap();
    assert!(line.contains("small ones: 100 calls with 2000 triangles, 0.500 ms by the title's and 0.250 by ours") && line.contains("others: 40 calls") && line.contains(" 3 samples differ"), "{line}");
}

/// The title's own two functions, out of a file with its program: a few pages of code and numbers, where they lie to each other as in the game. Nothing else of
/// it is there, and nothing else is reached.
struct Title(usize);

impl Title {
    fn read(file: &std::path::Path) -> Title {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
        let bytes = std::fs::read(file).expect("the title's program");
        // The pages with the code, the numbers it reads, the cells' corners, which thread's data is meant, and the table the second function fills once.
        const PAGES: [(usize, usize); 6] = [(0x528_3000, 0x2000), (0x5FC_6000, 0x1000), (0x615_A000, 0x2_8000), (0x668_0000, 0x1000), (0x6E0_8000, 0x1000), (0x9E4_F000, 0x1000)];
        let number = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let header = number(0x3C);
        let sections = header + 24 + (number(header + 20) & 0xFFFF);
        // SAFETY: room of our own; what is copied is asked for within the file.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), 0x9E5_0000, MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
            assert_ne!(base, 0);
            for (at, len) in PAGES {
                assert_ne!(VirtualAlloc((base + at) as *const _, len, MEM_COMMIT, PAGE_EXECUTE_READWRITE) as usize, 0);
                for n in 0..number(header + 6) & 0xFFFF {
                    let section = sections + 40 * n;
                    let (from, raw_len, raw) = (number(section + 12), number(section + 16), number(section + 20));
                    let (low, high) = (at.max(from), (at + len).min(from + raw_len));
                    if low < high {
                        std::ptr::copy_nonoverlapping(bytes[raw + low - from..raw + high - from].as_ptr(), (base + low) as *mut u8, high - low);
                    }
                }
            }
            for (at, len, sum) in SAME {
                same(base, at, len, sum).expect("the code this was written after");
            }
            // Its question whether the table is there reads the first module's block, which a program of ours has as well; the answer is made to be yes.
            ((base + 0x6E0_8B2C) as *mut u32).write(0);
            ((base + 0x9E4_FF80) as *mut i32).write(i32::MIN);
            for cell in 0..16 {
                ((base + 0x9E4_FF40) as *mut i32).add(cell).write((cell as i32 / 4) * 192 + (cell as i32 % 4) * 8);
            }
            Title(base)
        }
    }

    fn draws(&self, big: bool) -> Draws {
        // SAFETY: the function, where it lies in the program.
        unsafe { std::mem::transmute(self.0 + if big { LARGE } else { SMALL }) }
    }
}

/// `XIAOHU_TITLE_IMAGE=<file>`: the plain copy and every width against the title's own code, and how long each takes.
#[test]
#[ignore = "needs the title's program (XIAOHU_TITLE_IMAGE)"]
fn the_titles_own_code_gives_the_same_bits() {
    let title = Title::read(std::env::var_os("XIAOHU_TITLE_IMAGE").expect("XIAOHU_TITLE_IMAGE").as_ref());
    let mut dice = Dice(Rng(0x2545_F491_4F6C_DD1D));
    let (mut drawn, mut no_numbers) = (0, 0);
    for round in 0..4 * ROUNDS {
        let big = round % 2 == 1;
        let origin = [dice.origin(), [0.0; 2]];
        let reach = if big { [40.0, 120.0][dice.below(2)] } else { 3.0 };
        // (The title asks for records on 16 bytes and a tile on 32.)
        let records: Vec<Line> = dice.records(origin[0], reach, 32).chunks(2).map(|two| Line([two[0], two[1]])).collect();
        let records = records.as_ptr().cast::<Record>();
        let list = dice.list(32);
        let before = dice.tile();
        let mut theirs = Box::new(Tile(before.0));
        // SAFETY: as the title calls it.
        unsafe { title.draws(big)(list.as_ptr(), list.len() as u32, records, theirs.0.as_mut_ptr(), &origin[0]) };
        let mut got = Box::new(Tile(before.0));
        // SAFETY: 32 records lie there.
        plainly(big, &list, unsafe { std::slice::from_raw_parts(records, 32) }, &mut got.0, origin[0]);
        assert_eq!(differ(&theirs.0, &got.0), 0, "plain, round {round}, big {big}: {}", first(&theirs.0, &got.0));
        for (name, ours) in widths() {
            got.0 = before.0;
            // SAFETY: as in the other tests.
            unsafe { ours[usize::from(big)](list.as_ptr(), list.len(), records, got.0.as_mut_ptr(), origin[0]) };
            assert_eq!(differ(&theirs.0, &got.0), 0, "{name}, round {round}, big {big}: {}", first(&theirs.0, &got.0));
            no_numbers += theirs.0.iter().zip(&got.0).filter(|(a, b)| a.to_bits() != b.to_bits()).count();
        }
        drawn += differ(&before.0, &theirs.0);
    }
    println!("the same everywhere: {drawn} samples were drawn; {no_numbers} times two were no number, with other bits in it");

    // How long: triangles in order alone, as many a call as a tile may have.
    for (big, reach) in [(false, 3.0), (true, 12.0), (true, 40.0), (true, 120.0)] {
        let origin = [[32.0, 24.0], [0.0; 2]];
        let orderly = |dice: &mut Dice| {
            let from = [origin[0][0] + dice.within(-2.0, 30.0), origin[0][1] + dice.within(-2.0, 22.0)];
            triangle([0; 3].map(|_| [from[0] + dice.within(0.0, reach), from[1] + dice.within(0.0, reach)]), [0.5, 0.001, 0.001])
        };
        let records: Vec<Line> = (0..512).map(|_| Line([orderly(&mut dice), orderly(&mut dice)])).collect();
        let records = records.as_ptr().cast::<Record>();
        let list: Vec<u16> = (0..64).map(|_| dice.below(1024) as u16).collect();
        let mut tile = dice.tile();
        let mut best = |draw: &mut dyn FnMut(*mut f32)| {
            let mut one = |draw: &mut dyn FnMut(*mut f32)| {
                let began = Instant::now();
                (0..200).for_each(|_| draw(tile.0.as_mut_ptr()));
                began.elapsed().as_nanos() as f64 / (200.0 * list.len() as f64)
            };
            (0..60).map(|_| one(draw)).fold(f64::MAX, f64::min)
        };
        // SAFETY: as above.
        let theirs = best(&mut |tile| _ = unsafe { title.draws(big)(list.as_ptr(), list.len() as u32, records, tile, &origin[0]) });
        let ours: Vec<String> = widths()
            .into_iter()
            // SAFETY: as above.
            .map(|(name, ours)| format!("{name} {:.1}", best(&mut |tile| unsafe { ours[usize::from(big)](list.as_ptr(), list.len(), records, tile, origin[0]) })))
            .collect();
        println!("{} up to {reach} pixels wide: nanoseconds a triangle: the title {theirs:.1}, {}", if big { "others" } else { "small ones" }, ours.join(", "));
    }
}

#[repr(C, align(128))]
struct Line([Record; 2]);
