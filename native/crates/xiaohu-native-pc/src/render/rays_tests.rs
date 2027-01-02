//! The memory of structures and its books, sizes, and the programs that unpack geometry against what a processor makes of the same bytes.
//! (Builds and what rays hit: `structures_tests.rs`.)
use super::*;
use crate::render::testgpu::{Gpu, committed};

fn rays() -> Option<(Gpu, Rays)> {
    let gpu = Gpu::get()?;
    let rays = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("structures for rays");
    Some((gpu, rays))
}

#[test]
fn nothing_of_the_engines_can_lie_at_a_structures_number() {
    let Some((gpu, r)) = rays() else { return };
    let at = r.structures.va;
    assert!(at >= ENGINES || (r._numbers.is_some() && Numbers::keep(at + SPAN / 2, 1 << 16).is_none()), "{at:#x}");
    // Where something lies already another place is found.
    let mapper = crate::render::mapper::Mapper::new(&gpu.device).unwrap();
    let mut taken = None;
    let (field, _numbers) = apart(|| {
        let field = Field::new(&gpu.device, &mapper, SPAN, false)?;
        if taken.is_none() && field.va < ENGINES {
            taken = Some((field.va, Numbers::keep(field.va + SPAN / 2, 1 << 16)));
        }
        Ok(field)
    })
    .unwrap();
    assert!(taken.is_none_or(|(first, _)| first != field.va));
}

#[test]
fn memory_goes_to_who_gives_it_back() {
    let Some((gpu, r)) = rays() else { return };
    let quiet = r.structures.bytes().0;
    let a = r.take(1000).unwrap();
    let b = r.take(300).unwrap();
    assert!(r.holds(a) && r.holds(b) && !r.holds(0) && !r.holds(a.wrapping_sub(1 << 40)));
    assert_eq!((a % ALIGN, b % ALIGN, r.at(a), r.at(b), r.at(a + 256)), (0, 0, Some((1000, None)), Some((300, None)), None));
    // It is dealt out again only when no list can use it any more.
    assert!(r.given_back(a, "") && !r.given_back(0x1234_5600, ""));
    assert_eq!(r.at(a), None);
    assert_ne!(r.take(1000).unwrap(), a);
    (0..=super::super::field::FRAMES).for_each(|_| r.frame());
    assert_eq!(r.take(1000).unwrap(), a);

    // A stretch the engine deals out: pieces are its own to give back, the whole is ours.
    let stretch = r.take_stretch(1 << 20).unwrap();
    assert_eq!(r.at(stretch), None);
    assert!(r.piece(stretch, 4096) && r.piece(stretch + 8192, 256) && !r.piece(0x7000, 16));
    assert_eq!(r.at(stretch + 8192), Some((256, None)));
    assert!(r.whereabouts(stretch + 8192 + 128).ends_with("128 bytes into one of 256") && r.whereabouts(stretch + 65536 - 256).contains("dealt out to nobody"));
    assert!(!r.given_back(stretch + 8192, ""), "the engine's books have to hear of it");
    assert!(r.whereabouts(stretch + 8192).ends_with("given back 0 frames ago"));
    assert_eq!(r.at(stretch + 8192), None);
    assert!(r.piece(stretch + 8192, 512));
    assert!(!r.given_back(stretch, ""), "its first piece");
    assert!(r.given_back(stretch, ""), "all of it");
    assert_eq!(r.at(stretch + 8192), None);

    for at in [b, a] {
        r.given_back(at, "");
    }
    (0..=super::super::field::FRAMES).for_each(|_| r.frame());
    // (The second thousand is still taken.)
    assert_eq!(r.structures.bytes().0, quiet + 1024, "{}", r.line());
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// The API's description of a geometry of triangles with the engine's formats in it.
pub(super) fn triangles(formats: [u32; 2], counts: [u32; 2], numbers_at: u64, corners_at: u64, stride: u64) -> Geometry {
    let both = |a: [u32; 2]| u64::from(a[0]) | u64::from(a[1]) << 32;
    Geometry([1 << 32, 0, both(formats), both(counts), numbers_at, corners_at, stride])
}

#[test]
fn what_is_kept_beside_a_structure_follows_it() {
    let Some((_gpu, r)) = rays() else { return };
    let is = Built { flags: ALLOW_COMPACTION, sum: 7, small: false, update_scratch: 0 };
    let (a, b) = (r.take(4096).unwrap(), r.take(4096).unwrap());
    // SAFETY: the mapping of the test's own.
    let place = |at: u64| unsafe { ((r.places.cpu().unwrap() + ((at - r.structures.va) / ALIGN * 4) as usize) as *const u32).read() };
    assert_eq!((place(a), r.beside(a)), (NOWHERE, None));
    let first = r.built(a, is, 5000, None);
    assert!(first != 0 && first != NOWHERE);
    assert_eq!((place(a), r.beside(a)), (first, Some(first.into())));
    assert_eq!(r.built(a, is, 4900, None), first, "the same place as long as it serves");
    let more = r.built(a, is, 6000, None);
    assert_ne!(more, first);
    r.made_small(a, b);
    assert_eq!((place(b), r.beside(b), r.beside(a), r.at(b)), (more, Some(more.into()), None, Some((4096, Some(Built { small: true, ..is })))));
    // Built, with nothing kept: the list says so, for those who only ask whether there is a structure. Given back, it says there is none.
    // One of instances has something beside it too, but no instance finds it.
    let of_instances = r.built(b, is, 100, Some(u64::MAX - 2));
    assert_ne!(of_instances, NOWHERE);
    assert_eq!((place(b), r.beside(b)), (NOWHERE, Some(of_instances.into())));
    assert_eq!((r.built(b, is, 0, None), place(b)), (NOWHERE, UNKEPT));
    // (Not before the card is through with the frames that name it.)
    r.given_back(b, "");
    for _ in 1..super::super::field::FRAMES {
        r.frame();
        assert_eq!(place(b), UNKEPT, "a list of instances on its way still finds it");
    }
    r.frame();
    assert_eq!(place(b), NOWHERE);
    // Pieces of the engine's stretch are dealt out again when it likes. One built at the same place meanwhile stays; one that lies over another
    // ends it at once.
    let stretch = r.take_stretch(1 << 20).unwrap();
    assert!(r.piece(stretch, 1024));
    r.built(stretch, is, 0, None);
    r.given_back(stretch, "");
    assert!(r.piece(stretch, 1024));
    assert_eq!(place(stretch), UNKEPT);
    r.built(stretch, is, 0, None);
    (0..=super::super::field::FRAMES).for_each(|_| r.frame());
    assert_eq!(place(stretch), UNKEPT, "the new one's");
    r.piece(stretch + 1024, 1024);
    r.built(stretch + 1024, is, 0, None);
    r.given_back(stretch + 1024, "");
    assert!(r.piece(stretch + 1536, 1024));
    assert_eq!((place(stretch), place(stretch + 1024)), (UNKEPT, NOWHERE));
    assert_eq!(r.built(0x1230_0000, is, 100, None), NOWHERE, "memory of somebody else");
}

#[test]
fn so_many_are_built_at_once_as_the_kind_of_radeon_or_the_player_says() {
    let kinds = [None, Some(Radeon::Rdna2), Some(Radeon::Rdna3), Some(Radeon::Later)];
    assert_eq!(kinds.map(|kind| builds_at_once(kind, None)), [None, Some(4), None, None]);
    assert_eq!(kinds.map(|kind| builds_at_once(kind, Some(0))), [None, Some(4), None, None]);
    assert_eq!(kinds.map(|kind| builds_at_once(kind, Some(2))), [None, Some(2), Some(2), Some(2)], "no other maker's card has a limit");
}

/// Where the card notes them, a list finds what those before it have built, and nothing sooner; and else the processor writes as ever.
#[test]
fn a_structure_is_noted_where_the_card_builds_it() {
    let Some((gpu, mut r)) = rays() else { return };
    let is = Built { flags: ALLOW_COMPACTION, sum: 7, small: false, update_scratch: 0 };
    let (a, b, c) = (r.take(4096).unwrap(), r.take(4096).unwrap(), r.take(4096).unwrap());
    let at = |r: &Rays, of: u64| (of - r.structures.va) / ALIGN * 4;
    // SAFETY: the mapping of the test's own.
    let place = |r: &Rays, of: u64| unsafe { ((r.places.cpu().unwrap() + at(r, of) as usize) as *const u32).read_volatile() };
    assert!(!r.by_card, "no card was seen: nothing is otherwise");
    let first = r.built(a, is, 5000, None);
    assert_eq!((place(&r, a), r.noted(a, false)), (first, None));
    r.by_card = true;
    let second = r.built(b, is, 5000, None);
    assert_eq!((place(&r, b), r.noted(b, false)), (NOWHERE, Some((r.places.va() + at(&r, b), second))));
    // Nothing is said of what nobody built, or of what is not ours.
    assert_eq!([c, c + 256, 0x1230_0000].map(|of| r.noted(of, false)), [None; 3]);
    gpu.run(|l| note(l, &[r.noted(b, false).unwrap()]));
    assert_eq!((place(&r, a), place(&r, b)), (first, second));
    // Made smaller, the smaller one is noted; and one of instances is there for no instance.
    r.made_small(b, c);
    assert_eq!((place(&r, c), r.noted(c, false).map(|n| n.1), r.noted(c, true).map(|n| n.1)), (NOWHERE, Some(second), Some(NOWHERE)));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// One built where another began that was given back is found for as long as it is there, whatever is dealt out over the old one's end.
#[test]
fn a_new_structure_stays_when_its_neighbour_lies_over_the_old_one() {
    let Some((_gpu, mut r)) = rays() else { return };
    let is = Built { flags: 0, sum: 7, small: false, update_scratch: 0 };
    let stretch = r.take_stretch(1 << 20).unwrap();
    let entry = (stretch - r.structures.va) / ALIGN * 4;
    for (neighbours, want) in [(false, NOWHERE), (true, UNKEPT)] {
        r.neighbours = neighbours;
        assert!(r.piece(stretch, 1024));
        r.built(stretch, is, 0, None);
        r.given_back(stretch, "");
        assert!(r.piece(stretch, 512));
        r.built(stretch, is, 0, None);
        assert!(r.piece(stretch + 512, 512));
        // SAFETY: the mapping of the test's own.
        assert_eq!(unsafe { ((r.places.cpu().unwrap() + entry as usize) as *const u32).read_volatile() }, want, "{neighbours}");
        r.given_back(stretch + 512, "");
        r.given_back(stretch, "");
        (0..=super::super::field::FRAMES).for_each(|_| r.frame());
    }
}

/// A list on its way notes a structure after the processor struck it out. Whoever builds over its memory strikes it out in the card's own order.
#[test]
fn what_a_late_list_notes_is_struck_out_where_its_memory_is_built_over() {
    let Some((gpu, mut r)) = rays() else { return };
    r.by_card = true;
    let is = Built { flags: 0, sum: 7, small: false, update_scratch: 0 };
    let stretch = r.take_stretch(1 << 20).unwrap();
    let entry = (stretch - r.structures.va) / ALIGN * 4;
    // SAFETY: the mapping of the test's own.
    let place = |r: &Rays| unsafe { ((r.places.cpu().unwrap() + entry as usize) as *const u32).read_volatile() };
    assert!(r.piece(stretch, 1024));
    r.built(stretch, is, 0, None);
    let late = r.noted(stretch, false).unwrap();
    r.given_back(stretch, "");
    assert!(r.piece(stretch + 512, 1024));
    gpu.run(|l| note(l, &[late]));
    assert_eq!(place(&r), UNKEPT, "the late list has the last word so far");
    r.built(stretch + 512, is, 0, None);
    let over = r.overlaid(stretch + 512);
    assert_eq!(over, [(r.places.va() + entry, NOWHERE)]);
    gpu.run(|l| note(l, &over));
    assert_eq!(place(&r), NOWHERE);
    // Nothing of it without the part, and nothing for one that lies over nobody.
    assert!(r.overlaid(stretch).is_empty() && r.overlaid(0x1230_0000).is_empty());
    r.by_card = false;
    assert!(r.overlaid(stretch + 512).is_empty());
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn a_structure_is_as_big_as_what_the_card_takes_for_it() {
    let Some((gpu, r)) = rays() else { return };
    let size = |g: &[Geometry], flags| {
        let of = Inputs::new(BOTTOM, flags, g.len() as u32, g.as_ptr() as u64);
        // SAFETY: a description and geometries of the test's.
        unsafe { r.sizes_of(std::ptr::from_ref(&of) as usize) }
    };
    let plain = triangles([NUMBERS_16, FLOATS_3], [300, 200], 0x10, 0x20, 12);
    let own = triangles([PACKED, SMALL], [300, 200], 0x10, 0x20, 0x8008);
    assert!(own.packed() && own.small() && own.turned() && own.stride() == 8 && own.triangles() == 100);
    let [result, notes, _] = size(&[plain], FAST_TRACE);
    assert!(result > 4096 && notes > 0 && result % ALIGN == 0, "{result} {notes}");
    assert_eq!(size(&[own], FAST_TRACE), size(&[plain], FAST_TRACE), "the engine's formats are a PC's when it is built");
    assert!(size(&[plain, plain], FAST_TRACE)[0] > result);
    assert_eq!(size(&[plain], FAST_TRACE | 0x100), size(&[plain], FAST_TRACE), "flags a PC does not have");
    // Descriptions behind a list of addresses.
    let list = [&raw const plain as u64, &raw const own as u64];
    let of = Inputs { layout: 1, ..Inputs::new(BOTTOM, 0, 2, list.as_ptr() as u64) };
    // SAFETY: as above.
    assert_eq!(unsafe { of.geometries() }, [plain, own]);
    let tops = Inputs::new(TOP, FAST_BUILD, 500, 0x1000);
    assert_eq!(tops.wanted(), FAST_TRACE);
    assert!(r.sizes(&tops, &[])[0] >= 64 * 500);
    // Numbers change from frame to frame, what it is made of does not.
    let sum = |g: Geometry, flags| Inputs::new(BOTTOM, flags, 1, 0).sum(&[g]);
    let mut moved = plain;
    moved.0[5] += 512;
    assert_eq!(sum(plain, 1), sum(moved, 1));
    moved.0[3] += 3;
    assert!(sum(plain, 1) != sum(moved, 1) && sum(plain, 1) != sum(plain, 5));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn a_size_is_asked_for_once_and_stays_what_the_card_said() {
    let Some((_gpu, r)) = rays() else { return };
    let plain = triangles([NUMBERS_16, FLOATS_3], [300, 200], 0x10, 0x20, 12);
    let own = triangles([PACKED, SMALL], [300, 200], 0x10, 0x20, 0x8008);
    let with = |word: usize, value: u64| {
        let mut g = plain;
        g.0[word] = value;
        g
    };
    // Others by one thing each: moved, more corners, wider apart, see-through, another format, and two of them.
    let shapes: Vec<Vec<Geometry>> = vec![
        vec![plain],
        vec![own],
        vec![with(1, 0x100)],
        vec![with(3, 600 | 400 << 32)],
        vec![with(6, 24)],
        vec![with(0, 0)],
        vec![with(2, u64::from(NUMBERS_32) | u64::from(FLOATS_3) << 32)],
        vec![plain, plain],
    ];
    let ask = |r: &Rays| {
        let mut all = Vec::new();
        for flags in [FAST_TRACE, FAST_BUILD, FAST_TRACE | ALLOW_UPDATE] {
            all.extend(shapes.iter().map(|g| r.sizes(&Inputs::new(BOTTOM, flags, g.len() as u32, 0), g)));
        }
        all.extend([1, 500, 5000].map(|count| r.sizes(&Inputs::new(TOP, FAST_TRACE, count, 0x1000), &[])));
        all
    };
    let said = ask(&r);
    TEST_SIZES.set(true);
    let (first, again) = (ask(&r), ask(&r));
    // The same at other addresses is no other shape.
    let mut elsewhere = plain;
    (elsewhere.0[4], elsewhere.0[5]) = (0x5000, 0x9000);
    assert_eq!(r.sizes(&Inputs::new(BOTTOM, FAST_TRACE, 1, 0), &[elsewhere]), said[0]);
    TEST_SIZES.set(false);
    assert_eq!((&first, &again), (&said, &said));
    let all = said.len() as u64;
    assert_eq!((r.counts.known.load(Relaxed), r.answers.read().unwrap().len() as u64), (all + 1, all));
}

/// Numbers that look like chance and are the same every time.
fn chance(seed: &mut u64) -> u32 {
    *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    (*seed >> 33) as u32
}

/// Runs one of the programs over bytes: its constants, how many groups, how many words it writes.
fn run(gpu: &Gpu, r: &Rays, which: Program, source: &[u8], words: &[u32], groups: u32, out: usize) -> Vec<u32> {
    let from = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, source.len() as u64 + 16, D3D12_RESOURCE_FLAG_NONE);
    let to = own_buffer(&gpu.device, 4 * out as u64 + 256).unwrap();
    gpu.write_buffer(&from, 0, source);
    // SAFETY: buffers of the test's; a program of ours, with its parameters.
    gpu.run(|l| unsafe {
        l.SetComputeRootSignature(&r.signature);
        l.SetPipelineState(r.program(which));
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, from.GetGPUVirtualAddress());
        l.SetComputeRootShaderResourceView(2, from.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(3, to.GetGPUVirtualAddress());
        l.Dispatch(groups, 1, 1);
    });
    gpu.read_buffer(&to, 0, 4 * out as u64).chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect()
}

/// A packed buffer as the processor reads it, from what the console's format is: three corners a triangle.
fn unpacked(bytes: &[u8], count: u32, most: u32, turned: bool) -> Vec<u16> {
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let (blocks, described) = ((word(0) & 0x1ffff) as usize, word(4));
    let (list, numbers) = (12 + 16 * blocks, 12 + 16 * blocks + 4 * described as usize);
    (0..count)
        .flat_map(|t| {
            if t >= described {
                return [0; 3];
            }
            let w = word(list + 4 * t as usize);
            let block = (w >> 21) as usize;
            if block >= blocks {
                return [0; 3];
            }
            let record = 12 + 16 * block;
            let first = ((word(record) >> 14 & 1) << 16 | word(record + 4) & 0xffff) as usize;
            let mut c = [0, 7, 14].map(|shift| {
                let at = numbers + 2 * (first + (w >> shift & 0x7f) as usize);
                u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
            });
            if turned {
                c.swap(0, 2);
            }
            if c.iter().any(|&c| u32::from(c) >= most) { [0; 3] } else { c }
        })
        .collect()
}

#[test]
fn packed_triangles_come_out_as_they_were_put_in() {
    let Some((gpu, r)) = rays() else { return };
    let mut seed = 7;
    for (blocks, described, count, turned, shift) in [(3u32, 77u32, 77u32, false, 0usize), (9, 1001, 1001, true, 12), (2, 20, 31, false, 4), (300, 5000, 5000, false, 8), (0, 0, 5, true, 0)] {
        // Each block has places for 128 numbers; one of them lies past 65,536.
        let numbers = if blocks == 300 { 70_000 } else { 128 * blocks.max(1) };
        let mut bytes = vec![0u8; shift];
        let mut words = vec![blocks | 0xabc << 17, described, chance(&mut seed)];
        for b in 0..blocks {
            let first = if b == 299 { 66_000 } else { 128 * b };
            words.extend([(first >> 16) << 14 | 0x3fff, first & 0xffff | 0x7777 << 16, chance(&mut seed), chance(&mut seed)]);
        }
        for t in 0..described {
            // (One triangle names a block that is not there.)
            let block = if t == 3 { 2047 } else { chance(&mut seed) % blocks };
            words.push((0..3).fold(block << 21, |w, i| w | (chance(&mut seed) & 0x7f) << (7 * i)));
        }
        bytes.extend(words.iter().flat_map(|w| w.to_le_bytes()));
        bytes.extend((0..numbers).flat_map(|_| ((chance(&mut seed) % 2000) as u16).to_le_bytes()));
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        let most = 1990;
        let want = unpacked(&bytes[shift..], count, most, turned);
        let out = 3 * count.div_ceil(2) as usize;
        let constants = [count, shift as u32, bytes.len() as u32, most, u32::from(turned)];
        let got: Vec<u16> = run(&gpu, &r, Program::Triangles, &bytes, &constants, count.div_ceil(128), out).iter().flat_map(|w| [*w as u16, (*w >> 16) as u16]).collect();
        assert!(got[..want.len()] == want, "{blocks} blocks, {described} triangles");
        // The bytes end early: nothing is read behind them, and what is missing is nothing.
        let end = (shift + 12 + 16 * blocks as usize + 4 * described as usize) as u32;
        let none = run(&gpu, &r, Program::Triangles, &bytes, &[count, shift as u32, end, most, 0], count.div_ceil(128), out);
        assert!(none.iter().all(|&w| w == 0));
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn small_corners_come_out_where_they_were() {
    let Some((gpu, r)) = rays() else { return };
    let mut seed = 11;
    for (order, stride, shift) in [(0u32, 8usize, 0usize), (1, 8, 4), (2, 12, 8), (77, 20, 12)] {
        let (begin, step) = ([-100.5f32, 20.25, 3.0], [1.0f32 / 1024.0, 0.5, 0.125]);
        let count = 150;
        let mut bytes = vec![0u8; shift];
        let head = [begin[0].to_bits(), begin[1].to_bits(), begin[2].to_bits(), order, step[0].to_bits(), step[1].to_bits(), step[2].to_bits(), 9];
        bytes.extend(head.iter().flat_map(|w| w.to_le_bytes()));
        let mut want = Vec::new();
        for _ in 0..count {
            let n = [chance(&mut seed) >> 8 & 0xff_ffff, chance(&mut seed) & 0xff_ffff, chance(&mut seed) & 0xffff];
            let at = bytes.len();
            bytes.extend((n[0] << 8 | n[1] & 0xff).to_le_bytes());
            bytes.extend((n[2] << 16 | n[1] >> 8).to_le_bytes());
            bytes.resize(at + stride, 0xcc);
            let p: [f32; 3] = std::array::from_fn(|i| n[i] as f32 * step[i] + begin[i]);
            want.extend(match order {
                0 => [p[2], p[1], p[0]],
                1 => [p[1], p[2], p[0]],
                _ => p,
            });
        }
        let got = run(&gpu, &r, Program::Corners, &bytes, &[count, shift as u32, bytes.len() as u32, stride as u32, 0], count.div_ceil(64), want.len());
        for (i, (got, want)) in got.iter().map(|&w| f32::from_bits(w)).zip(&want).enumerate() {
            assert!((got - want).abs() <= want.abs() * 1e-6, "number {i} of order {order}: {got} is not {want}");
        }
    }
    // What is no number, or nowhere near a world, is none, whole.
    let head = [0f32.to_bits(), f32::NAN.to_bits(), 0, 2, 1f32.to_bits(), 1f32.to_bits(), 1f32.to_bits(), 0];
    let bytes: Vec<u8> = head.iter().chain(&[0u32, 0]).flat_map(|w| w.to_le_bytes()).collect();
    let mapper = crate::render::mapper::Mapper::new(&gpu.device).unwrap();
    for (radeon, want) in [(None, 0x7fc0_0000), (Some(Radeon::Later), 0)] {
        let r = Rays::on_a_card(&gpu.device, &mapper, super::super::card::rays_of(&gpu.device), radeon).expect("structures for rays");
        let got = run(&gpu, &r, Program::Corners, &bytes, &[1, 0, bytes.len() as u32, 8, 0], 1, 3);
        assert_eq!(got, [want; 3], "{radeon:?}");
        assert_eq!(r.of_no_table(), if radeon.is_some() { r.nothing } else { 0 });
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// Where nothing is traced the engine still takes memory for structures and gives it back, further up than a short list goes.
#[test]
fn a_short_list_of_places_has_nothing_written_behind_it() {
    assert_eq!([(true, false), (true, true), (false, false)].map(|(on, short)| list_of(on, short, SPAN)), [32 << 20; 3]);
    assert_eq!(list_of(false, true, SPAN), SHORT_LIST);
    let Some(gpu) = Gpu::get() else { return };
    let mapper = crate::render::mapper::Mapper::new(&gpu.device).unwrap();
    TEST_SHORT_LIST.set(true);
    let [without, with] = [D3D12_RAYTRACING_TIER_1_0.0, super::super::card::rays_of(&gpu.device)].map(|tier| Rays::on_a_card(&gpu.device, &mapper, tier, None).expect("structures for rays"));
    TEST_SHORT_LIST.set(false);
    assert_eq!((without.places.bytes(), without.places().1[2]), (SHORT_LIST, 16_384));
    assert_eq!(with.places.bytes(), list_of(with.on(), true, with.structures.span));
    let is = Built { flags: 0, sum: 1, small: false, update_scratch: 0 };
    let stretch = without.take_stretch(16 << 20).unwrap();
    for at in [0, 8 << 20, (16 << 20) - 1024] {
        assert!(without.piece(stretch + at, 1024));
        without.built(stretch + at, is, 0, None);
        without.given_back(stretch + at, "");
    }
    (0..=super::super::field::FRAMES).for_each(|_| without.frame());
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// A normal as it is kept, told back as the programs do (`rt_vertices` in `shaders/replace`).
fn told_back(word: u32) -> [f32; 3] {
    let [x, y] = [word as i16, (word >> 16) as i16].map(|n| f32::from(n) / 32767.0);
    let z = 1.0 - x.abs() - y.abs();
    let sign = |n: f32| if n >= 0.0 { 1.0 } else { -1.0 };
    let n = if z < 0.0 { [(1.0 - y.abs()) * sign(x), (1.0 - x.abs()) * sign(y), z] } else { [x, y, z] };
    let long = n.iter().map(|n| n * n).sum::<f32>().sqrt();
    n.map(|n| n / long)
}

#[test]
fn a_triangle_keeps_which_way_it_looks_in_four_bytes() {
    let Some((gpu, r)) = rays() else { return };
    // Along each axis exactly; one without area, two whose corners lie in a row or are no numbers: none; and many that look anywhere.
    let mut all = vec![
        [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        [[0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]],
        [[5.0, 5.0, 5.0], [5.0, 7.0, 5.0], [5.0, 5.0, 8.0]],
        [[2.0, 2.0, 2.0]; 3],
        [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
        [[0.0, 0.0, 0.0], [f32::NAN, 0.0, 0.0], [0.0, 1.0, 0.0]],
    ];
    let mut seed = 3;
    all.extend((0..200).map(|_| std::array::from_fn(|_| std::array::from_fn(|_| (chance(&mut seed) % 20_000) as f32 / 100.0 - 100.0))));
    let bytes: Vec<u8> = all.iter().flatten().flatten().flat_map(|f| f.to_bits().to_le_bytes()).collect();
    // The second of two geometries, behind seven triangles of the first; moved, and one axis turned round, which turns every triangle round.
    for (turned, sign) in [(1.0f32, 1.0f32), (-1.0, -1.0)] {
        let rows = [1.0, 0.0, 0.0, 30.0, 0.0, 1.0, 0.0, -4.0, 0.0, 0.0, turned, 9.0].map(f32::to_bits);
        let (here, first) = (all.len() as u32, 7);
        let mut words = rows.to_vec();
        words.extend([here, first, 1, 2, FLOATS_3, 12, 0, 3 * here, 0, 0, 0, first + here, bytes.len() as u32, 0]);
        let out = 5 + (first + here) as usize;
        assert_eq!(beside_of(true, 2, u64::from(first + here)), 4 * out as u64);
        let got = run(&gpu, &r, Program::Normals, &bytes, &words, here.div_ceil(64), out);
        // (The first geometry writes the nought in front and how many there are.)
        assert_eq!(got[..12], [0, 0, 0, first, first + here, 0, 0, 0, 0, 0, 0, 0]);
        let got = &got[12..];
        if turned > 0.0 {
            assert_eq!(got[..3], [0, 0x7fff_7fff, 0x7fff]);
        }
        assert_eq!(got[3..6], [0x8000_8000; 3]);
        for (&word, v) in got.iter().zip(&all).skip(6) {
            let v = v.map(|[x, y, z]| [x, y, z * turned].map(f64::from));
            let [a, b] = [1, 2].map(|c: usize| std::array::from_fn::<f64, 3, _>(|i| v[c][i] - v[0][i]));
            let n = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
            let long = n.iter().map(|n| n * n).sum::<f64>().sqrt();
            if long < 100.0 {
                continue;
            }
            let off = told_back(word).iter().zip(n).map(|(&got, want)| (f64::from(got) - want / long).powi(2)).sum::<f64>().sqrt();
            // (A fiftieth of a degree. What the two numbers lose is a two hundred and fiftieth at the most, the rest is for the corners' own rounding.)
            assert!(off < 3.5e-4, "{word:#x} for {v:?}, {sign}: off by {off}");
        }
    }
    // One that knows corners alone finds no geometries there.
    let first = [0u32; 12].into_iter().chain([1, 0, 0, 1, FLOATS_3, 12, 0, 3, 0, 0, 0, 1, bytes.len() as u32, 0]).collect::<Vec<_>>();
    assert_eq!(run(&gpu, &r, Program::Normals, &bytes, &first, 1, 5), [0, 1, 0, 1, 0x8000_8000], "all of it lies in one point");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn files_go_small_switch_defaults_off() {
    assert!(!files_go_small(None, false) && !files_go_small(None, true));
    for off in ["", "0", "off", "false", "no"] {
        assert!(!files_go_small(Some(off), false) && !files_go_small(Some(off), true), "{off:?}");
    }
    for on in ["1", "on", "ON", "true", "yes", " 1 "] {
        assert!(files_go_small(Some(on), false) && !files_go_small(Some(on), true), "{on:?}: not on a Radeon");
    }
}

/// (0x14 is what the game's program writes for each structure of a file; 2 comes with [`Inputs::to_go_small`].)
#[test]
fn a_file_is_built_for_tracing_alone_where_the_card_has_room() {
    assert_eq!(ROOMY >> 20, 1536);
    for (flags, room, alone) in [(0x16, ROOMY, true), (0x16, ROOMY - 1, false), (0x14, u64::MAX, false), (0x06, u64::MAX, false), (0x17, u64::MAX, false)] {
        assert_eq!(for_tracing_alone(flags, room), alone, "{flags:#x} with {room}");
    }
    if std::env::var_os("XIAOHU_NATIVE_RAY_STILL_TRACED").is_none() {
        assert!(!still_ones_traced() && room_for_tracing().is_none());
    }
}

#[test]
fn normals_take_a_ninth_of_the_room_of_corners() {
    assert_eq!([beside_of(false, 1, 0), beside_of(true, 1, 0)], [12, 16]);
    assert_eq!([beside_of(false, 3, 1000), beside_of(true, 3, 1000)], [36_020, 4024]);
}

/// A pass before the first build is left out on a Radeon alone, and never where nothing will be built.
#[test]
fn structures_of_instances_are_built_as_the_switch_says() {
    assert_eq!([None, Some("0"), Some(" 1 "), Some("2"), Some("what")].map(Tops::said), [Tops::Traced, Tops::Traced, Tops::Asked, Tops::Between, Tops::Traced]);
    let of = |flags| [Tops::Traced, Tops::Asked, Tops::Between].map(|t| t.flags(flags));
    assert_eq!(of(FAST_BUILD | ALLOW_UPDATE), [FAST_TRACE | ALLOW_UPDATE, FAST_BUILD | ALLOW_UPDATE, ALLOW_UPDATE]);
    // (Only what the engine wants fast to build is touched, and never are both asked for: Direct3D takes one of them.)
    assert_eq!(of(FAST_TRACE), [FAST_TRACE; 3]);
    assert_eq!(of(0), [0; 3]);
}

#[test]
fn builds_wait_as_the_switch_says_and_an_rx_6000_has_nothing_beside_them() {
    let of = |value| [None, Some(Radeon::Rdna2), Some(Radeon::Later)].map(|radeon| Waits::said(value, radeon));
    assert_eq!([of(None), of(Some("0")), of(Some("what"))], [[Waits::All; 3]; 3]);
    assert_eq!(of(Some(" 1")), [Waits::Own; 3]);
    assert_eq!(of(Some("2")), [Waits::Beside, Waits::Own, Waits::Beside]);
}

/// What Direct3D takes: each stage does one of the accesses, and each access is one of the stages'. (Its table, as far as these go.)
#[test]
fn the_waits_of_builds_are_such_as_direct3d_takes() {
    let (written, read) = (D3D12_BARRIER_ACCESS_UNORDERED_ACCESS.0, D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0);
    let (from, to) = (D3D12_BARRIER_ACCESS_COPY_SOURCE.0, D3D12_BARRIER_ACCESS_COPY_DEST.0);
    let (structure, made) = (D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0, D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0);
    let may = [
        (D3D12_BARRIER_SYNC_COMPUTE_SHADING.0, written | read | structure | made),
        (D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0, read | structure | made),
        (D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0, structure | made),
        (D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO.0, written | structure),
        (D3D12_BARRIER_SYNC_COPY.0, from | to),
    ];
    for place in [Place::Unpacked, Place::Row, Place::Done, Place::DoneWithNotes] {
        for (sync, access) in place.between() {
            let of = may.iter().filter(|(stage, _)| sync.0 & stage != 0);
            assert_eq!(of.clone().fold(0, |all, (stage, _)| all | stage), sync.0, "{place:?}: a stage without a rule here");
            assert!(of.clone().all(|(_, may)| access.0 & may != 0), "{place:?}: a stage that does none of it");
            assert_eq!(of.fold(access.0, |left, (_, may)| left & !may), 0, "{place:?}: an access of no stage");
        }
    }
}

#[test]
fn only_a_radeon_with_rays_waits_for_a_first_build() {
    let Some(gpu) = Gpu::get() else { return };
    let mapper = crate::render::mapper::Mapper::new(&gpu.device).unwrap();
    for radeon in [None, Some(Radeon::Rdna2), Some(Radeon::Rdna3), Some(Radeon::Later)] {
        let r = Rays::on_a_card(&gpu.device, &mapper, super::super::card::rays_of(&gpu.device), radeon).expect("structures for rays");
        assert_eq!(r.waits_for_the_first_build(), r.on() && radeon.is_some() && unbuilt_is_left_out(), "{radeon:?}");
        let r = Rays::on_a_card(&gpu.device, &mapper, D3D12_RAYTRACING_TIER_1_0.0, radeon).expect("the books of it");
        assert!(!r.waits_for_the_first_build(), "{radeon:?}");
    }
}

/// A card that builds structures but traces from no ordinary program (DXR 1.0), and one with no ray tracing at all: the engine gets memory for the
/// structures it insists on, nothing is built, and there is an address for "no scene".
#[test]
fn a_card_without_rays_has_room_for_what_nobody_builds() {
    let Some(gpu) = Gpu::get() else { return };
    for tier in [0, D3D12_RAYTRACING_TIER_1_0.0] {
        let r = Rays::on_a_card(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap(), tier, None).expect("the books of it");
        assert!(!r.on(), "tier {tier}");
        assert!(r.nothing % ALIGN == 0 && r.least > 0 && r.nothing != 0);
        assert_eq!(r.of_no_table(), 0);
        let at = r.take(1000).unwrap();
        assert!(r.holds(at) && at != r.nothing && r.at(at) == Some((1000, None)));
        let all = [triangles([0, 6], [0, 3], 0, 0x1000, 12)];
        let sizes = r.sizes(&Inputs::new(BOTTOM, 0, 1, 0), &all);
        assert!(sizes[0] > 0 && (tier != 0 || sizes == [NOBODY; 3]), "tier {tier}: {sizes:?}");
        assert!(r.given_back(at, ""));
    }
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn cached_unpacked_ibs_reuse_and_follow_compaction() {
    let Some((gpu, off)) = rays() else { return };
    assert!(off.ib_cache.is_none(), "off by default: no ib_cache memory");
    let a_off = off.take(4096).unwrap();
    assert_eq!(off.cached_ib(a_off, 0, (0x1000, 300, 200, false), 1024, true, 1), None);
    assert!(off.given_back(a_off, ""));

    TEST_REFIT_CACHE.set(true);
    let r = Rays::new(&gpu.device, &crate::render::mapper::Mapper::new(&gpu.device).unwrap()).expect("structures for rays");
    TEST_REFIT_CACHE.set(false);
    assert!(r.ib_cache.is_some());

    let (a, b) = (r.take(4096).unwrap(), r.take(4096).unwrap());
    let key = (0x1000u64, 300u32, 200u32, false);
    let (va1, hit1) = r.cached_ib(a, 0, key, 1024, false, 10).unwrap();
    assert!(!hit1 && va1 != 0);
    // Same recording list may reuse immediately; another list may not until the first list is handed over.
    assert_eq!(r.cached_ib(a, 0, key, 1024, true, 10), Some((va1, true)));
    let (va2, hit2) = r.cached_ib(a, 0, key, 1024, true, 11).unwrap();
    assert!(!hit2 && va2 != 0);
    ran(11);
    assert_eq!(r.cached_ib(a, 0, key, 1024, true, 12), Some((va2, true)));

    let is = Built { flags: ALLOW_UPDATE | ALLOW_COMPACTION, sum: 7, small: false, update_scratch: 2048 };
    r.built(a, is, 0, None);
    r.made_small(a, b);
    assert_eq!(r.at(b), Some((4096, Some(Built { small: true, ..is }))));
    assert_eq!(r.cached_ib(b, 0, key, 1024, true, 13), Some((va2, true)));

    r.clear_cached_ibs(b);
    let (_, hit3) = r.cached_ib(b, 0, key, 1024, true, 13).unwrap();
    assert!(!hit3);

    assert!(r.given_back(a, "") && r.given_back(b, ""));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn refit_source_requires_submitted_build_list_when_enabled() {
    let Some((gpu, r)) = rays() else { return };
    let (a, b) = (r.take(4096).unwrap(), r.take(4096).unwrap());
    let is = Built { flags: ALLOW_UPDATE | ALLOW_COMPACTION, sum: 9, small: false, update_scratch: 0 };
    r.built(a, is, 0, None);

    // Off by default: cross-list refit is allowed without queue handover.
    r.built_on(a, 501);
    assert!(r.source_submitted(a, 502));

    TEST_REFIT_SUBMITTED.set(true);
    r.built_on(a, 503);
    // Same recording list may refit immediately; another list must wait until list 503 is handed over.
    assert!(r.source_submitted(a, 503));
    assert!(!r.source_submitted(a, 504));
    // Compaction carries the build-list handover handle to the compacted destination.
    r.made_small(a, b);
    assert!(!r.source_submitted(b, 504));
    handed::over(503);
    assert!(r.source_submitted(b, 504));
    // A discarded build list never becomes a valid refit source for another list.
    r.built_on(b, 505);
    handed::lost(505);
    assert!(!r.source_submitted(b, 506));
    TEST_REFIT_SUBMITTED.set(false);

    assert!(r.given_back(a, "") && r.given_back(b, ""));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// Until the list with the engine's own build is handed over, a list beside it may run in front of it: it gets the one we built, and what that names stays.
#[test]
fn a_list_beside_the_engines_build_gets_the_one_we_built() {
    let Some((gpu, r)) = rays() else { return };
    r.files_small.store(true, Relaxed);
    let quiet = r.used();
    let is = Built { flags: FAST_TRACE, sum: 1, small: false, update_scratch: 0 };
    let of = Inputs::new(TOP, FAST_TRACE, 1, 0);
    let engines = |list: u64, top: u64| {
        r.built(top, is, 0, Some(list));
        r.keeps_these(top, r.keeps_instances(&of, || Some(vec![0])).expect("room for one"));
    };
    let top = r.take(4096).unwrap();
    // (Numbers no list has: other tests run beside this one.)
    engines(u64::MAX - 11, top);
    assert_eq!(r.reads(top, u64::MAX - 20), Some(top), "there is no other yet");
    handed::over(u64::MAX - 11);
    r.frame();
    assert!(r.stale().is_empty(), "nothing has moved");
    // Something moves, and the engine leaves off building it.
    let piece = r.structures.take(256).unwrap();
    {
        let mut s = r.small();
        s.old.push_back((r.frame.load(Relaxed), piece, 256));
        s.waits += 256;
    }
    (0..AGAIN).for_each(|_| r.frame());
    assert_eq!((r.stale(), r.small().waits), (vec![top - r.structures.va], 256));
    let (_, ours) = r.again_at(top - r.structures.va, 4096, u64::MAX - 12).expect("what it was built of");
    assert!(r.stale().is_empty(), "once is enough");
    handed::over(u64::MAX - 12);
    assert_eq!(r.reads(top, u64::MAX - 20), Some(top), "the card is not through with it");
    (0..=super::super::field::FRAMES).for_each(|_| r.frame());
    assert_eq!((r.reads(top, u64::MAX - 20), r.small().waits), (Some(ours), 0));
    // The engine's own again: the list that builds it reads that, those beside it do not.
    engines(u64::MAX - 13, top);
    assert_eq!([u64::MAX - 13, u64::MAX - 20].map(|list| r.reads(top, list)), [Some(top), Some(ours)]);
    // That list never runs, and the next one does.
    handed::lost(u64::MAX - 13);
    assert_eq!(r.reads(top, u64::MAX - 20), Some(ours));
    engines(u64::MAX - 14, top);
    handed::over(u64::MAX - 14);
    assert_eq!(r.reads(top, u64::MAX - 20), Some(top));
    r.frame();
    assert_eq!(r.reads(top, u64::MAX - 20), Some(top));
    assert!(r.given_back(top, ""));
    (0..=super::super::field::FRAMES).for_each(|_| r.frame());
    assert_eq!(r.used(), quiet);
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// One it names is given back, and its address is somebody else's: it is not built again of that, and ours is as old as it is.
#[test]
fn a_structure_of_instances_is_not_built_again_of_what_is_somebody_elses() {
    use super::super::field::FRAMES;
    let Some((gpu, r)) = rays() else { return };
    r.files_small.store(true, Relaxed);
    let quiet = r.used();
    let is = Built { flags: FAST_TRACE, sum: 1, small: false, update_scratch: 0 };
    let of = Inputs::new(TOP, FAST_TRACE, 2, 0);
    let frames = |n: u64| (0..n).for_each(|_| r.frame());
    let moves = || {
        let piece = r.structures.take(256).unwrap();
        let mut s = r.small();
        s.old.push_back((r.frame.load(Relaxed), piece, 256));
        s.waits += 256;
    };
    let (file, top) = (r.take(4096).unwrap(), r.take(4096).unwrap());
    let at = top - r.structures.va;
    r.built(file, is, 0, None);
    r.built(top, is, 0, Some(u64::MAX - 41));
    r.keeps_these(top, r.keeps_instances(&of, || Some(vec![file, 0])).expect("room for two"));
    handed::over(u64::MAX - 41);
    r.frame();
    moves();
    frames(AGAIN);
    assert_eq!(r.stale(), [at], "all it names is there");
    let (_, ours) = r.again_at(at, 4096, u64::MAX - 42).expect("what it was built of");
    handed::over(u64::MAX - 42);
    frames(FRAMES + 1);
    assert_eq!(r.reads(top, u64::MAX - 50), Some(ours));
    // The file goes, and another comes to its place.
    assert!(r.given_back(file, ""));
    frames(FRAMES + 1);
    assert_eq!(r.take(4096), Some(file));
    moves();
    frames(AGAIN);
    assert!(r.stale().is_empty() && r.kept_of(at).is_none());
    assert!(r.keeps_instances(&of, || Some(vec![file + 256, 0])).is_none(), "nobody's");
    assert!(r.keeps_instances(&of, || Some(vec![file, 0])).is_none(), "not built yet");
    assert!(files_go_small(Some(" Radeon "), true), "whoever wants to try it there");
    // Ours names the place that moved since. That stays for as long as it is read, and then ours goes with it.
    assert_eq!((r.reads(top, u64::MAX - 50), r.small().waits), (Some(ours), 256));
    frames(IN_USE + 1);
    assert_eq!((r.reads(top, u64::MAX - 50), r.small().waits), (None, 0));
    r.built(top, is, 0, Some(u64::MAX - 43));
    handed::over(u64::MAX - 43);
    assert_eq!(r.reads(top, u64::MAX - 50), Some(top));
    r.frame();
    assert!(r.given_back(top, "") && r.given_back(file, ""));
    frames(FRAMES + 1);
    assert_eq!(r.used(), quiet);
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// Switched off nothing is kept, nothing is looked for, and the engine's address is what programs get.
#[test]
fn without_small_files_a_structure_of_instances_is_what_it_was() {
    let Some((_gpu, r)) = rays() else { return };
    if std::env::var_os("XIAOHU_NATIVE_RT_SMALL_FILES").is_some() {
        return;
    }
    let top = r.take(4096).unwrap();
    r.built(top, Built { flags: FAST_TRACE, sum: 1, small: false, update_scratch: 0 }, 0, Some(u64::MAX - 31));
    assert!(r.keeps_instances(&Inputs::new(TOP, FAST_TRACE, 1, 0), || panic!("nobody reads them")).is_none());
    for _ in 0..2 * AGAIN {
        r.frame();
        assert!(r.stale().is_empty() && r.reads(top, 1) == Some(top));
    }
    assert!(!r.line().contains("built again by us"));
}

#[test]
fn ray_builds_fast_narrows_waits_unless_explicitly_set() {
    // Default off: stays Waits::All.
    assert_eq!(effective_waits_of(Waits::All, None, false), Waits::All);
    assert_eq!(effective_waits_of(Waits::All, Some(Radeon::Rdna2), false), Waits::All);
    // On: Waits::Beside everywhere except RX 6000 (Waits::Own).
    assert_eq!(effective_waits_of(Waits::All, None, true), Waits::Beside);
    assert_eq!(effective_waits_of(Waits::All, Some(Radeon::Rdna3), true), Waits::Beside);
    assert_eq!(effective_waits_of(Waits::All, Some(Radeon::Rdna2), true), Waits::Own);
    // Explicit XIAOHU_NATIVE_STRUCTURE_WAITS wins over the part.
    assert_eq!(effective_waits_of(Waits::Own, None, true), Waits::Own);
    assert_eq!(effective_waits_of(Waits::Own, None, false), Waits::Own);
    assert_eq!(effective_waits_of(Waits::Beside, None, false), Waits::Beside);
    // Place::DoneWithNotes adds COPY/COPY_DEST before without dropping any Done bits.
    let [done_before, done_after] = Place::Done.between();
    let [notes_before, notes_after] = Place::DoneWithNotes.between();
    assert_eq!(notes_after, done_after);
    assert_eq!(notes_before.0, done_before.0 | D3D12_BARRIER_SYNC_COPY);
    assert_eq!(notes_before.1, done_before.1 | D3D12_BARRIER_ACCESS_COPY_DEST);
}

/// Packed triangle data whose blocks and 16-bit corner numbers cross a 64 KiB tile border,
/// executed on Windows' software renderer (WARP) with the D3D12 debug layer and GPU-based validation.
/// Maps only the tiles covered by the length reported for the packed buffer; fails when the length
/// omits blocks/numbers (leaving tile 1 unmapped), passes once the true packed length is shown and
/// `end` stays within what was shown.
#[test]
fn packed_triangles_crossing_tile_border_on_warp_gbv() {
    let Some(gpu) = Gpu::warp_gbv() else { return };
    const TILE: u64 = 64 << 10;
    // Build made-up packed buffer: 4 blocks (64 B), 4 triangle words (16 B), 12 u16 corner numbers (24 B) = 116 B.
    let mut words = vec![4u32, 4, 0];
    for b in 0..4u32 {
        words.extend([0u32, 3 * b, 0, 0]);
    }
    for b in 0..4u32 {
        words.push((b << 21) | (1 << 7) | (2 << 14));
    }
    for pair in 0..6u32 {
        words.push((2 * pair) | ((2 * pair + 1) << 16));
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    assert_eq!(bytes.len(), 116);
    let want = unpacked(&bytes, 4, 12, false);
    assert_eq!(want, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);

    // Place the packed buffer 32 bytes before the 64 KiB tile border so only the header + part of block 0
    // sit in tile 0, while blocks 1..3, all triangle words, and all 16-bit numbers lie in tile 1.
    let offset = TILE - 32;
    let geom = triangles([PACKED, FLOATS_3], [12, 12], bytes.as_ptr() as u64, 0x1000, 12);
    // True length from the packed head + block records, clamped to the buffer's own size.
    let shown_len = geom.packed_bytes(
        bytes.as_ptr() as u64,
        |at, dst| {
            let rel = (at - bytes.as_ptr() as u64) as usize;
            if rel + dst.len() <= bytes.len() {
                dst.copy_from_slice(&bytes[rel..rel + dst.len()]);
                true
            } else {
                false
            }
        },
        |_| Some(bytes.len() as u64),
    );
    assert_eq!(shown_len, bytes.len() as u64);
    let tiles_to_map = (offset + shown_len).div_ceil(TILE) as u32;
    assert_eq!(tiles_to_map, 2);

    // Create a 2-tile reserved resource on WARP and map ONLY `tiles_to_map` tiles.
    let desc = buffer_desc(2 * TILE, D3D12_RESOURCE_FLAG_NONE);
    let mut reserved: Option<ID3D12Resource> = None;
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain D3D12 reserved-resource, heap, tile mapping, and compute dispatch on WARP.
    let (reserved, signature, pso) = unsafe {
        gpu.device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut reserved).expect("reserved");
        let reserved = reserved.expect("reserved");
        let hdesc = D3D12_HEAP_DESC {
            SizeInBytes: u64::from(tiles_to_map) * TILE,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            ..Default::default()
        };
        gpu.device.CreateHeap(&hdesc, &mut heap).expect("tile heap");
        let heap = heap.expect("tile heap");
        let region = D3D12_TILED_RESOURCE_COORDINATE { X: 0, Y: 0, Z: 0, Subresource: 0 };
        let size = D3D12_TILE_REGION_SIZE { NumTiles: tiles_to_map, UseBox: false.into(), Width: tiles_to_map, Height: 1, Depth: 1 };
        let flags = D3D12_TILE_RANGE_FLAG_NONE;
        let range_offset = 0u32;
        gpu.queue.UpdateTileMappings(&reserved, 1, Some(&region), Some(&size), Some(&heap), 1, Some(&flags), Some(&range_offset), Some(&tiles_to_map), D3D12_TILE_MAPPING_FLAG_NONE);
        let signature: ID3D12RootSignature = gpu.device.CreateRootSignature(0, CODE[0]).expect("root sig");
        let mut pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: CODE[0].as_ptr().cast(), BytecodeLength: CODE[0].len() },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = gpu.device.CreateComputePipelineState(&pso_desc).expect("pso");
        std::mem::ManuallyDrop::drop(&mut pso_desc.pRootSignature);
        // Keep heap alive until after dispatch by leaking into drop scope below.
        let _keep = heap;
        let copy_len = (bytes.len() as u64).min(u64::from(tiles_to_map) * TILE - offset);
        gpu.write_buffer(&reserved, offset, &bytes[..copy_len as usize]);
        let to = own_buffer(&gpu.device, 256).expect("out");
        let end = (u64::from(tiles_to_map) * TILE - offset).min(shown_len.next_multiple_of(4)) as u32 & !3;
        let constants = [4u32, 0, end, 12, 0];
        let from_va = reserved.GetGPUVirtualAddress() + offset;
        gpu.run(|l| {
            l.SetComputeRootSignature(&signature);
            l.SetPipelineState(&pso);
            l.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(1, from_va);
            l.SetComputeRootShaderResourceView(2, from_va);
            l.SetComputeRootUnorderedAccessView(3, to.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(4, to.GetGPUVirtualAddress());
            l.Dispatch(1, 1, 1);
        });
        let got_words: Vec<u32> = gpu.read_buffer(&to, 0, 24).chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
        let got: Vec<u16> = got_words.iter().flat_map(|w| [*w as u16, (*w >> 16) as u16]).collect();
        let said = gpu.complaints();
        assert!(said.is_empty(), "WARP debug/GBV complaints: {}", said.join(" | "));
        assert_eq!(got, want, "packed buffer crossing tile border must unpack all triangles (shown_len={shown_len}, tiles={tiles_to_map})");
        (reserved, signature, pso)
    };
    drop((reserved, signature, pso));
}

/// Checks `Geometry::packed_bytes` edge cases: exact block+16-bit tail sizing, fallback to the
/// title's buffer size when memory is not CPU-readable, and clamping to the buffer cap.
#[test]
fn packed_bytes_handles_blocks_tail_unreadable_and_cap() {
    let mut words = vec![3u32, 5, 0];
    // 3 blocks: block 2 starts at corner index 6 (u16), followed by 5 triangle words.
    // 7-bit local corner indices add 0..=127 to `first`, so max 16-bit tail = 2 * (6 + 128) = 268 B.
    // Total: 12 + 3*16 + 5*4 + 268 = 348 bytes.
    words.extend([0u32, 0, 0, 0]);
    words.extend([0u32, 3, 0, 0]);
    words.extend([0u32, 6, 0, 0]);
    let head_bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let g = triangles([PACKED, FLOATS_3], [15, 15], 0x1000, 0x2000, 15);
    let exact = g.packed_bytes(
        0x1000,
        |at, dst| {
            let rel = (at - 0x1000) as usize;
            if rel + dst.len() <= head_bytes.len() {
                dst.copy_from_slice(&head_bytes[rel..rel + dst.len()]);
                true
            } else {
                false
            }
        },
        |_| None,
    );
    assert_eq!(exact, 348);
    // Clamped to buffer cap when the title's buffer is tighter than the conservative 64-index tail.
    let capped = g.packed_bytes(
        0x1000,
        |at, dst| {
            let rel = (at - 0x1000) as usize;
            if rel + dst.len() <= head_bytes.len() {
                dst.copy_from_slice(&head_bytes[rel..rel + dst.len()]);
                true
            } else {
                false
            }
        },
        |_| Some(160),
    );
    assert_eq!(capped, 160);
    // Unreadable memory (e.g. card-only buffer): falls back to the title's buffer size when given,
    // never shrinking below the minimum header + triangle words.
    let unreadable = g.packed_bytes(0x1000, |_, _| false, |_| Some(512));
    assert_eq!(unreadable, 512);
    let unreadable_no_cap = g.packed_bytes(0x1000, |_, _| false, |_| None);
    assert_eq!(unreadable_no_cap, g.bytes()[0]);
    // Zero blocks / zero described falls back cleanly without underflow.
    let zero_head = [0u8; 12];
    let zero_len = g.packed_bytes(
        0x1000,
        |at, dst| {
            let rel = (at - 0x1000) as usize;
            if rel + dst.len() <= zero_head.len() {
                dst.copy_from_slice(&zero_head[rel..rel + dst.len()]);
                true
            } else {
                false
            }
        },
        |_| Some(400),
    );
    assert_eq!(zero_len, PACKED_HEAD);
    // Only what the list itself says is its length for good (`RAY_LENGTHS_KEPT`): its head and all of its blocks were read and say something. A bound
    // that stands in for it is asked for again.
    let read_of = |bytes: &[u8], at: u64, dst: &mut [u8]| {
        let rel = (at - 0x1000) as usize;
        let there = rel + dst.len() <= bytes.len();
        if there {
            dst.copy_from_slice(&bytes[rel..rel + dst.len()]);
        }
        there
    };
    assert_eq!(g.packed_length(0x1000, |at, dst| read_of(&head_bytes, at, dst), |_| None), (348, true));
    assert_eq!(g.packed_length(0x1000, |at, dst| read_of(&head_bytes, at, dst), |_| Some(160)), (160, true));
    assert_eq!(g.packed_length(0x1000, |at, dst| read_of(&head_bytes[..12], at, dst), |_| Some(512)), (512, false), "its blocks are not there");
    assert_eq!(g.packed_length(0x1000, |_, _| false, |_| Some(512)), (512, false));
    assert_eq!(g.packed_length(0x1000, |at, dst| read_of(&zero_head, at, dst), |_| Some(400)), (PACKED_HEAD, false), "nothing is in it yet");
    // A head that says more than fits anywhere, as one that is not written yet may: the buffer's room, for the moment.
    let wild: Vec<u8> = [0x1ffffu32, u32::MAX, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
    assert_eq!(g.packed_length(0x1000, |at, dst| read_of(&wild, at, dst), |_| Some(640)), (640, false));
    // Two lists are the same one where they lie at the same place with the same counts.
    let other = triangles([PACKED, FLOATS_3], [15, 15], 0x1040, 0x2000, 15);
    assert_eq!(g.packed_key(), triangles([PACKED, FLOATS_3], [15, 15], 0x1000, 0x3000, 15).packed_key());
    assert!(g.packed_key() != other.packed_key() && g.packed_key() != triangles([PACKED, FLOATS_3], [18, 15], 0x1000, 0x2000, 15).packed_key());
}

/// Cause 2: freed bottom-level structures wait until every living top-level scene has rebuilt (or been rebuilt to empty)
/// or been freed, preventing dangling BLAS addresses in stale scenes.
#[test]
fn freed_blas_is_held_until_living_scene_rebuilds_or_empties() {
    use super::super::field::FRAMES;
    let Some(gpu) = Gpu::get() else { return };
    let mapper = crate::render::mapper::Mapper::new(&gpu.device).unwrap();
    let was = TEST_HOLD_FREED.replace(Some(true));
    let r = Rays::on_a_card(&gpu.device, &mapper, D3D12_RAYTRACING_TIER_1_1.0, None).expect("rays");
    TEST_HOLD_FREED.set(was);
    assert!(r.hold_freed());
    let is = Built { flags: FAST_TRACE, sum: 1, small: false, update_scratch: 0 };
    let (blas, top) = (r.take(4096).unwrap(), r.take(4096).unwrap());
    r.built(blas, is, 0, None);
    r.built_with(top, is, 0, Some((u64::MAX - 71, 1)));
    handed::over(u64::MAX - 71);
    r.frame();

    // Free the BLAS while `top` is still alive with 1 instance.
    assert!(r.given_back(blas, ""));
    for _ in 0..(3 * FRAMES) {
        r.frame();
    }
    assert_eq!(r.counts.held_now.load(Relaxed), 1, "freed BLAS must stay held while scene has not rebuilt");
    let other = r.take(4096).unwrap();
    assert_ne!(other, blas, "held BLAS memory must not be reused yet");
    assert!(r.given_back(other, ""));
    // Empty-scene hook detects `top` still holds instances and needs an empty rebuild.
    assert!(r.scene_is_stale(&[top]));

    // Rebuild `top` to empty (0 instances): once handed over, `top` no longer holds back freed BLASes.
    r.built_with(top, is, 0, Some((u64::MAX - 72, 0)));
    handed::over(u64::MAX - 72);
    assert!(!r.scene_is_stale(&[top]));
    for _ in 0..(2 * FRAMES + 2) {
        r.frame();
    }
    assert_eq!(r.counts.held_now.load(Relaxed), 0, "freed BLAS must be released after scene rebuilds to empty");
    assert!(r.counts.held_released.load(Relaxed) >= 1);
    assert_eq!(r.counts.empty_scenes.load(Relaxed), 1);
    assert!(r.line().contains("freed waiting: 0"), "{}", r.line());
    assert_eq!(r.take(4096).unwrap(), blas, "released BLAS memory becomes reusable after Field::FRAMES");
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// Cause 3: default-heap Enhanced-Barriers `Places::Card` buffer updated with `WriteBufferImmediate` (`MARKER_OUT`)
/// and read as a root SRV by `Step::Instances` in the same command list on WARP + Debug Layer + GBV.
#[test]
fn places_card_write_immediate_and_instances_on_warp_gbv() {
    let Some(gpu) = Gpu::warp_gbv() else { return };
    if !supports_write_immediate(&gpu.device) {
        return;
    }
    let places = Places::new_card(&gpu.device, &gpu.queue, 4096).expect("card places");
    let base_va = 0x1_0000_0000u64;
    let slot = 4u64;
    let blas_va = base_va + slot * ALIGN;
    // One 64-byte instance descriptor referencing `blas_va` with identity transform.
    let mut inst = [0u32; 16];
    inst[0] = 1.0f32.to_bits();
    inst[5] = 1.0f32.to_bits();
    inst[10] = 1.0f32.to_bits();
    inst[12] = 0xFF00_0001; // mask = 0xFF, ID = 1
    inst[14] = blas_va as u32;
    inst[15] = (blas_va >> 32) as u32;
    let inst_bytes: Vec<u8> = inst.iter().flat_map(|w| w.to_le_bytes()).collect();

    let src = own_buffer(&gpu.device, 256).expect("src");
    let out_before = own_buffer(&gpu.device, 256).expect("out_before");
    let out_after = own_buffer(&gpu.device, 256).expect("out_after");
    let pool_before = own_buffer(&gpu.device, 256).expect("pool_before");
    let pool_after = own_buffer(&gpu.device, 256).expect("pool_after");
    gpu.write_buffer(&src, 0, &inst_bytes);

    // SAFETY: plain D3D12 compute PSO + WriteBufferImmediate + Enhanced Barriers on WARP+GBV.
    unsafe {
        let sig: ID3D12RootSignature = gpu.device.CreateRootSignature(0, INSTANCES_OF_RADEON).expect("sig");
        let mut pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(sig.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: INSTANCES_OF_RADEON.as_ptr().cast(), BytecodeLength: INSTANCES_OF_RADEON.len() },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = gpu.device.CreateComputePipelineState(&pso_desc).expect("pso");
        std::mem::ManuallyDrop::drop(&mut pso_desc.pRootSignature);
        let words = [1u32, 0, 0, base_va as u32, (base_va >> 32) as u32, (places.bytes() / 4) as u32, 0, 64];
        gpu.run(|l| {
            // 1. Read `places` as root SRV before WriteBufferImmediate -> entry is NOWHERE (0xFFFFFFFF), so instance is cleared.
            l.SetComputeRootSignature(&sig);
            l.SetPipelineState(&pso);
            l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(1, src.GetGPUVirtualAddress());
            l.SetComputeRootShaderResourceView(2, places.va());
            l.SetComputeRootUnorderedAccessView(3, pool_before.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(4, out_before.GetGPUVirtualAddress());
            l.Dispatch(1, 1, 1);

            // 2. Write `places[slot] = 0x1234` via WriteBufferImmediate (MARKER_OUT) with Enhanced pre/post barriers.
            assert!(note_with(l, Waits::Own, &[(places.va() + 4 * slot, 0x1234)]));
            places_post_barrier(l);

            // 3. Read `places` as root SRV again -> entry is 0x1234, so instance stays intact and pool gets 0x1234.
            l.SetComputeRootUnorderedAccessView(3, pool_after.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(4, out_after.GetGPUVirtualAddress());
            l.Dispatch(1, 1, 1);
        });
    }
    let read_u32 = |buf: &ID3D12Resource, off: u64| u32::from_le_bytes(gpu.read_buffer(buf, off, 4).try_into().unwrap());
    let read_u64 = |buf: &ID3D12Resource, off: u64| u64::from_le_bytes(gpu.read_buffer(buf, off, 8).try_into().unwrap());
    assert_eq!(read_u64(&out_before, 56), 0, "unbuilt slot must be masked out before WriteBufferImmediate");
    assert_eq!(read_u32(&pool_before, 0), NOWHERE);
    assert_eq!(read_u64(&out_after, 56), blas_va, "noted slot must resolve after WriteBufferImmediate");
    assert_eq!(read_u32(&pool_after, 0), 0x1234);
    let said = gpu.complaints();
    assert!(said.is_empty(), "WARP debug/GBV complaints: {}", said.join(" | "));
}

/// Cause 4: exact Enhanced Barriers (including `SYNC_EMIT_..._POSTBUILD_INFO` and `ALL_SHADING`)
/// validate with zero debug-layer / GBV complaints on WARP.
#[test]
fn exact_as_barriers_validate_cleanly_on_warp_gbv() {
    let Some(gpu) = Gpu::warp_gbv() else { return };
    let src = own_buffer(&gpu.device, 256).expect("src");
    let dst = own_buffer(&gpu.device, 256).expect("dst");
    gpu.run(|l| {
        // Record real GPU work before and after the barriers so D3D12 validates
        // every sync/access pair without emitting the barrier-only command-list warning.
        unsafe { l.CopyBufferRegion(&dst, 0, &src, 0, 16) };
        before_build_barrier(l);
        barrier(l);
        wait(l, Waits::Own, Place::Unpacked);
        wait(l, Waits::Own, Place::Row);
        wait(l, Waits::Own, Place::Done);
        wait(l, Waits::Own, Place::DoneWithNotes);
        before_trace_barrier(l);
        after_trace_barrier(l);
        unsafe { l.CopyBufferRegion(&dst, 16, &src, 16, 16) };
    });
    let said = gpu.complaints();
    assert!(said.is_empty(), "WARP debug/GBV complaints: {}", said.join(" | "));
}

/// Cause 4: `XIAOHU_NATIVE_RT_PLACED` creates a single placed structure buffer sized to the requested span
/// without reserved resources or tile mappings.
#[test]
fn placed_structures_switch_uses_placed_field_span() {
    let Some(gpu) = Gpu::get() else { return };
    let mapper = crate::render::mapper::Mapper::new(&gpu.device).unwrap();
    let was = TEST_PLACED.replace(Some(64 << 20));
    let r = Rays::new(&gpu.device, &mapper).expect("placed rays");
    TEST_PLACED.set(was);
    assert_eq!(r.structures.span, 64 << 20);
    assert_eq!(r.structures.bytes().1, 64 << 20);
    assert_eq!(r.places.bytes(), list_of(r.on(), short_list(), 64 << 20));
    let a = r.take(4096).expect("piece");
    assert!(r.holds(a));
    assert!(!r.holds(r.structures.va + (64 << 20)));
    assert!(r.given_back(a, ""));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// With ray tracing off (`!on`), neither NVIDIA nor Radeon enables `hold_freed`, card-only `Places::Card`,
/// or `XIAOHU_NATIVE_RT_PLACED`, even if their switches are forced on.
#[test]
fn rays_off_disables_hold_freed_places_card_and_placed_on_nvidia_and_radeon() {
    use super::super::card::Radeon;
    let Some(gpu) = Gpu::get() else { return };
    let mapper = crate::render::mapper::Mapper::new(&gpu.device).unwrap();
    let was_hold = TEST_HOLD_FREED.replace(Some(true));
    let was_card = TEST_BY_CARD.replace(Some(true));
    let was_placed = TEST_PLACED.replace(Some(64 << 20));
    for radeon in [None, Some(Radeon::Rdna2), Some(Radeon::Rdna3), Some(Radeon::Later)] {
        let r = Rays::on_a_card(&gpu.device, &mapper, D3D12_RAYTRACING_TIER_1_0.0, radeon).expect("rays off");
        assert!(!r.on(), "radeon={radeon:?}");
        assert!(!r.hold_freed(), "hold_freed must be off when rays are off ({radeon:?})");
        assert!(!r.by_card, "by_card must be off when rays are off ({radeon:?})");
        assert!(r.places.cpu().is_some(), "places must stay mapped when rays are off ({radeon:?})");
        assert_eq!(r.structures.span, SPAN, "placed heap must not be allocated when rays are off ({radeon:?})");
        let a = r.take(4096).expect("piece");
        assert!(!r.scene_is_stale(&[a]));
        assert!(r.given_back(a, ""));
        assert_eq!(r.counts.held_now.load(Relaxed), 0, "freed structures must not be held when rays are off ({radeon:?})");
        r.frame();
    }
    TEST_PLACED.set(was_placed);
    TEST_BY_CARD.set(was_card);
    TEST_HOLD_FREED.set(was_hold);
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// When ray tracing is off (`!on`), `ib_cache` stays unallocated even with refit caching requested;
/// when on, `cached_ib_hits` matches only ready packed entries with identical keys and `Rays::line` reports reuse.
#[test]
fn rays_off_skips_ib_cache_and_cached_ib_hits_matches_ready_entries() {
    let Some(gpu) = Gpu::get() else { return };
    let mapper = crate::render::mapper::Mapper::new(&gpu.device).unwrap();
    let was = TEST_REFIT_CACHE.replace(true);
    let off = Rays::on_a_card(&gpu.device, &mapper, D3D12_RAYTRACING_TIER_1_0.0, None).expect("rays off");
    assert!(!off.on() && off.ib_cache.is_none(), "ib_cache must stay None when rays are off");
    let r = Rays::new(&gpu.device, &mapper).expect("rays on");
    TEST_REFIT_CACHE.set(was);
    assert!(r.ib_cache.is_some());

    let blas = r.take(4096).unwrap();
    let packed = triangles([PACKED, FLOATS_3], [300, 200], 0x1000, 0x2000, 12);
    let plain = triangles([NUMBERS_16, FLOATS_3], [300, 200], 0x1000, 0x2000, 12);
    let moved = triangles([PACKED, FLOATS_3], [300, 200], 0x1040, 0x2000, 12);
    let turned = triangles([PACKED, FLOATS_3], [300, 200], 0x1000, 0x2000, 0x800c);
    let bytes = packed.unpacked()[0];
    let key = (packed.numbers_at(), packed.triangles(), packed.counts().1, packed.turned());
    let (va, hit) = r.cached_ib(blas, 0, key, bytes, false, 901).unwrap();
    assert!(!hit && va != 0);

    // Same recording list hits; another list misses until list 901 is handed over; plain geometry never hits.
    assert_eq!(r.cached_ib_hits(blas, &[packed, plain], 901), vec![Some(va), None]);
    assert_eq!(r.cached_ib_hits(blas, &[packed, plain], 902), vec![None, None]);
    ran(901);
    assert_eq!(r.cached_ib_hits(blas, &[packed, plain], 902), vec![Some(va), None]);
    // Mismatched source address or winding misses.
    assert_eq!(r.cached_ib_hits(blas, &[moved], 902), vec![None]);
    assert_eq!(r.cached_ib_hits(blas, &[turned], 902), vec![None]);

    // Log line stays quiet at 0 and reports cached/shared unpack skips when non-zero.
    assert!(!r.line().contains("cached indices reused"));
    assert!(!r.line().contains("shared in batch"));
    r.counts.ib_cached.store(12, Relaxed);
    assert!(r.line().contains("12 cached indices reused"), "{}", r.line());
    r.counts.unpacked_shared.store(3, Relaxed);
    assert!(r.line().contains("12 cached indices reused, 3 shared in batch"), "{}", r.line());
    r.counts.ib_cached.store(0, Relaxed);
    assert!(r.line().contains("3 shared in batch"), "{}", r.line());
    r.counts.unpacked_shared.store(0, Relaxed);

    assert!(r.given_back(blas, ""));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

/// `RAY_STILL_TRACE` promotes long-lived static compacted BLASes (`FAST_BUILD | ALLOW_COMPACTION`, no `ALLOW_UPDATE`) to
/// `FAST_TRACE | ALLOW_COMPACTION`, drops `MINIMIZE_MEMORY` on static file BLASes while `ROOMY` is free, and leaves TLAS,
/// updatable/skinned BLASes, and uncompacted `FAST_BUILD` structures untouched.
#[test]
fn ray_still_trace_promotes_static_compacted_and_file_flags_only() {
    // Off: every flag combination stays unchanged.
    for &(kind, flags) in &[
        (BOTTOM, FAST_BUILD | ALLOW_COMPACTION),
        (BOTTOM, FAST_BUILD | ALLOW_COMPACTION | MINIMIZE_MEMORY),
        (BOTTOM, FAST_BUILD | ALLOW_UPDATE | ALLOW_COMPACTION),
        (BOTTOM, FAST_BUILD),
        (BOTTOM, FAST_TRACE | MINIMIZE_MEMORY),
        (TOP, FAST_BUILD | ALLOW_COMPACTION),
    ] {
        assert_eq!(promote_still_flags(kind, flags, false), flags, "{kind} {flags:#x}");
    }
    // On: only static compactable `FAST_BUILD` bottom-level structures promote to `FAST_TRACE`.
    assert_eq!(promote_still_flags(BOTTOM, FAST_BUILD | ALLOW_COMPACTION, true), FAST_TRACE | ALLOW_COMPACTION);
    assert_eq!(promote_still_flags(BOTTOM, FAST_BUILD | ALLOW_COMPACTION | MINIMIZE_MEMORY, true), FAST_TRACE | ALLOW_COMPACTION);
    // Dynamic/skinned (`ALLOW_UPDATE`), uncompacted `FAST_BUILD`, static file (`0x14`), and TLAS stay untouched.
    assert_eq!(promote_still_flags(BOTTOM, FAST_BUILD | ALLOW_UPDATE, true), FAST_BUILD | ALLOW_UPDATE);
    assert_eq!(promote_still_flags(BOTTOM, FAST_BUILD | ALLOW_UPDATE | ALLOW_COMPACTION, true), FAST_BUILD | ALLOW_UPDATE | ALLOW_COMPACTION);
    assert_eq!(promote_still_flags(BOTTOM, FAST_BUILD, true), FAST_BUILD);
    assert_eq!(promote_still_flags(BOTTOM, FAST_TRACE | MINIMIZE_MEMORY, true), FAST_TRACE | MINIMIZE_MEMORY);
    assert_eq!(promote_still_flags(TOP, FAST_BUILD | ALLOW_COMPACTION, true), FAST_BUILD | ALLOW_COMPACTION);
    // Static file `MINIMIZE_MEMORY` stripping requires `ROOMY` free and `!ALLOW_UPDATE`.
    assert!(file_for_tracing_alone(FAST_TRACE | MINIMIZE_MEMORY, ROOMY));
    assert!(file_for_tracing_alone(FAST_TRACE | MINIMIZE_MEMORY | ALLOW_COMPACTION, ROOMY));
    assert!(!file_for_tracing_alone(FAST_TRACE | MINIMIZE_MEMORY, ROOMY - 1));
    assert!(!file_for_tracing_alone(FAST_TRACE | MINIMIZE_MEMORY | ALLOW_UPDATE, u64::MAX));
    assert!(!file_for_tracing_alone(FAST_TRACE, u64::MAX));
    // `Inputs::wanted` vs `wanted_raw` reflects `TEST_STILL_TRACE` and requires `ROOMY` free VRAM.
    let still_fb = Inputs::new(BOTTOM, FAST_BUILD | ALLOW_COMPACTION, 1, 0);
    let skinned = Inputs::new(BOTTOM, FAST_BUILD | ALLOW_UPDATE | ALLOW_COMPACTION, 1, 0);
    let was = TEST_STILL_TRACE.replace(Some(false));
    let was_room = TEST_ROOM.replace(Some(ROOMY));
    assert_eq!(still_fb.wanted(), FAST_BUILD | ALLOW_COMPACTION);
    assert_eq!(still_fb.wanted_raw(), FAST_BUILD | ALLOW_COMPACTION);
    TEST_STILL_TRACE.set(Some(true));
    assert_eq!(still_fb.wanted(), FAST_TRACE | ALLOW_COMPACTION);
    assert_eq!(still_fb.wanted_raw(), FAST_BUILD | ALLOW_COMPACTION);
    assert_eq!(skinned.wanted(), FAST_BUILD | ALLOW_UPDATE | ALLOW_COMPACTION);
    TEST_ROOM.set(Some(ROOMY - 1));
    assert_eq!(still_fb.wanted(), FAST_BUILD | ALLOW_COMPACTION);
    TEST_ROOM.set(was_room);
    TEST_STILL_TRACE.set(was);
}

/// Without `RT_SMALL_FILES`, `RAY_STILL_TRACE` strips `MINIMIZE_MEMORY` on static file BLASes when `ROOMY` is free,
/// records it on `Taken` so `of_file_at` keeps matching allocation flags even across a live toggle, and logs it in `Rays::line`.
#[test]
fn ray_still_trace_strips_file_minimize_memory_without_small_files() {
    let Some((gpu, r)) = rays() else { return };
    if r.files_small.load(Relaxed) {
        return;
    }
    let plain = triangles([NUMBERS_16, FLOATS_3], [300, 200], 0x10, 0x20, 12);
    let of = Inputs::new(BOTTOM, FAST_TRACE | MINIMIZE_MEMORY, 1, std::ptr::from_ref(&plain) as u64);
    let was_trace = TEST_STILL_TRACE.replace(Some(true));
    let was_room = TEST_ROOM.replace(Some(ROOMY));
    // SAFETY: stack `Inputs` and `Geometry` alive for the call.
    let a = unsafe { r.take_of_file(std::ptr::from_ref(&of) as usize) }.expect("file blas");
    // Even after toggling the part off, `of_file_at` remembers the allocation had `MINIMIZE_MEMORY` stripped.
    TEST_STILL_TRACE.set(Some(false));
    assert_eq!(r.of_file_at(a, of).flags, FAST_TRACE);
    assert_eq!(r.counts.still_trace_files.load(Relaxed), 1);
    assert!(r.line().contains("still_trace: 1 files without minimize-memory"), "{}", r.line());
    // Below `ROOMY`, `MINIMIZE_MEMORY` stays intact.
    TEST_STILL_TRACE.set(Some(true));
    TEST_ROOM.set(Some(ROOMY - 1));
    // SAFETY: stack `Inputs` and `Geometry` alive for the call.
    let b = unsafe { r.take_of_file(std::ptr::from_ref(&of) as usize) }.expect("file blas tight");
    assert_eq!(r.of_file_at(b, of).flags, FAST_TRACE | MINIMIZE_MEMORY);
    assert_eq!(r.counts.still_trace_files.load(Relaxed), 1);
    TEST_ROOM.set(was_room);
    TEST_STILL_TRACE.set(was_trace);
    assert!(r.given_back(a, "") && r.given_back(b, ""));
    let said = gpu.complaints();
    assert!(said.is_empty(), "{}", said.join(" | "));
}

#[test]
fn ib_cache_wanted_gates_auto_allocation_by_vram_tier() {
    // Explicit XIAOHU_NATIVE_BLAS_REFIT_CACHE=1 allocates on any card; RAY_BUILDS_FAST alone requires >= 11 GiB (12 GB+).
    assert!(ib_cache_wanted(true, false, 0));
    assert!(ib_cache_wanted(true, true, 7_891 << 20));
    assert!(!ib_cache_wanted(false, true, 0));
    assert!(!ib_cache_wanted(false, true, 7_891 << 20));
    assert!(!ib_cache_wanted(false, true, 8_192 << 20));
    assert!(!ib_cache_wanted(false, true, 10_053 << 20));
    assert!(ib_cache_wanted(false, true, 12_086 << 20));
    assert!(!ib_cache_wanted(false, false, 16_376 << 20));
}
