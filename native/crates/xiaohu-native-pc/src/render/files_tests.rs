//! What the engine, the storage queue and the slots see of the files' textures, with the card's own bytes read back.

use std::sync::atomic::AtomicBool;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use super::super::files_tiles::tests::{described, painted};
use super::super::testgpu::Gpu;
use super::*;

/// A name the books give a texture.
pub(in super::super) const NAME: u64 = HANDLE | 5;

/// What slots were told: which, in which turn, the first level and number of levels it shows (`None`: nothing), and whether more is coming.
type Said = (u32, u32, Option<(u32, u32)>, bool);

#[derive(Default)]
struct Slots {
    turns: Mutex<HashMap<u32, u32>>,
    said: Mutex<Vec<Said>>,
    left: Mutex<Vec<(u32, u32)>>,
    awaited: Mutex<Vec<(u32, u32)>>,
}

impl Shows for Slots {
    fn there(&self, slot: u32, turn: u32) -> bool {
        lock(&self.turns).get(&slot).is_none_or(|t| *t == turn)
    }
    fn arrived(&self, slot: u32, turn: u32, now: &dyn Fn() -> Seen) {
        let (what, coming) = match now() {
            Seen::Here { what, coming } => (what, coming),
            Seen::Coming => (None, true),
            Seen::Nothing => (None, false),
        };
        lock(&self.said).push((slot, turn, what.map(|t| (t.words[4], t.words[5])), coming));
    }
    fn left(&self, slot: u32, turn: u32) {
        lock(&self.left).push((slot, turn));
    }
    fn awaited(&self, slot: u32, turn: u32, now: &dyn Fn() -> bool) {
        if now() {
            lock(&self.awaited).push((slot, turn));
        }
    }
}

/// A texture of the files as the engine knows it, and what is really in it.
struct File {
    key: Key,
    layout: Layout,
    tiled: Vec<u8>,
    pieces: BTreeMap<(u32, u32), Vec<u8>>,
}

impl File {
    fn new(key: Key, seed: u32) -> File {
        let layout = tiles::layout(&key).expect("a layout");
        let (tiled, pieces) = painted(&layout, seed);
        File { key, layout, tiled, pieces }
    }
    fn range(&self, kind: Kind, first: u32, content: Option<u32>) -> Range {
        Range {
            kind,
            desc: self.key,
            first,
            cpu_read: false,
            shifted: false,
            content: content.map(|index| Content { path: 7, index }),
        }
    }
    /// The bytes of the levels from `first` up to `end` of a slice: from, to.
    fn levels(&self, first: u32, end: u32, slice: u32) -> (u64, u64) {
        (tiles::place(&self.layout, end - 1, slice).0, tiles::place(&self.layout, first, slice).1)
    }
}

struct Bench {
    gpu: Gpu,
    port: Arc<Files>,
    slots: Arc<Slots>,
}

impl Bench {
    fn new() -> Option<Bench> {
        let gpu = Gpu::get()?;
        let port = Files::new(&gpu.device).expect("the books");
        let slots = Arc::new(Slots::default());
        let weak: Weak<Slots> = Arc::downgrade(&slots);
        port.shown_by(weak);
        Some(Bench { gpu, port, slots })
    }

    /// The storage queue's part of a read: the bytes from `offset` on come in pieces, the last ones first, and one of them twice.
    fn read(&self, handle: u64, offset: u64, bytes: &[u8], ok: bool) {
        let at = self.port.read_into(handle, offset, bytes.len() as u64) as usize;
        self.land(at, bytes, ok);
    }

    fn land(&self, at: usize, bytes: &[u8], ok: bool) {
        let step = (bytes.len() / 5).max(1);
        let mut cuts: Vec<(usize, usize)> = (0..bytes.len()).step_by(step).map(|a| (a, (a + step).min(bytes.len()))).collect();
        cuts.reverse();
        let (from, to) = cuts[0];
        cuts.insert(1, (from.saturating_sub(step / 2), to));
        for (n, (from, to)) in cuts.into_iter().enumerate() {
            let Landing::Texture(memory, begins) = self.port.landing(at + from, to - from) else { panic!("the bytes at {from} have no place") };
            assert_eq!(begins, from);
            // SAFETY: memory of the read, whose request this is.
            unsafe { std::ptr::copy_nonoverlapping(bytes[from..].as_ptr(), (at + from) as *mut u8, to - from) };
            self.port.bytes_landed(&memory, begins, to - from, ok || n != 2);
        }
    }

    fn texture(&self, handle: u64) -> Option<Arc<Tex>> {
        self.port.books().get(handle)?.shown.clone()
    }

    /// The handle shows the file's levels from `first` on, every byte of them.
    fn holds(&self, handle: u64, file: &File, first: u32) {
        let tex = self.texture(handle).expect("a texture");
        assert_eq!(tex.held, first);
        for level in first..file.layout.desc.mips {
            let want: Vec<u8> = (0..tiles::slices(&file.layout)).flat_map(|s| file.pieces[&(level, s)].clone()).collect();
            assert!(self.port.card.read(&tex, &file.layout, level).expect("read back") == want, "level {level}");
        }
    }

    /// What slots were told since the last time, by slot.
    fn said(&self) -> Vec<Said> {
        let mut said = std::mem::take(&mut *lock(&self.slots.said));
        said.sort_unstable();
        said
    }

    fn quiet(&self) {
        assert_eq!(self.gpu.complaints(), Vec::<String>::new());
    }
}

/// The words of a view of all levels from `first` on.
fn view_from(first: u32) -> [u32; 10] {
    [0, 4, 0x1688, 0, first, u32::MAX, 0, 0, 0, 0]
}

#[test]
fn a_texture_is_shown_when_its_last_byte_is_there() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 512, 256, 1, 10, 98), 1);
    let (p, f) = (&b.port, &b.port);
    let handle = p.hand_out(&file.range(Kind::Whole, 2, None));
    assert!(is_handle(handle) && p.wants_reads(handle) && !p.reads_pending(handle));
    // Its view is written before anything is there.
    assert!(matches!(f.view(handle, 40, 3, Some(&view_from(2))), Seen::Nothing));
    let bytes = &file.tiled[..file.layout.bytes_from(2) as usize];
    let at = p.read_into(handle, 0, bytes.len() as u64) as usize;
    p.issued(handle);
    assert!(p.reads_pending(handle));
    // Requests elsewhere are none of ours, and one past the end goes nowhere.
    assert!(matches!(p.landing(at - 4096, 16), Landing::There) && matches!(p.landing(at + bytes.len() - 8, 16), Landing::Across));
    b.land(at, bytes, true);
    assert!(!p.reads_pending(handle) && matches!(p.landing(at, 16), Landing::There));
    assert!(matches!(f.view(handle, 41, 1, None), Seen::Coming));
    f.settle();
    // (The texture's first level is the file's third.)
    assert_eq!(b.said(), [(40, 3, Some((0, u32::MAX)), false), (41, 1, Some((0, u32::MAX)), false)]);
    b.holds(handle, &file, 2);
    let Seen::Here { what: Some(now), coming: false } = f.view(handle, 42, 1, Some(&[0, 4, 0x1688, 0, 3, 2, 0, 0, 0, 0])) else { panic!("it is there") };
    assert_eq!([0, 4, 5].map(|n| now.words[n]), [98, 1, 2]);
    println!("{}", f.line());
    b.quiet();
}

/// The engine asks for finer levels of a texture that lies in one place, and for fewer. What the card has already is not read again.
#[test]
fn a_texture_gets_finer_and_coarser_in_its_place() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 1024, 1024, 1, 11, 98), 2);
    let (p, f) = (&b.port, &b.port);
    let handle = p.hand_out(&file.range(Kind::InPlace, 4, Some(1)));
    b.read(handle, 0, &file.tiled[..file.layout.bytes_from(4) as usize], true);
    p.issued(handle);
    f.settle();
    b.holds(handle, &file, 4);
    // A view that asks for the finest has the finest there is.
    assert!(matches!(f.view(handle, 9, 1, Some(&view_from(1))), Seen::Here { what: Some(_), coming: false }));

    let (from, to) = file.levels(1, 4, 0);
    p.set_levels(handle, 1);
    assert!(p.wants_reads(handle));
    b.read(handle, from, &file.tiled[from as usize..to as usize], true);
    b.holds(handle, &file, 4);
    p.issued(handle);
    assert!(matches!(f.view(handle, 9, 1, Some(&view_from(1))), Seen::Here { what: Some(_), coming: true }));
    f.settle();
    b.holds(handle, &file, 1);
    let fine = b.texture(handle).expect("a texture");
    assert_eq!(b.said(), [(9, 1, Some((0, u32::MAX)), false)]);

    p.set_levels(handle, 5);
    p.issued(handle);
    f.settle();
    b.holds(handle, &file, 5);
    // The same levels again are on the card still, even for another handle.
    p.set_levels(handle, 1);
    assert!(!p.wants_reads(handle));
    p.not_read(to - from);
    p.issued(handle);
    f.settle();
    assert!(Arc::ptr_eq(&fine, &b.texture(handle).expect("a texture")));
    let other = p.hand_out(&file.range(Kind::Whole, 1, Some(1)));
    assert!(!p.wants_reads(other));
    p.issued(other);
    f.settle();
    assert!(Arc::ptr_eq(&fine, &b.texture(other).expect("a texture")));
    b.holds(other, &file, 1);

    // Given up, both: its last frames over, the slot is told, and the memory is free as soon as nobody keeps the texture for later.
    p.release(handle);
    p.release(other);
    assert!(matches!(f.view(handle, 9, 2, None), Seen::Nothing));
    (0..FRAMES).for_each(|_| f.frame());
    assert_eq!(*lock(&b.slots.left), [(9, 1)]);
    drop(fine);
    let kept = f.books().store.kept_bytes;
    assert!(kept > 0);
    assert!(!f.books().store.trim(0).is_empty());
    f.settle();
    let (all, free) = f.card.memory();
    assert_eq!(all, free);
    println!("{}", f.line());
    b.quiet();
}

/// Before much is made anew what nobody shows goes at once, and with it the heaps that are empty then. What is shown stays, and so does its heap.
#[test]
fn what_nobody_shows_makes_room_at_once() {
    let Some(b) = Bench::new() else { return };
    let (p, f) = (&b.port, &b.port);
    f.card.heaps_go();
    let load = |seed: u32| {
        let file = File::new(described(3, 512, 512, 1, 10, 98), seed);
        let handle = p.hand_out(&file.range(Kind::Whole, 0, Some(seed)));
        b.read(handle, 0, &file.tiled, true);
        p.issued(handle);
        f.settle();
        (file, handle)
    };
    let ((file, shown), (_, other)) = (load(1), load(2));
    p.release(other);
    (0..FRAMES).for_each(|_| f.frame());
    assert!(f.kept_for_later() > 0);
    // One of them is shown, in the same heap: nothing is gone from the card, and it is as it was.
    let (all, _) = f.card.memory();
    assert_eq!((f.makes_room(), f.kept_for_later(), f.card.memory().0), (0, 0, all));
    b.holds(shown, &file, 0);
    // Nothing is shown any more: all of it goes.
    p.release(shown);
    (0..FRAMES).for_each(|_| f.frame());
    assert_eq!((f.makes_room(), f.card.memory()), (all, (0, 0)));
    // Somebody has the books: it does not wait for him.
    let books = f.books();
    assert_eq!(f.makes_room(), 0);
    drop(books);
    b.quiet();
}

#[test]
fn reads_that_fail_leave_what_was_there() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 512, 512, 1, 10, 71), 3);
    let (p, f) = (&b.port, &b.port);
    let handle = p.hand_out(&file.range(Kind::InPlace, 3, None));
    b.read(handle, 0, &file.tiled[..file.layout.bytes_from(3) as usize], false);
    p.issued(handle);
    f.settle();
    assert!(b.texture(handle).is_none() && !p.reads_pending(handle));
    // The levels in front of those that never came are worth nothing by themselves ...
    let (from, to) = file.levels(2, 3, 0);
    p.set_levels(handle, 2);
    b.read(handle, from, &file.tiled[from as usize..to as usize], true);
    p.issued(handle);
    f.settle();
    assert!(b.texture(handle).is_none());
    // ... but a read of everything brings those too.
    p.set_levels(handle, 0);
    b.read(handle, 0, &file.tiled, true);
    p.issued(handle);
    f.settle();
    b.holds(handle, &file, 0);
    // And if one fails now, the picture stays.
    p.set_levels(handle, 2);
    p.issued(handle);
    p.set_levels(handle, 1);
    let (from, to) = file.levels(1, 2, 0);
    b.read(handle, from, &file.tiled[from as usize..to as usize], false);
    p.issued(handle);
    f.settle();
    b.holds(handle, &file, 2);
    b.quiet();
}

/// Slices are read one by one; some cubes are described as smaller ones when they have fewer levels; a volume's slices share their tiles.
#[test]
fn arrays_cubes_and_volumes_come_as_the_engine_reads_them() {
    let Some(b) = Bench::new() else { return };
    let (p, f) = (&b.port, &b.port);
    let array = File::new(described(3, 512, 512, 3, 10, 98), 4);
    let handle = p.hand_out(&array.range(Kind::InPlace, 3, None));
    let all = |first: u32, end: u32| {
        for slice in [2, 0, 1] {
            let (from, to) = array.levels(first, end, slice);
            b.read(handle, from, &array.tiled[from as usize..to as usize], true);
        }
    };
    all(3, 10);
    p.issued(handle);
    p.set_levels(handle, 1);
    all(1, 3);
    p.issued(handle);
    f.settle();
    b.holds(handle, &array, 1);

    let cube = File::new(described(3, 256, 256, 6, 9, 95), 5);
    let smaller = {
        let mut k = cube.key;
        (k[4], k[6], k[7]) = (64, 64, 6 | 7 << 16);
        File::new(k, 6)
    };
    let range = Range { shifted: true, ..cube.range(Kind::Whole, 2, None) };
    let handle = p.hand_out(&range);
    b.read(handle, 0, &smaller.tiled, true);
    p.issued(handle);
    f.settle();
    let tex = b.texture(handle).expect("a cube");
    for level in 0..7 {
        let want: Vec<u8> = (0..6).flat_map(|s| smaller.pieces[&(level, s)].clone()).collect();
        assert!(f.card.read(&tex, &cube.layout, level + 2).expect("read back") == want, "level {level} of the cube");
    }
    let Seen::Here { what: Some(t), .. } = f.view(handle, 5, 1, Some(&[0, 9, 0x1688, 0, 2, 7, 0, 0, 0, 0])) else { panic!("a cube's view") };
    assert_eq!([1, 4, 5].map(|n| t.words[n]), [9, 0, 7]);

    let volume = File::new(described(4, 64, 64, 32, 7, 28), 7);
    let handle = p.hand_out(&volume.range(Kind::Whole, 0, None));
    b.read(handle, 0, &volume.tiled, true);
    p.issued(handle);
    f.settle();
    b.holds(handle, &volume, 0);
    println!("{}", f.line());
    b.quiet();
}

/// Textures that come whole with their resource: the title's memory is free at once, its functions that look into the bytes are answered, and the
/// texture lives as long as something of the title's names it.
#[test]
fn a_loaded_texture_lives_as_long_as_something_names_it() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 256, 256, 1, 9, 99), 8);
    let (p, f) = (&b.port, &b.port);
    let load = || {
        let bytes = file.tiled.clone();
        let handle = p.hand_out_loaded(&Loaded { desc: file.key, memory: bytes.as_ptr() as usize, size: bytes.len() as u64, row_prefix_len: 4096 });
        drop(bytes);
        handle
    };
    let handle = load();
    assert!(p.is_loaded(handle) && matches!(f.view(handle, 70, 1, None), Seen::Coming));
    assert_eq!(p.memory_start(handle, 4096).as_deref(), Ok(&file.tiled[..4096]));
    f.settle();
    b.holds(handle, &file, 0);
    assert_eq!(b.said().len(), 1);
    let image = p.level_image(handle, 2).expect("an image");
    assert_eq!((image.width, image.height, image.row_bytes, image.rows), (64, 64, 256, 16));
    assert!(image.bytes[..] == file.pieces[&(2, 0)][..]);

    p.field_names(handle, true);
    let mut asked = file.key;
    asked[11] = 0;
    assert!(matches!(f.object_asked(handle, &asked), Asked::Given), "how it lies in memory may be left out");
    asked[8] = 98;
    assert!(matches!(f.object_asked(handle, &asked), Asked::Refused));
    assert!(p.level_image(handle, 2).is_none(), "the title may have written into its object");
    p.field_names(handle, false);
    assert!(p.is_loaded(handle));
    f.object_gone(handle);
    assert!(!p.is_loaded(handle) && f.now(handle, None, Duration::ZERO).is_none());
    // One that ends before the card has it comes to nothing, and nobody is told of it.
    let handle = load();
    assert!(matches!(f.view(handle, 71, 1, None), Seen::Coming));
    p.field_names(handle, false);
    f.settle();
    assert!(b.said().is_empty());
    assert_eq!(f.counts.stale.load(Relaxed), 0);
    println!("{}", f.line());
    b.quiet();
}

/// Work that reads a texture on its way waits for it, and nobody waits for one that is not.
/// A texture in the title's own memory: it is what lies there when somebody asks for it, and again whenever the title says that it wrote it.
#[test]
fn a_texture_in_the_titles_memory_follows_what_the_title_writes() {
    let Some(b) = Bench::new() else { return };
    let f = &b.port;
    let files: Vec<File> = (0..4).map(|n| File::new(described(3, 300, 200, 1, 9, 28), 70 + n)).collect();
    let mut memory = files[0].tiled.clone();
    let at = memory.as_ptr() as u64;
    let key = files[0].key;
    assert_eq!((f.known(at, &key), f.plain(0, &key)), (None, None));
    let handle = f.plain(at, &key).expect("a handle");
    assert_eq!((f.plain(at, &key), f.known(at, &key)), (Some(handle), Some(handle)), "one for all who ask");
    assert!(matches!(f.view(handle, 5, 1, Some(&view_from(0))), Seen::Coming));
    f.settle();
    b.holds(handle, &files[0], 0);
    assert_eq!(b.said(), [(5, 1, Some((0, u32::MAX)), false)]);
    // Written anew: whoever shows it is told to wait first, and the older one stays whole as long as somebody has it.
    let first = b.texture(handle).expect("the first");
    memory.copy_from_slice(&files[1].tiled);
    b.port.memory_written(at);
    assert_eq!(lock(&b.slots.awaited).drain(..).collect::<Vec<_>>(), [(5, 1)]);
    assert!(matches!(f.view(handle, 6, 1, None), Seen::Here { coming: true, .. }));
    // (And once more before that one is there.)
    memory.copy_from_slice(&files[2].tiled);
    b.port.memory_written(at);
    f.settle();
    b.holds(handle, &files[2], 0);
    let said = b.said();
    assert!(said.contains(&(5, 1, Some((0, u32::MAX)), false)) && said.iter().any(|s| s.0 == 6 && !s.3), "{said:?}");
    assert!(!Arc::ptr_eq(&first, &b.texture(handle).expect("another")));
    assert_eq!(f.counts.plain.load(Relaxed), 2, "nobody had begun to read the first of the two");
    // And once more while it is read already: that one comes behind it.
    memory.copy_from_slice(&files[1].tiled);
    b.port.memory_written(at);
    let load = lock(&f.loads.0).pop_front().expect("one on its way");
    f.lay(&load);
    memory.copy_from_slice(&files[2].tiled);
    b.port.memory_written(at);
    f.settle();
    b.holds(handle, &files[2], 0);
    assert_eq!(f.counts.plain.load(Relaxed), 4);
    b.said();
    // The same bytes again are no new texture, but whoever waits is told.
    let made = b.texture(handle).expect("the last");
    b.port.memory_written(at);
    f.settle();
    assert!(Arc::ptr_eq(&made, &b.texture(handle).expect("the same")) && b.said().iter().all(|s| !s.3 && s.0 >= 5));
    // A write nobody tells of is seen when it was there twice.
    memory.copy_from_slice(&files[3].tiled);
    f.look_over();
    f.settle();
    b.holds(handle, &files[2], 0);
    f.look_over();
    f.settle();
    b.holds(handle, &files[3], 0);
    assert_eq!(f.counts.unsaid.load(Relaxed), 1);
    // Its object goes: what is in the memory then is of no interest until somebody asks again.
    f.memory_left(at);
    memory.copy_from_slice(&files[0].tiled);
    for _ in 0..3 {
        f.look_over();
    }
    f.settle();
    b.holds(handle, &files[3], 0);
    assert_eq!(f.plain(at, &key), Some(handle));
    f.settle();
    b.holds(handle, &files[0], 0);
    // No slot shows it any more: it is forgotten after a while. Memory that cannot be read shows nothing, and nobody waits for it for ever.
    lock(&b.slots.turns).extend([(5, 2), (6, 2)]);
    f.look_over();
    f.frame.fetch_add(ALONE - 1, Relaxed);
    f.look_over();
    assert_eq!(f.known(at, &key), Some(handle));
    f.frame.fetch_add(1, Relaxed);
    f.look_over();
    assert_eq!(f.known(at, &key), None);
    b.said();
    let nowhere = f.plain(0x10000, &key).expect("a handle");
    assert!(matches!(f.view(nowhere, 9, 1, None), Seen::Coming));
    f.settle();
    assert_eq!(b.said(), [(9, 1, None, false)]);
    assert!(f.now(nowhere, None, Duration::from_millis(1)).is_none());
    assert!(b.gpu.complaints().is_empty());
}

/// What each slot heard last: the texture it shows, and whether it waits for another.
#[derive(Default)]
struct Last(Mutex<[(Option<ID3D12Resource>, bool); 6]>, AtomicU64);

impl Last {
    /// Somebody else has the slot for a while, as a thread that writes a view into it does.
    fn held_up(&self) {
        let n = self.1.fetch_add(1, Relaxed).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52;
        if n < 512 {
            (0..n * 32).for_each(|_| std::hint::spin_loop());
        }
    }
}

impl Shows for Last {
    fn there(&self, _: u32, _: u32) -> bool {
        true
    }
    fn arrived(&self, slot: u32, _: u32, now: &dyn Fn() -> Seen) {
        self.held_up();
        let its = &mut lock(&self.0)[slot as usize];
        match now() {
            Seen::Here { what, coming } => *its = (what.map(|t| t.resource().clone()), coming),
            Seen::Coming => its.1 = true,
            Seen::Nothing => *its = (None, false),
        }
    }
    fn left(&self, _: u32, _: u32) {}
    fn awaited(&self, slot: u32, _: u32, now: &dyn Fn() -> bool) {
        self.held_up();
        let its = &mut lock(&self.0)[slot as usize];
        if now() {
            its.1 = true;
        }
    }
}

/// The title writes a texture again and again while threads bring it. Whenever it pauses, every slot shows what was written last and waits for nothing.
#[test]
fn the_last_word_is_the_last_write() {
    const SLOTS: u32 = 6;
    let Some(gpu) = Gpu::get() else { return };
    let files = Files::new(&gpu.device).expect("the books");
    let last = Arc::new(Last::default());
    let weak: Weak<Last> = Arc::downgrade(&last);
    files.shown_by(weak);
    let port = files.clone();
    let pictures: Vec<File> = (0..2).map(|n| File::new(described(3, 16, 16, 1, 1, 28), 90 + n)).collect();
    let memory = pictures[0].tiled.clone();
    let at = memory.as_ptr() as u64;
    let handle = files.plain(at, &pictures[0].key).expect("a handle");
    for slot in 0..SLOTS {
        files.view(handle, slot, 1, None);
    }
    let stop = AtomicBool::new(false);
    let mut wrong = Vec::new();
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                while !stop.load(Relaxed) {
                    let next = lock(&files.loads.0).pop_front();
                    match next {
                        Some(l) => files.lay(&l),
                        None => std::thread::yield_now(),
                    }
                }
            });
        }
        s.spawn(|| {
            let mut worker = Worker::default();
            while !stop.load(Relaxed) {
                worker.turn(&files.card, &mut |d| files.done(d));
                std::thread::yield_now();
            }
        });
        for n in 0..1500usize {
            for k in 0..1 + n % 4 {
                let new = &pictures[(n + k) % 2].tiled;
                // SAFETY: the test's own memory, which the threads only read through Windows.
                unsafe { std::ptr::copy_nonoverlapping(new.as_ptr(), at as *mut u8, new.len()) };
                port.memory_written(at);
                (0..(n * 7 + k * 13) % 40).for_each(|_| std::hint::spin_loop());
            }
            let right = || {
                let shown = files.books().get(handle).filter(|r| r.flying == 0).and_then(|r| r.shown.clone()).and_then(|t| t.there()).map(|t| t.resource.clone());
                shown.is_some() && lock(&last.0).iter().all(|(what, coming)| !coming && *what == shown)
            };
            let began = Instant::now();
            while !right() && began.elapsed() < Duration::from_millis(500) {
                std::thread::yield_now();
            }
            if !right() {
                wrong.push((n, lock(&last.0).iter().map(|l| l.1).collect::<Vec<_>>()));
                if wrong.len() == 8 {
                    break;
                }
            }
        }
        stop.store(true, Relaxed);
    });
    assert!(wrong.is_empty(), "rounds after which a slot still waited (true) or showed an older one: {wrong:?}");
    assert_eq!(gpu.complaints(), Vec::<String>::new());
}

#[test]
fn whoever_needs_a_texture_on_its_way_waits_for_it() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 1024, 512, 1, 11, 98), 9);
    let (p, f) = (&b.port, &b.port);
    let handle = p.hand_out(&file.range(Kind::Whole, 0, None));
    let began = Instant::now();
    assert!(f.now(handle, None, Duration::from_secs(5)).is_none() && began.elapsed() < Duration::from_secs(1));
    b.read(handle, 0, &file.tiled, true);
    p.issued(handle);
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(20));
            f.settle();
        });
        assert!(f.now(handle, None, Duration::from_secs(5)).is_some());
    });
    assert!(f.now(handle, None, Duration::ZERO).is_some());
    b.quiet();
}

/// Many are to go to the card, and one of the last is what a slot stands still for: it is the first to come. The others come as well.
#[test]
fn what_is_waited_for_comes_before_the_rest() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 256, 256, 1, 9, 98), 3);
    let handles: Vec<u64> = (0..40).map(|_| b.port.hand_out(&file.range(Kind::Whole, 0, None))).collect();
    for (&handle, slot) in handles.iter().zip(0u32..) {
        b.read(handle, 0, &file.tiled, true);
        b.port.issued(handle);
        assert!(matches!(b.port.view(handle, slot, 1, None), Seen::Coming));
    }
    let shown = |slot: u32| lock(&b.slots.said).iter().any(|said| said.0 == slot);
    std::thread::scope(|s| {
        let one = s.spawn(|| b.port.wait(Duration::from_secs(5), &For::Slot(33), || shown(33)));
        let other = s.spawn(|| b.port.now(handles[37], None, Duration::from_secs(5)).is_some());
        std::thread::sleep(Duration::from_millis(30));
        b.port.settle();
        assert!(one.join().expect("he goes on") && other.join().expect("and he"));
    });
    let mut said: Vec<u32> = lock(&b.slots.said).iter().map(|s| s.0).collect();
    said[..2].sort_unstable();
    assert_eq!(said, [33, 37].into_iter().chain((0..40).filter(|n| ![33, 37].contains(n))).collect::<Vec<_>>());
    b.holds(handles[33], &file, 0);
    b.quiet();
}

/// A thread as high as the engine's workers has the processor of the one that brings textures and does not let go of it. Whoever waits for one gets it
/// all the same, and afterwards that thread stands where it did.
#[test]
fn whoever_waits_lends_his_rank_to_those_who_bring() {
    use std::sync::atomic::AtomicI32;

    use windows::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
        THREAD_PRIORITY_TIME_CRITICAL,
    };
    let Some(b) = Bench::new() else { return };
    let above = crate::engine::order::above_the_rest();
    let engines = if above == THREAD_PRIORITY_TIME_CRITICAL { THREAD_PRIORITY_HIGHEST } else { THREAD_PRIORITY_ABOVE_NORMAL };
    let file = File::new(described(3, 256, 256, 1, 9, 98), 3);
    let handle = b.port.hand_out(&file.range(Kind::Whole, 0, None));
    b.port.view(handle, 7, 1, None);
    let shown = || lock(&b.slots.said).iter().any(|said| said.0 == 7 && said.2.is_some());
    // SAFETY (all of them): the calling thread's own.
    let rank = || unsafe { GetThreadPriority(GetCurrentThread()) };
    let on_one = || unsafe { SetThreadAffinityMask(GetCurrentThread(), 2) };
    let (stop, brought, after) = (AtomicBool::new(false), AtomicI32::new(i32::MIN), AtomicI32::new(i32::MIN));
    std::thread::scope(|s| {
        s.spawn(|| {
            on_one();
            b.port.ranks.join();
            let mut worker = Worker::default();
            while !stop.load(Relaxed) {
                worker.turn(&b.port.card, &mut |d| {
                    brought.store(rank(), Relaxed);
                    b.port.done(d);
                });
                worker.wait(&b.port.card);
            }
            after.store(rank(), Relaxed);
        });
        s.spawn(|| {
            on_one();
            // SAFETY: as above.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), engines) };
            while !stop.load(Relaxed) {
                std::hint::spin_loop();
            }
        });
        let waits = s.spawn(|| b.port.wait(Duration::from_secs(2), &For::Slot(7), shown));
        std::thread::sleep(Duration::from_millis(30));
        let began = Instant::now();
        b.read(handle, 0, &file.tiled, true);
        b.port.issued(handle);
        let came = waits.join();
        println!("it came after {:.1} ms", began.elapsed().as_secs_f64() * 1000.0);
        stop.store(true, Relaxed);
        b.port.card.wake();
        assert!(came.expect("he goes on"));
    });
    assert_eq!((brought.load(Relaxed), after.load(Relaxed)), (above.0, 0));
    b.holds(handle, &file, 0);
    b.quiet();
}

#[test]
fn landed_pieces_are_counted_once() {
    let mut l = Landed::default();
    for (from, to, all) in [(10, 20, 10), (30, 40, 20), (15, 32, 30), (0, 10, 40), (0, 40, 40), (50, 60, 50), (40, 50, 60)] {
        l.add(from, to);
        assert_eq!(l.bytes, all, "after {from}..{to}");
    }
    assert_eq!(l.pieces, BTreeMap::from([(0, 60)]));
}

#[test]
fn blocks_of_memory_are_used_again() {
    let all = Arc::new(Blocks::default());
    let at = {
        let b = all.take(5000);
        // SAFETY: as many bytes as were asked for.
        unsafe { std::ptr::write_bytes(b.at as *mut u8, 7, 5000) };
        b.at
    };
    assert_eq!((all.take(8192).at, lock(&all.0).1), (at, 0));
    let other = all.take(1);
    assert_ne!(other.at, at);
    drop(other);
    assert_eq!(lock(&all.0).1, 8192 + 4096);
}

#[test]
fn a_large_card_keeps_more_of_itself_free() {
    const MIB: u64 = 1 << 20;
    // Cards of 8, 12 and 16 GB: a gigabyte, as ever.
    for room in [0, 7100, 11_000, 15_200] {
        assert_eq!(reserve(room * MIB), RESERVE, "{room}");
    }
    assert_eq!(reserve(22_300 * MIB) / MIB, 3337);
    assert_eq!(reserve(30_700 * MIB) / MIB, 6137);
}

#[test]
fn fg_room_raises_reserve_within_half_budget_and_is_unchanged_when_zero() {
    const MIB: u64 = 1 << 20;
    for room in [0, 7_100, 10_788, 15_200, 22_300] {
        assert_eq!(reserve_for(room * MIB, 0), reserve(room * MIB), "{room}");
    }
    assert_eq!(reserve_for(7_100 * MIB, 396 * MIB), (1024 + 396) * MIB);
    assert_eq!(reserve_for(10_788 * MIB, 531 * MIB), (1024 + 531) * MIB);
    assert_eq!(reserve_for(15_200 * MIB, 918 * MIB), (1024 + 918) * MIB);
    assert_eq!(reserve_for(22_300 * MIB, 918 * MIB) / MIB, 3337 + 918);
    // Never reserves more than half the budget (or less than the base reserve).
    assert_eq!(reserve_for(4_096 * MIB, 3_000 * MIB), 2_048 * MIB);
    assert_eq!(reserve_for(0, 512 * MIB), RESERVE);
    // Before FG allocates, `trim_limit_for` holds unallocated FG room + compaction slack; once live (`fg_room == 0`, `mend == true`), it does not double-count.
    let (budget, used, heaps, spare, kept) = (10_816 * MIB, 9_500 * MIB, 3_200 * MIB, 200 * MIB, 2_000 * MIB);
    let before_fg = trim_limit_for(budget, used, heaps, spare, kept, 0, 0, 0, true, 531 * MIB);
    let while_live = trim_limit_for(budget, used + 531 * MIB, heaps, spare, kept, 0, 0, 0, true, 0);
    assert_eq!(before_fg, while_live);
}

/// `XIAOHU_NATIVE_FG_ROOM_TAKEN`: once frame generation has its memory, the holes' share goes back to the kept, but not on a full card.
#[test]
fn what_was_held_for_frame_generation_goes_back_to_the_kept_once_it_is_taken() {
    const MIB: u64 = 1 << 20;
    if std::env::var_os("XIAOHU_NATIVE_FG_ROOM_TAKEN").is_none() {
        assert!(!fg_room_taken());
    }
    // A player's RTX 4060 with pictures generated by our own, 1 January 2027: 6,513 of 7,596 MiB in use, and it stood there.
    let (budget, used, heaps, spare, kept) = (7_596 * MIB, 6_513 * MIB, 2_252 * MIB, 222 * MIB, 1_198 * MIB);
    let limit = |used: u64, kept: u64, mend| trim_limit(budget, used, heaps, spare, kept, 0, 0, 0, mend);
    let (with, without) = (limit(used, kept, true), limit(used, kept, false));
    assert!(with.abs_diff(kept) < 2 * MIB, "the rule is the one that held there: {}", with / MIB);
    assert_eq!(without - with, heaps / 8);
    assert_eq!(taken_most(with, without), without);
    // Kept up to there, the card has its last gigabyte free but for the holes, which are free as well.
    let more = without - kept;
    assert_eq!(budget - (used + more) + spare, RESERVE);
    // It stays there: what is kept more counts as used more.
    assert_eq!(limit(used + more, without, false), without);
    // On a full card nothing changes, and there is no step on the way.
    let holes = heaps / 8;
    for left in [0, 100, 281, 400, 512] {
        let without = left * MIB;
        let with = without.saturating_sub(holes);
        assert_eq!(taken_most(with, without), with, "{left}");
    }
    let mut before = 0;
    for left in 0..2_000 {
        let without = left * MIB;
        let with = without.saturating_sub(holes);
        let now = taken_most(with, without);
        assert!(with <= now && now <= without && before <= now && now - before <= 2 * MIB, "{left}");
        before = now;
    }
    assert_eq!(before, 1_999 * MIB);
}

/// A texture evicted from the card is copied into GPU-visible system memory by the copy queue and comes back without storage reads.
#[test]
fn a_kept_texture_comes_back_from_gpu_visible_memory_without_a_read() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 256, 256, 1, 9, 98), 11);
    let (p, f) = (&b.port, &b.port);
    let host_allowed = f.books().store.host.allowed();
    if host_allowed < file.layout.size {
        println!("skipped: host cache budget is {host_allowed} bytes");
        return;
    }
    let range = file.range(Kind::Whole, 0, Some(1));
    let first = p.hand_out(&range);
    b.read(first, 0, &file.tiled, true);
    p.issued(first);
    f.settle();
    b.holds(first, &file, 0);
    // While it lies in VRAM there is no snapshot of it in system memory.
    assert!(f.books().store.host.entries.is_empty(), "nothing captured at load time");
    let reads_before = f.counts.reads.load(Relaxed);
    let restores_before = f.counts.host_restores.load(Relaxed);
    // Drop it from the card's kept cache: its rows are copied to a RAM snapshot by the copy queue.
    p.release(first);
    f.frame();
    let evicted = f.books().store.trim(0);
    assert_eq!(evicted.len(), 1);
    let captures = {
        let mut books = f.books();
        let allowed = books.store.host.allowed();
        let mut released = Vec::new();
        let captures = f.take_evicted(&mut books, evicted, allowed, true, &mut released);
        books.store.host.publish();
        drop(released);
        captures
    };
    assert_eq!(f.card.snapshot_stats(), (0, 0), "no memory is made while the books are held");
    // (The books are free again: making room for rows needs them now and then.)
    let captures: Vec<_> = captures.into_iter().filter_map(|a| f.set_aside(a)).collect();
    assert_eq!(captures.len(), 1, "captured on eviction");
    for capture in captures {
        f.card.send_capture(capture);
    }
    f.settle();
    assert!(b.texture(first).is_none());
    {
        let books = f.books();
        assert_eq!(books.store.host.entries.len(), 1, "captured once");
        let snap = &books.store.host.entries.values().next().expect("one entry").snap;
        assert_eq!(snap.pieces.len() as u32, file.layout.desc.mips);
        assert_eq!(snap.bytes, file.pieces.values().map(|p| p.len() as u64).sum::<u64>());
    }
    // Ask for the same file texture again: no read, one direct copy-queue restore.
    let second = p.hand_out(&range);
    assert!(!p.wants_reads(second), "the snapshot answers the read");
    p.issued(second);
    f.settle();
    assert_eq!(f.counts.reads.load(Relaxed), reads_before, "no storage reads");
    assert_eq!(f.counts.host_restores.load(Relaxed), restores_before + 1);
    assert_eq!(f.counts.host_errors.load(Relaxed), 0);
    b.holds(second, &file, 0);
    // The entry stays as a duplicate until its TTL, without being renewed by use in VRAM.
    {
        let books = f.books();
        assert_eq!(books.store.host.entries.len(), 1);
        let entry = books.store.host.entries.values().next().expect("one entry");
        assert!(entry.resident);
        assert!(books.store.host.resident_bytes > 0);
    }
    println!("{}", f.line());
    b.quiet();
}

/// Cache admission uses actual pressure: the reserve alone does not make 11 GiB evictions cache-worthy, while 8 GiB churn does.
#[test]
fn cache_pressure_threshold_separates_8_and_11_gib_runs() {
    const MIB: u64 = 1 << 20;
    // 8 GiB: free 568 MiB is under 3/4 of the 1 GiB reserve; free 988 MiB is not.
    assert!(under_pressure(8192 * MIB, 7624 * MIB));
    assert!(!under_pressure(8192 * MIB, 7204 * MIB));
    // 11 GiB budget (12 GB card): observed free 872..1086 MiB was never real pressure.
    assert!(!under_pressure(11006 * MIB, 10085 * MIB));
    assert!(!under_pressure(11006 * MIB, 10134 * MIB));
    // 16 GiB: reserve grows (1365 MiB), threshold is 3/4 of it (~1024 MiB).
    assert!(!under_pressure(16384 * MIB, (16384 - 1500) * MIB));
    assert!(under_pressure(16384 * MIB, (16384 - 900) * MIB));
}

/// The TTL is idle time from eviction; refresh renews it only when the texture leaves VRAM again.
#[test]
fn host_cache_expires_without_a_new_eviction_and_refreshes_on_one() {
    let mut c = HostCache::default();
    c.allowed = 1000;
    let name = Name { path: 1, index: 2, first: 0 };
    let key = [0u32; 14];
    let snap = |bytes| HostSnapshot { pieces: Vec::new(), bytes };
    let mut released = Vec::new();
    c.insert(name, key, snap(100), 10, &mut released);
    // A restore does not renew the TTL, and marks the duplicate resident.
    assert!(c.find(name, &key).is_some());
    c.found(name, &key, 100);
    assert_eq!((c.resident_bytes, c.resident_peak), (100, 100));
    c.expire(39, &mut released);
    assert_eq!(c.entries.len(), 1);
    c.expire(40, &mut released);
    assert!(c.entries.is_empty());
    assert_eq!((c.expired, c.expired_bytes, c.resident_bytes), (1, 100, 0));
    assert_eq!(released.len(), 1);
    c.missed(name, &key);
    assert_eq!(c.expired_asked, 1);
    c.missed(name, &key);
    assert_eq!(c.expired_asked, 1, "counted once");
    // Evicted again within the TTL: the same snapshot stays and its time is renewed.
    released.clear();
    c.insert(name, key, snap(100), 100, &mut released);
    assert!(c.refresh(name, &key, 120, &mut released));
    assert_eq!((c.refresh, c.entries.len(), c.captures), (1, 1, 2));
    c.expire(149, &mut released);
    assert_eq!(c.entries.len(), 1);
    c.expire(150, &mut released);
    assert!(c.entries.is_empty());
    // Evicted again after the TTL: the old snapshot is dropped and a new one is captured.
    released.clear();
    c.insert(name, key, snap(100), 200, &mut released);
    assert!(!c.refresh(name, &key, 230, &mut released));
    assert!(c.entries.is_empty());
    assert_eq!((c.expired, released.len()), (3, 1));
    // Over budget: the least recently evicted snapshot goes first.
    released.clear();
    let other = Name { path: 3, index: 4, first: 0 };
    c.insert(name, key, snap(100), 300, &mut released);
    c.insert(other, key, snap(100), 301, &mut released);
    c.allowed = 100;
    c.trim(&mut released);
    assert_eq!((c.entries.len(), c.capacity_evicted, released.len()), (1, 1, 1));
    assert!(c.entries.contains_key(&(other, key)));
    assert_eq!(c.line().contains("duplicate resident"), true);
}

/// A delayed copy of a texture whose snapshot was refreshed later must not rewind its TTL.
#[test]
fn host_cache_delayed_capture_does_not_rewind_ttl() {
    let mut c = HostCache::default();
    c.allowed = 1000;
    let name = Name { path: 1, index: 2, first: 0 };
    let key = [0u32; 14];
    let mut released = Vec::new();
    c.insert(name, key, HostSnapshot { pieces: Vec::new(), bytes: 100 }, 10, &mut released);
    assert!(c.refresh(name, &key, 20, &mut released));
    // A capture from the eviction at tick 10 finishes late.
    c.insert(name, key, HostSnapshot { pieces: Vec::new(), bytes: 100 }, 10, &mut released);
    c.expire(49, &mut released);
    assert_eq!(c.entries.len(), 1, "the refreshed TTL stays at tick 20");
    c.expire(50, &mut released);
    assert!(c.entries.is_empty());
}

/// A newer snapshot replaces an older one for the same name and key.
#[test]
fn host_cache_newer_capture_replaces_older() {
    let mut c = HostCache::default();
    c.allowed = 1000;
    let name = Name { path: 1, index: 2, first: 0 };
    let key = [0u32; 14];
    let mut released = Vec::new();
    c.insert(name, key, HostSnapshot { pieces: Vec::new(), bytes: 100 }, 10, &mut released);
    c.insert(name, key, HostSnapshot { pieces: Vec::new(), bytes: 100 }, 20, &mut released);
    assert_eq!(released.len(), 1);
    assert_eq!(c.expired, 0);
    c.expire(49, &mut released);
    assert_eq!(c.entries.len(), 1, "replaced snapshot has the newer tick");
    c.expire(50, &mut released);
    assert!(c.entries.is_empty());
    assert_eq!(c.expired, 1);
}

fn p_release_evict(f: &Files, handle: u64) {
    f.release(handle);
    f.frame();
    let evicted = f.books().store.trim(0);
    let captures = {
        let mut books = f.books();
        let allowed = books.store.host.allowed();
        let mut released = Vec::new();
        let captures = f.take_evicted(&mut books, evicted, allowed, true, &mut released);
        books.store.host.publish();
        drop(released);
        captures
    };
    // (The books are free again: making room for rows needs them now and then.)
    let captures: Vec<_> = captures.into_iter().filter_map(|a| f.set_aside(a)).collect();
    assert!(captures.is_empty());
    for capture in captures {
        f.card.send_capture(capture);
    }
}

/// Expiry follows the tick when the texture left VRAM, not the order in which delayed captures completed.
#[test]
fn host_cache_expiry_follows_eviction_tick_not_completion_order() {
    let mut c = HostCache::default();
    c.allowed = 1000;
    let first = Name { path: 1, index: 2, first: 0 };
    let second = Name { path: 3, index: 4, first: 0 };
    let key = [0u32; 14];
    let mut released = Vec::new();
    // The second one left VRAM earlier, but its copy completed later.
    c.insert(first, key, HostSnapshot { pieces: Vec::new(), bytes: 100 }, 100, &mut released);
    c.insert(second, key, HostSnapshot { pieces: Vec::new(), bytes: 100 }, 50, &mut released);
    c.mark_resident(first, &key);
    c.mark_resident(first, &key);
    assert_eq!((c.resident_bytes, c.resident_peak), (100, 100));
    c.expire(115, &mut released);
    assert!(c.entries.contains_key(&(first, key)));
    assert!(!c.entries.contains_key(&(second, key)));
    assert_eq!(c.expired, 1);
    c.clear_resident(first, &key);
    assert_eq!(c.resident_bytes, 0);
}

/// A restored texture released before the worker has made it on the card is not left in the kept books with zero bytes.
#[test]
fn a_restored_texture_released_before_it_is_made_is_not_kept() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 256, 256, 1, 9, 98), 13);
    let (p, f) = (&b.port, &b.port);
    let host_allowed = f.books().store.host.allowed();
    if host_allowed < file.layout.size {
        println!("skipped: host cache budget is {host_allowed} bytes");
        return;
    }
    let range = file.range(Kind::Whole, 0, Some(3));
    let first = p.hand_out(&range);
    b.read(first, 0, &file.tiled, true);
    p.issued(first);
    f.settle();
    b.holds(first, &file, 0);
    p.release(first);
    f.frame();
    let evicted = f.books().store.trim(0);
    assert_eq!(evicted.len(), 1);
    let captures = {
        let mut books = f.books();
        let allowed = books.store.host.allowed();
        let mut released = Vec::new();
        let captures = f.take_evicted(&mut books, evicted, allowed, true, &mut released);
        books.store.host.publish();
        drop(released);
        captures
    };
    // (The books are free again: making room for rows needs them now and then.)
    let captures: Vec<_> = captures.into_iter().filter_map(|a| f.set_aside(a)).collect();
    for capture in captures {
        f.card.send_capture(capture);
    }
    f.settle();
    let second = p.hand_out(&range);
    assert!(!p.wants_reads(second));
    p.issued(second);
    // The restore was sent to the worker, but it has not made the texture yet: release the handle now.
    p.release(second);
    f.frame();
    f.settle();
    let books = f.books();
    assert!(books.store.named.is_empty(), "a zero-byte kept entry was left behind");
    assert_eq!(books.store.kept_bytes, 0);
    assert_eq!(books.store.host.resident_bytes, 0);
    drop(books);
    b.quiet();
}

/// A texture that waits for room in RAM counts from the start and only so many bytes may wait; one that is wanted again, or that the cache has no
/// room for any more, is let go; and cleaning gives no memory back itself.
#[test]
fn what_waits_for_its_snapshot_counts_and_is_let_go() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 256, 256, 1, 9, 98), 14);
    let f = &b.port;
    let host_allowed = f.books().store.host.allowed();
    if host_allowed < file.layout.size {
        println!("skipped: host cache budget is {host_allowed} bytes");
        return;
    }
    let range = file.range(Kind::Whole, 0, Some(4));
    let load = || {
        let handle = f.hand_out(&range);
        if f.wants_reads(handle) {
            b.read(handle, 0, &file.tiled, true);
        }
        f.issued(handle);
        f.settle();
        handle
    };
    let evict = |handle: u64| {
        f.release(handle);
        f.frame();
        let evicted = f.books().store.trim(0);
        assert_eq!(evicted.len(), 1);
        let mut books = f.books();
        let allowed = books.store.host.allowed();
        f.take_evicted(&mut books, evicted, allowed, true, &mut Vec::new())
    };
    let waiting = || (f.counts.capturing.load(Relaxed), f.counts.capture_bytes.load(Relaxed));
    // Too much waits already.
    f.counts.capture_bytes.store(CAPTURE_PENDING_MAX, Relaxed);
    assert!(evict(load()).is_empty());
    f.counts.capture_bytes.store(0, Relaxed);
    // It counts before anybody has made room, and no longer once it is wanted again.
    let mut asides = evict(load());
    assert_eq!((asides.len(), waiting()), (1, (1, asides[0].held)));
    let again = load();
    assert!(f.set_aside(asides.remove(0)).is_none());
    assert_eq!((waiting(), f.card.snapshot_stats()), ((0, 0), (0, 0)));
    // The limit went down while it waited.
    let mut asides = evict(again);
    f.card.snapshot_set_limit(0);
    assert!(f.set_aside(asides.remove(0)).is_none());
    assert_eq!((waiting(), f.card.snapshot_stats()), ((0, 0), (0, 0)));
    f.card.snapshot_set_limit(host_allowed);
    // One that is kept, until its time is over: cleaning drops it from the cache, and its memory goes later.
    for a in evict(load()) {
        f.card.send_capture(f.set_aside(a).expect("room"));
    }
    f.settle();
    assert_eq!((waiting(), f.books().store.host.entries.len()), ((0, 0), 1));
    let made = f.card.snapshot_stats().0;
    f.books().store.host.started = Instant::now().checked_sub(2 * HOST_TTL).expect("a PC that runs for a minute");
    f.trim();
    assert_eq!((f.books().store.host.entries.len(), f.card.snapshot_stats()), (0, (made, 0)));
    f.card.snapshot_trim();
    assert_eq!(f.card.snapshot_stats(), (0, 0));
    b.quiet();
}

/// `XIAOHU_NATIVE_TEXTURE_HOST_BY_RULE`: what leaves the card for its own room alone is copied as well, if it is likely to come back. Without it nothing is.
#[test]
fn what_leaves_for_the_cards_own_room_is_kept_in_memory_with_the_rule_alone() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 256, 256, 1, 9, 98), 15);
    let f = &b.port;
    let host_allowed = f.books().store.host.allowed();
    if host_allowed < file.layout.size {
        println!("skipped: host cache budget is {host_allowed} bytes");
        return;
    }
    let range = file.range(Kind::Whole, 0, Some(5));
    let load = || {
        let handle = f.hand_out(&range);
        if f.wants_reads(handle) {
            b.read(handle, 0, &file.tiled, true);
        }
        f.issued(handle);
        f.settle();
        handle
    };
    let evict = |handle: u64| {
        f.release(handle);
        f.frame();
        let evicted = f.books().store.trim(0);
        let name = evicted[0].0;
        let mut books = f.books();
        let allowed = books.store.host.allowed();
        (name, f.take_evicted(&mut books, evicted, allowed, false, &mut Vec::new()))
    };
    f.books().store.host.rule = None;
    let (name, asides) = evict(load());
    assert!(asides.is_empty());
    assert_eq!(f.books().store.host.skipped_no_pressure, 1);
    // The rule is there, but they do not leave for the card's room.
    f.books().store.host.rule = Some(Rule::default());
    assert!(evict(load()).1.is_empty());
    assert_eq!(f.books().store.host.skipped_no_pressure, 2);
    // Now they do, and this one is known to come back.
    if let Some(rule) = &mut f.books().store.host.rule {
        rule.begins(true, Instant::now());
        rule.came_back(name);
    }
    let asides = evict(load()).1;
    assert_eq!((asides.len(), f.books().store.host.skipped_no_pressure), (1, 2));
    for a in asides {
        f.card.send_capture(f.set_aside(a).expect("room"));
    }
    f.settle();
    assert_eq!(f.books().store.host.entries.len(), 1);
    // It comes back from there, and leaves again without another copy.
    let restores = f.counts.host_restores.load(Relaxed);
    let again = load();
    assert_eq!(f.counts.host_restores.load(Relaxed), restores + 1);
    b.holds(again, &file, 0);
    assert!(evict(again).1.is_empty());
    assert_eq!((f.books().store.host.refresh, f.books().store.host.entries.len()), (1, 1));
    b.quiet();
}

/// With the host cache switched off no snapshot chunk is allocated or filled.
#[test]
fn zero_host_budget_never_allocates_snapshots() {
    let Some(b) = Bench::new() else { return };
    let f = &b.port;
    f.host_limit.store(0, Relaxed);
    f.books().store.host.allowed = 0;
    f.card.snapshot_set_limit(0);
    let file = File::new(described(3, 256, 256, 1, 9, 98), 12);
    let handle = f.hand_out(&file.range(Kind::Whole, 0, Some(2)));
    b.read(handle, 0, &file.tiled, true);
    f.issued(handle);
    f.settle();
    b.holds(handle, &file, 0);
    assert!(f.books().store.host.entries.is_empty());
    assert_eq!(f.card.snapshot_stats(), (0, 0));
    p_release_evict(f, handle);
    f.settle();
    assert!(f.books().store.host.entries.is_empty());
    assert_eq!(f.card.snapshot_stats(), (0, 0));
    b.quiet();
}

#[test]
fn host_cache_longer_ttl_is_off_by_default_and_guards_16gb_ram() {
    if std::env::var_os("XIAOHU_NATIVE_TEXTURE_HOST_LONGER").is_none() {
        assert!(!longer_host_ttl());
    }
    assert_eq!(host_ttl_secs_for(false, false), HOST_TTL.as_secs());
    assert_eq!(host_ttl_secs_for(false, true), HOST_TTL.as_secs());
    // 16 GB RAM PCs keep the short 30 s TTL even when enabled so system RAM is never hoarded.
    assert_eq!(host_ttl_secs_for(true, true), HOST_TTL.as_secs());
    assert_eq!(host_ttl_secs_for(true, false), HOST_TTL_LONG.as_secs());
}

#[test]
fn a_wait_for_the_books_is_told_of() {
    let books = std::sync::Mutex::new(());
    let told = || super::slow::sums()[super::On::Books as usize];
    let held = books.lock().unwrap();
    std::thread::scope(|s| {
        let waits = s.spawn(|| {
            let before = told();
            drop(super::lock_watched(&books, || ()));
            told() - before
        });
        std::thread::sleep(std::time::Duration::from_millis(60));
        drop(held);
        // (The thread may have begun late: half of it is enough.)
        assert!(waits.join().unwrap() >= 30_000_000);
    });
}

/// A whole texture's bytes come in one piece: what the storage queue does, for tests with several threads.
fn bring(p: &Files, handle: u64, bytes: &[u8]) {
    let at = p.read_into(handle, 0, bytes.len() as u64) as usize;
    let Landing::Texture(memory, 0) = p.landing(at, bytes.len()) else { panic!("the bytes have no place") };
    // SAFETY: memory of the read, whose request this is.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
    p.bytes_landed(&memory, 0, bytes.len(), true);
}

/// Many threads hand out, fill, look at and give up the same few textures while another one sends them to the card and a last one writes one in the title's
/// memory: each has what it asked for, every byte of it, and nothing is left over in the books.
#[test]
fn many_threads_at_the_books_have_what_they_asked_for() {
    const THREADS: u32 = 6;
    const ROUNDS: u32 = 24;
    let Some(b) = Bench::new() else { return };
    let p = &b.port;
    let files: Vec<File> = (0..3).map(|n| File::new(described(3, 256, 256, 1, 9, 98), 60 + n)).collect();
    let own = File::new(described(3, 64, 64, 1, 7, 28), 70);
    let address = own.tiled.as_ptr() as u64;
    let there = |handle: u64| p.wait(Duration::from_secs(10), &For::Handle(handle), || p.books().get(handle).is_some_and(|r| r.shown.is_some() && r.flying == 0));
    let stop = AtomicBool::new(false);
    let last: Vec<(u64, usize)> = std::thread::scope(|s| {
        s.spawn(|| {
            let mut worker = Worker::default();
            while !stop.load(Relaxed) {
                worker.turn(&p.card, &mut |d| p.done(d));
                worker.wait(&p.card);
            }
        });
        s.spawn(|| {
            // (As [`Files::work_loads`] does, but to an end.)
            while !stop.load(Relaxed) {
                let next = lock(&p.loads.0).pop_front();
                match next {
                    Some(l) => p.lay(&l),
                    None => std::thread::sleep(Duration::from_micros(100)),
                }
            }
        });
        let writes = s.spawn(|| {
            let handle = p.plain(address, &own.key).expect("a handle");
            (0..ROUNDS).for_each(|_| p.memory_written(address));
            assert!(there(handle), "what the title wrote is there");
        });
        let (files, there) = (&files, &there);
        let all: Vec<_> = (0..THREADS)
            .map(|t| {
                s.spawn(move || {
                    let mut last = (0, 0);
                    for round in 0..ROUNDS {
                        let n = ((t + round) % files.len() as u32) as usize;
                        let handle = p.hand_out(&files[n].range(Kind::Whole, 0, Some(n as u32)));
                        if p.wants_reads(handle) && p.books().get(handle).is_some_and(|r| r.changes.back().is_some_and(|c| !c.found && c.host.is_none())) {
                            bring(p, handle, &files[n].tiled);
                        }
                        p.issued(handle);
                        p.view(handle, 100 + t, round, None);
                        assert!(there(handle), "thread {t}, round {round}");
                        if round + 1 < ROUNDS {
                            p.release(handle);
                        } else {
                            last = (handle, n);
                        }
                    }
                    last
                })
            })
            .collect();
        let last = all.into_iter().map(|t| t.join()).collect::<Vec<_>>();
        let written = writes.join();
        // (Before anybody complains: those who work would go on for ever.)
        stop.store(true, Relaxed);
        p.card.wake();
        written.expect("the title's own");
        last.into_iter().map(|t| t.expect("a texture")).collect()
    });
    p.settle();
    for (handle, n) in last {
        b.holds(handle, &files[n], 0);
        p.release(handle);
    }
    {
        let books = p.books();
        assert!(books.all.iter().filter_map(|(_, r)| r.as_ref()).all(|r| r.own.is_some()), "only the title's own is left");
        assert!(books.store.named.values().all(|s| s.users == 0) && books.store.kept.len() == books.store.named.len());
    }
    b.quiet();
}

/// A thousand textures nobody shows go in portions while others ask for the books and take some of them back: each goes once, and what was taken back stays.
#[test]
fn what_nobody_shows_goes_in_portions_and_others_have_the_books_between() {
    const ALL: u32 = 1000;
    let Some(b) = Bench::new() else { return };
    let p = &b.port;
    let key = described(3, 64, 64, 1, 7, 28);
    let layout = tiles::layout(&key).expect("a layout");
    let name = |index: u32| Name { path: 9, index, first: 0 };
    {
        // (As if each had 64 KiB on the card.)
        let mut books = p.books();
        for n in 0..ALL {
            let store = &mut books.store;
            let tex = Tex::new(&p.card, &key, &layout, 0);
            store.times += 1;
            store.kept.insert(store.times, name(n));
            store.named.insert(name(n), Stored { tex, key, users: 0, since: store.times, bytes: 64 << 10, back: 0 });
            store.kept_bytes += 64 << 10;
        }
    }
    let (gone, back) = std::thread::scope(|s| {
        let wanted = s.spawn(|| (0..50).filter_map(|n| p.books().store.find(name(ALL - 1 - n), &key).map(|_| n)).count());
        let mut gone = 0;
        loop {
            let some = p.books().store.trim_some(0, 64).len();
            gone += some;
            if some < 64 {
                break;
            }
            p.lets_in();
        }
        (gone, wanted.join().expect("he asked"))
    });
    let mut books = p.books();
    // (Whoever asked too late found nothing.)
    assert_eq!((gone + back, books.store.named.len(), books.store.kept.len(), books.store.kept_bytes), (ALL as usize, back, 0, 0));
    assert!(books.store.named.values().all(|s| s.users == 1));
    assert!(books.store.trim(0).is_empty());
    drop(books);
    assert_eq!(p.standing.load(Relaxed), 0);
    if std::env::var_os("XIAOHU_NATIVE_BOOKS_PORTIONS").is_none() {
        assert!(!in_portions());
    }
    b.quiet();
}

/// What the log says of all records is said a part at a time: each is seen once, while other threads give some out and take them back.
#[test]
fn all_records_are_seen_a_part_at_a_time() {
    let Some(b) = Bench::new() else { return };
    let p = &b.port;
    let key = described(3, 64, 64, 1, 7, 28);
    let new = |slot: u32| {
        let mut r = Record::new(key, None, Kind::Whole);
        r.slots.insert(slot, (1, None));
        r
    };
    let stay: Vec<u64> = (0..5000).map(|slot| p.books().insert(new(slot)).expect("a handle")).collect();
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for t in 0..3 {
            let (new, stop) = (&new, &stop);
            s.spawn(move || {
                while !stop.load(Relaxed) {
                    let handle = p.books().insert(new(1_000_000 + t)).expect("a handle");
                    let gone = p.books().remove(handle, 0);
                    assert!(gone.is_some());
                }
            });
        }
        let looked: Vec<Vec<u32>> = (0..5)
            .map(|_| {
                let mut seen = Vec::new();
                p.each(512, |r| seen.extend(r.slots.keys().copied().filter(|&slot| slot < 1_000_000)));
                seen.sort_unstable();
                seen
            })
            .collect();
        stop.store(true, Relaxed);
        assert!(looked.iter().all(|seen| seen.iter().copied().eq(0..5000)), "each once");
    });
    assert!(p.said_of(4321).starts_with("turn 1, ") && p.said_of(9999) == "of nobody's");
    assert!(p.line().starts_with("files: 5000 handles in 5000 slots "), "{}", p.line());
    assert_eq!(stay.len(), 5000);
    b.quiet();
}

/// Forty thousand names go in and out, most of them more than once: each is found with its own texture, those that are kept go in their order, and the
/// longest that one of them took is said.
#[test]
fn names_come_and_go_by_the_ten_thousand() {
    const ALL: u32 = 40_000;
    let Some(b) = Bench::new() else { return };
    let p = &b.port;
    let key = described(3, 64, 64, 1, 7, 28);
    let layout = tiles::layout(&key).expect("a layout");
    let name = |n: u32| Name { path: n % 97, index: n, first: n % 3 };
    let some: Vec<Arc<Tex>> = (0..7).map(|_| Tex::new(&p.card, &key, &layout, 0)).collect();
    let mut store = Store::default();
    let mut longest = Duration::ZERO;
    for n in 0..ALL {
        let began = Instant::now();
        assert!(store.enter(name(n), key, &some[n as usize % 7]));
        longest = longest.max(began.elapsed());
    }
    println!("the longest of {ALL} took {:.3} ms", longest.as_secs_f64() * 1000.0);
    assert!(!store.enter(name(5), key, &some[0]), "somebody has that one");
    for n in 0..ALL {
        let tex = store.find(name(n), &key).expect("it has a name");
        assert!(Arc::ptr_eq(&tex, &some[n as usize % 7]));
        // (Nothing of it is on the card: with the last one who has it the name goes.)
        store.leave(name(n), &tex);
        store.leave(name(n), &tex);
    }
    assert!(store.named.is_empty() && store.kept.is_empty() && store.kept_bytes == 0);
    b.quiet();
}

/// Slots that several threads write while the texture is on its way all come to show it: whoever was too early to see it is told.
#[test]
fn a_view_written_while_its_texture_comes_is_never_forgotten() {
    const EACH: u32 = 200;
    let Some(b) = Bench::new() else { return };
    let p = &b.port;
    let file = File::new(described(3, 256, 256, 1, 9, 98), 90);
    let handle = p.hand_out(&file.range(Kind::Whole, 0, None));
    let seen = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for t in 0..4 {
            let seen = &seen;
            s.spawn(move || {
                for n in 0..EACH {
                    let slot = 1000 * (t + 1) + n;
                    if let Seen::Here { what: Some(_), coming: false } = p.view(handle, slot, 1, None) {
                        lock(seen).push(slot);
                    }
                }
            });
        }
        bring(p, handle, &file.tiled);
        p.issued(handle);
        p.settle();
    });
    p.settle();
    let mut all = std::mem::take(&mut *lock(&seen));
    all.extend(b.said().into_iter().filter(|said| said.2.is_some()).map(|said| said.0));
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len() as u32, 4 * EACH);
    b.holds(handle, &file, 0);
    b.quiet();
}

/// Who has the books puts jobs into the queue and wakes nobody; that comes behind them, once for all of them.
#[test]
fn nobody_is_woken_with_the_books_held() {
    let Some(b) = Bench::new() else { return };
    let p = &b.port;
    let file = File::new(described(3, 256, 256, 1, 9, 98), 71);
    let handle = p.hand_out(&file.range(Kind::Whole, 0, None));
    bring(p, handle, &file.tiled);
    let mut behind = Behind::default();
    {
        let mut books = p.books();
        books.get(handle).expect("it is there").changes.back_mut().expect("a change").issued = true;
        p.advance(&mut books, handle, &mut behind);
        assert!(behind.sent && behind.odd.is_empty(), "its job waits for whoever sends it");
        // One that never got a byte is told of, but not yet.
        let mut r = Record::new(file.key, p.layout(&file.key), Kind::Whole);
        p.open(&mut books.store, &mut r, 0, (0, file.layout.desc.mips));
        let nothing = books.insert(r).expect("a handle");
        books.get(nothing).expect("it is there").changes.back_mut().expect("a change").issued = true;
        p.advance(&mut books, nothing, &mut behind);
        assert_eq!(behind.odd.len(), 1);
        assert!(lock(&p.odd).is_empty());
    }
    p.behind(behind);
    assert_eq!(lock(&p.odd).values().sum::<u64>(), 1);
    p.settle();
    b.holds(handle, &file, 0);
    b.quiet();
}

/// Whoever waits for the books knows where the one who has them took them, however many there are.
#[test]
fn whoever_waits_for_the_books_knows_who_has_them() {
    let Some(b) = Bench::new() else { return };
    let p = &b.port;
    let (books, here) = (p.books(), line!());
    assert_eq!(p.holder.load(Relaxed), here);
    std::thread::scope(|s| {
        let all: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    let (books, waited) = lock_watched(&p.books, || p.holder.load(Relaxed));
                    drop(books);
                    waited.map(|w| w.0)
                })
            })
            .collect();
        std::thread::sleep(Duration::from_millis(30));
        drop(books);
        // (One that began late did not wait.)
        let said: Vec<Option<u32>> = all.into_iter().map(|t| t.join().expect("he had them")).collect();
        assert!(said.iter().flatten().count() > 0 && said.iter().flatten().all(|&line| line == here), "{said:?}, not {here}");
    });
    b.quiet();
}

#[test]
fn heap_mend_is_on_by_default_and_evicts_before_compaction_deadlock() {
    const MIB: u64 = 1 << 20;
    if std::env::var_os("XIAOHU_NATIVE_PC_FILES_HEAP_MEND").is_none() {
        assert!(heap_mend());
    }
    if std::env::var_os("XIAOHU_NATIVE_FILES_PACED_TRIM").is_none() {
        assert!(!paced_trim());
    }
    assert_eq!(paced_trim_most(1_000 * MIB, 1_500 * MIB, 800 * MIB, false), 1_436 * MIB);
    assert_eq!(paced_trim_most(1_000 * MIB, 1_500 * MIB, 300 * MIB, false), 1_000 * MIB);
    assert_eq!(paced_trim_most(1_000 * MIB, 1_500 * MIB, 800 * MIB, true), 1_000 * MIB);
    // Measured state before a 227 ms CreateHeap stall on a 12 GB card: free 826 MiB < 1024 MiB reserve, 231 MiB spare holes < 5052/8 compaction floor.
    let (budget, used, heaps, spare, kept) = (10_788 * MIB, 9_962 * MIB, 5_052 * MIB, 231 * MIB, 3_879 * MIB);
    let stock = trim_limit(budget, used, heaps, spare, kept, 0, 0, 0, false);
    assert!(stock > kept, "stock lets kept stay untouched while below reserve: {stock}");
    let mended = trim_limit(budget, used, heaps, spare, kept, 0, 0, 0, true);
    assert!(mended < kept, "mended evicts kept to open holes and wake compaction: {mended}");
    let evicted = kept - mended;
    assert!(spare + evicted >= heaps / 8, "new spare crosses compaction threshold");
    // Stability on the next trim tick before compaction returns any heap: kept+spare is invariant so nothing more evicts.
    let next = trim_limit(budget, used, heaps, spare + evicted, mended, 0, 0, 0, true);
    assert_eq!(next, mended);
    // When `unseen::left_free` is active (`eased = more + heaps / 8`), `heaps / 8` is not counted twice.
    let eased = 608 * MIB + heaps / 8;
    assert_eq!(trim_limit(budget, used, heaps, spare, kept, eased, 0, 0, true), trim_limit(budget, used, heaps, spare, kept, eased, 0, 0, false));
    // With ample free VRAM nothing is evicted.
    assert!(trim_limit(budget, 7_000 * MIB, heaps, spare, kept, 0, 0, 0, true) > kept);
    // Compaction slack applies on >= 9 GiB non-Wine budgets (12/16/24 GB), not on 6/8/10 GB budgets or Wine where compaction is off.
    assert!(!heap_mend_slack(true, false, false, false, Some(5_152 * MIB)));
    assert!(!heap_mend_slack(true, false, false, false, Some(7_083 * MIB)));
    assert!(!heap_mend_slack(true, false, false, false, Some(9_000 * MIB)));
    assert!(heap_mend_slack(true, false, false, false, Some(10_392 * MIB)));
    assert!(heap_mend_slack(true, false, false, false, Some(14_913 * MIB)));
    assert!(!heap_mend_slack(true, false, false, true, Some(10_392 * MIB)));
    assert!(heap_mend_slack(false, false, true, false, Some(7_083 * MIB)));
    assert!(heap_mend_slack(false, true, false, false, Some(7_083 * MIB)));
}

#[test]
fn kept_tight_caps_tight_budgets_cushions_roomy_ram_and_keeps_large_cards_open() {
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;
    if std::env::var_os("XIAOHU_NATIVE_KEPT_TIGHT").is_none() {
        assert!(!kept_tight());
    }
    let plenty_commit = 32 * GIB;
    // Real 8 GB card (~7.2 GiB) and 8 GB video memory limit (8192 MiB): capped at 256 MiB and cushioned by host_cache on >= 20 GiB RAM.
    for room in [7_200 * MIB, 8 * GIB] {
        assert_eq!(apply_kept_tight(room, 600 * MIB, 500 * MIB, false, false, plenty_commit), (KEPT_TIGHT, true));
        // Steady state at or below cap does not spuriously mark pressure.
        assert_eq!(apply_kept_tight(room, 256 * MIB, 500 * MIB, false, false, plenty_commit), (KEPT_TIGHT, false));
        // Tighter caller cap wins while still cushioning on roomy RAM.
        assert_eq!(apply_kept_tight(room, 400 * MIB, 128 * MIB, false, false, plenty_commit), (128 * MIB, true));
        // On <= 16 GB RAM (`careful`) or commit-bound trims, evicted VRAM textures drop cleanly instead of copying back into RAM.
        assert_eq!(apply_kept_tight(room, 600 * MIB, 500 * MIB, false, true, plenty_commit), (KEPT_TIGHT, false));
        assert_eq!(apply_kept_tight(room, 600 * MIB, 128 * MIB, false, false, 128 * MIB), (128 * MIB, false));
        // Existing VRAM pressure is always preserved.
        assert_eq!(apply_kept_tight(room, 256 * MIB, 500 * MIB, true, true, plenty_commit), (KEPT_TIGHT, true));
    }
    // Roomy cards (10, 12, 16, 24 GB) and unknown budget (0): cap and pressure untouched.
    for room in [0, 9 * GIB, 10_816 * MIB, 15_200 * MIB, 22_300 * MIB] {
        assert_eq!(apply_kept_tight(room, 2_950 * MIB, 2_400 * MIB, false, false, plenty_commit), (2_400 * MIB, false));
    }
    // 12 GB Series S snapshot (sq.log): compaction slack trims once without double-evicting on the next tick.
    let (budget, used, heaps, spare, kept) = (10_816 * MIB, 10_024 * MIB, 4_332 * MIB, 223 * MIB, 2_950 * MIB);
    let mended = trim_limit(budget, used, heaps, spare, kept, 0, 0, 0, true);
    assert_eq!(mended, 2_941 * MIB - heaps / 8);
    assert_eq!(mended >> 20, 2_399);
    assert!(spare + (kept - mended) >= heaps / 8);
    assert_eq!(trim_limit(budget, used, heaps, spare + (kept - mended), mended, 0, 0, 0, true), mended);
}

/// `XIAOHU_NATIVE_COARSER_FROM_CARD`: a whole set that begins at a coarser level than one the card has of the same picture is copied from that one and
/// not read, whether that is shown or only kept; it has every byte the file has, and the job that copies keeps its source, whatever becomes of that.
#[test]
fn a_coarser_whole_set_is_copied_from_a_finer_one_on_the_card() {
    let Some(b) = Bench::new() else { return };
    let file = File::new(described(3, 256, 256, 1, 9, 98), 12);
    let other = File::new(described(3, 256, 256, 1, 9, 98), 13);
    let (p, f) = (&b.port, &b.port);
    let from = |first: u32| file.range(Kind::Whole, first, Some(2));
    let fine = p.hand_out(&from(1));
    b.read(fine, 0, &file.tiled[..file.layout.bytes_from(1) as usize], true);
    p.issued(fine);
    f.settle();
    b.holds(fine, &file, 1);
    // Without the part it is read as ever.
    let read = p.hand_out(&from(2));
    assert!(p.wants_reads(read), "off: the coarser set is read");
    p.release(read);
    let reads_before = f.counts.reads.load(Relaxed);
    COARSER_IN_TEST.set(true);
    // From one that is shown.
    let coarse = p.hand_out(&from(2));
    assert!(!p.wants_reads(coarse), "the finer set on the card answers the read");
    p.issued(coarse);
    f.settle();
    b.holds(coarse, &file, 2);
    b.holds(fine, &file, 1);
    // The next time its own name is found: nothing is copied for that.
    let again = p.hand_out(&from(2));
    assert!(!p.wants_reads(again));
    p.issued(again);
    f.settle();
    assert_eq!(f.counts.from_finer.load(Relaxed), 1);
    p.release(again);
    // From one that is only kept, and of two finer ones the nearer.
    p.release(fine);
    f.frame();
    {
        let books = f.books();
        let name = Name { path: 7, index: 2, first: 3 };
        assert_eq!(books.store.finer(name, &file.key).map(|t| t.held), Some(2), "the nearer of the two");
        assert_eq!(books.store.finer(Name { first: 1, ..name }, &file.key).map(|t| t.held), None, "nothing finer than the finest there is");
        assert_eq!(books.store.finer(Name { index: 3, ..name }, &file.key).map(|t| t.held), None, "another picture");
    }
    let coarser = p.hand_out(&from(3));
    assert!(!p.wants_reads(coarser));
    p.issued(coarser);
    // What it is copied from goes before the card may have copied: the job holds it.
    p.release(coarse);
    f.frame();
    drop(f.books().store.trim(0));
    f.settle();
    b.holds(coarser, &file, 3);
    assert_eq!(f.counts.from_finer.load(Relaxed), 2);
    assert_eq!(f.counts.reads.load(Relaxed), reads_before, "no storage reads");
    // A finer set than any on the card, another picture, and a texture that grows in place are read.
    assert!(p.wants_reads(p.hand_out(&from(2))), "finer than what is there");
    assert!(p.wants_reads(p.hand_out(&other.range(Kind::Whole, 4, Some(3)))), "another picture");
    assert!(p.wants_reads(p.hand_out(&file.range(Kind::InPlace, 4, Some(2)))), "in place");
    assert!(p.wants_reads(p.hand_out(&file.range(Kind::Whole, 4, None))), "one without a name in the files");
    assert_eq!(f.counts.from_finer.load(Relaxed), 2);
    COARSER_IN_TEST.set(false);
    println!("{}", f.line());
    b.quiet();
}

/// `XIAOHU_NATIVE_KEPT_COMES_BACK`: of the kept, one that was asked for again after somebody had let go of it goes after one that never was, and stays
/// below the floor where nothing else may; what never came back goes there too, and without a floor all of it goes.
#[test]
fn what_came_back_is_the_last_of_the_kept_to_go() {
    let Some(b) = Bench::new() else { return };
    let (p, f) = (&b.port, &b.port);
    f.books().store.comes_back = true;
    let range = |file: &File, seed: u32| file.range(Kind::Whole, 0, Some(seed));
    let load = |seed: u32| {
        let file = File::new(described(3, 256, 256, 1, 9, 98), seed);
        let handle = p.hand_out(&range(&file, seed));
        b.read(handle, 0, &file.tiled, true);
        p.issued(handle);
        f.settle();
        (file, handle)
    };
    let ((first, a), (second, other)) = (load(1), load(2));
    // The first is let go and asked for again: the kept one answers, and it has come back once.
    p.release(a);
    let again = p.hand_out(&range(&first, 1));
    assert!(!p.wants_reads(again));
    p.issued(again);
    f.settle();
    b.holds(again, &first, 0);
    // Both are let go, the first before the other: by the time alone it would be the first to go.
    p.release(again);
    p.release(other);
    let kept = f.books().store.kept_bytes;
    assert!(kept > 0);
    let gone = f.books().store.trim_some(kept / 2, usize::MAX);
    assert_eq!(gone.iter().map(|g| g.0.index).collect::<Vec<_>>(), [2], "the one that never came back goes first");
    drop(gone);
    // Below the floor it stays though nothing may be kept, and one that never came back does not.
    assert!(f.books().store.trim_above(0, usize::MAX, kept).is_empty());
    let (_, other) = load(2);
    p.release(other);
    let gone = f.books().store.trim_above(0, usize::MAX, 4 * kept);
    assert_eq!(gone.iter().map(|g| g.0.index).collect::<Vec<_>>(), [2]);
    drop(gone);
    // It is still there for the next who asks, and has come back twice then.
    let third = p.hand_out(&range(&first, 1));
    assert!(!p.wants_reads(third));
    p.issued(third);
    f.settle();
    b.holds(third, &first, 0);
    p.release(third);
    assert_eq!(f.books().store.named.values().map(|s| s.back).collect::<Vec<_>>(), [2]);
    // Above the floor, and without one, it goes as any other.
    assert_eq!(f.books().store.trim_above(0, usize::MAX, kept / 4).len(), 1);
    {
        let books = f.books();
        assert_eq!((books.store.kept_bytes, books.store.kept.len()), (0, 0));
    }
    let _ = second;
    f.settle();
    b.quiet();
}

/// `XIAOHU_NATIVE_PC_FOUND_DIRECT`: a handle answered from an already-landed card texture is shown directly without queuing an empty copy-queue list,
/// notifies existing slots, registers for compaction moves, and still waits on the copy queue if the texture has not landed or an earlier job is in flight.
#[test]
fn a_landed_card_hit_is_shown_directly_without_the_copy_queue() {
    let Some(b) = Bench::new() else { return };
    let (p, f) = (&b.port, &b.port);
    let file = File::new(described(3, 256, 256, 1, 9, 98), 1);
    let file2 = File::new(described(3, 256, 256, 1, 9, 98), 2);
    let a = p.hand_out(&file.range(Kind::Whole, 0, Some(1)));
    b.read(a, 0, &file.tiled, true);
    p.issued(a);
    f.settle();
    assert!(b.texture(a).expect("landed").is_landed());

    // Off: a card hit still queues a copy-queue job before the handle shows it.
    FOUND_DIRECT_IN_TEST.set(Some(false));
    let lists_off = f.card.lists_copied();
    let b_off = p.hand_out(&file.range(Kind::Whole, 0, Some(1)));
    assert!(!p.wants_reads(b_off));
    p.issued(b_off);
    assert!(b.texture(b_off).is_none(), "off path still waits on the copy queue");
    assert_eq!(f.counts.shown_direct.load(Relaxed), 0);
    f.settle();
    assert!(f.card.lists_copied() > lists_off, "off path submitted an empty copy-queue list");
    b.holds(b_off, &file, 0);
    p.release(b_off);

    // On: a landed hit is shown immediately with zero copy-queue lists, immediate non-coming view, and compaction registration.
    FOUND_DIRECT_IN_TEST.set(Some(true));
    let lists_before = f.card.lists_copied();
    let c_on = p.hand_out(&file.range(Kind::Whole, 0, Some(1)));
    assert!(!p.wants_reads(c_on));
    p.issued(c_on);
    assert_eq!(f.card.lists_copied(), lists_before, "no copy-queue list on direct hit");
    let shown = b.texture(c_on).expect("shown immediately");
    assert!(lock(&shown.by).contains(&c_on), "registered for compaction moves");
    assert!(matches!(f.view(c_on, 50, 1, Some(&view_from(0))), Seen::Here { what: Some(_), coming: false }));
    assert_eq!(f.counts.shown_direct.load(Relaxed), 1);
    f.settle();
    assert_eq!(f.card.lists_copied(), lists_before, "worker had nothing queued");
    b.holds(c_on, &file, 0);

    // Existing slot on an in-place/whole handle is notified synchronously when set_levels hits another landed texture.
    let coarse = p.hand_out(&file.range(Kind::Whole, 2, Some(1)));
    b.read(coarse, 0, &file.tiled[..file.layout.bytes_from(2) as usize], true);
    p.issued(coarse);
    f.settle();
    p.release(coarse);
    let _ = b.said();
    let lists_before_levels = f.card.lists_copied();
    p.set_levels(c_on, 2);
    assert!(!p.wants_reads(c_on));
    p.issued(c_on);
    assert_eq!(f.card.lists_copied(), lists_before_levels, "set_levels card hit sent no copy-queue list");
    assert_eq!(b.said(), [(50, 1, Some((0, u32::MAX)), false)]);
    assert_eq!(b.texture(c_on).expect("coarse").held, 2);
    assert_eq!(f.counts.shown_direct.load(Relaxed), 2);
    b.holds(c_on, &file, 2);

    // Unlanded texture already entered in the store must wait on the copy queue instead of publishing directly.
    let d1 = p.hand_out(&file2.range(Kind::Whole, 0, Some(2)));
    b.read(d1, 0, &file2.tiled, true);
    p.issued(d1);
    let d2 = p.hand_out(&file2.range(Kind::Whole, 0, Some(2)));
    assert!(!p.wants_reads(d2));
    p.issued(d2);
    assert!(b.texture(d2).is_none(), "unlanded hit must wait on the copy queue");
    assert_eq!(f.counts.shown_direct.load(Relaxed), 2);
    f.settle();
    b.holds(d2, &file2, 0);

    // A handle with an earlier upload still in flight keeps FIFO order through the copy queue even when the next change hits a landed texture.
    let e = p.hand_out(&file.range(Kind::InPlace, 1, Some(1)));
    b.read(e, 0, &file.tiled[..file.layout.bytes_from(1) as usize], true);
    p.issued(e);
    p.set_levels(e, 0);
    assert!(!p.wants_reads(e));
    p.issued(e);
    assert!(b.texture(e).is_none(), "flying > 0 must not overtake earlier job");
    assert_eq!(f.counts.shown_direct.load(Relaxed), 2);
    f.settle();
    b.holds(e, &file, 0);

    FOUND_DIRECT_IN_TEST.set(None);
    p.release(a);
    p.release(c_on);
    p.release(d1);
    p.release(d2);
    p.release(e);
    f.settle();
    b.quiet();
}
