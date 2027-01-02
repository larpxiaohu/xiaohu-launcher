//! The programs a recorder draws with, kept from one of the engine's segments to the next, and what each is likely to be followed by
//! (`XIAOHU_NATIVE_PC_PROGRAM_BOOK`: `2` by itself, `1` without looking ahead, `0` not).
//!
//! The engine names a pipeline by an object of its device's. Which program of ours that is stands in books all recorders share ([`super::programs`]). To look
//! there takes a lock, a look-up and counts of who has what, in lines of the processor's cache that eight threads write. So a recorder has the last ones at
//! hand, but only 64, and none at a segment's beginning, for an object that is gone may have its address taken by another. The lighting has 470 to 690 different
//! programs in 1,000 to 1,400 calls, most of them once: of 730 to 970 changes of program 670 to 900 go to the shared books (worked out from frames that
//! were written down on 30 Dec 2026).
//!
//! The engine describes its 84,000 pipelines before play, and in play some sixteen more in six minutes. So how many it has described says whether what a recorder
//! knew still holds ([`Book::stands`]), and as long as it does the programs stay. (That number goes up once a new object has its place, and before the engine
//! hears of it: whoever is asked for that object sees the new number, and what was known of an older one there was known before.)
//!
//! With `2` the recorder looks ahead as well. A program's plan lies in a dozen places of memory, one naming the next, and nobody has read them since the frame
//! before. The passes come in much the same order each frame: so with each program stands which came behind it the last time, and while the one is
//! recorded the processor is told to fetch what the other has. That is a hint. If it is wrong, nothing but the hint was in vain.
//!
//! Neither changes what the list is told (`the_book_of_programs_changes_no_call` in the recorder's tests).
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Acquire, Ordering::Release};

/// So many places has a book, as a power of two: some three times the programs of a whole frame, for each has one place alone.
const BITS: u32 = 12;
/// Sets in [`KeyBook`] as a power of two (2-way LRU: 2,048 graphics pipeline keys per graphics recorder, 128 KiB).
const KEY_BITS: u32 = 10;
/// Bytes of a line of the processor's cache.
const LINE: usize = 64;

/// A number on lines of its own: all who record read it at each other program, and in play hardly anybody writes it.
#[repr(align(128))]
struct Alone(AtomicU64);
static DESCRIBED: Alone = Alone(AtomicU64::new(0));

/// The engine has described another pipeline: its object has its place, and the engine does not know of it yet.
pub(super) fn one_more() {
    DESCRIBED.0.fetch_add(1, Release);
}

/// How many it has described so far.
#[inline]
pub(super) fn described() -> u64 {
    DESCRIBED.0.load(Acquire)
}

/// What the switch asks for: nothing, the book, to look ahead too.
fn level(said: Option<&str>) -> u8 {
    match said.map(|text| text.trim().to_ascii_lowercase()).as_deref() {
        Some("" | "0" | "off" | "false" | "no") => 0,
        None | Some("2") => 2,
        Some(_) => 1,
    }
}

/// A book for a recorder that is made, if there are to be any.
pub(super) fn wanted<P>() -> Option<Book<P>> {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    let level = *LEVEL.get_or_init(|| {
        let level = level(std::env::var("XIAOHU_NATIVE_PC_PROGRAM_BOOK").ok().as_deref());
        if level != 0 {
            let ahead = if level == 2 { ", and looks ahead to the next one" } else { "" };
            tracing::info!("PC renderer: a recorder keeps its programs from segment to segment{ahead} (XIAOHU_NATIVE_PC_PROGRAM_BOOK={level})");
        }
        level
    });
    (level != 0).then(|| Book::new(level == 2))
}

/// Where in memory something lies that is about to be read, by lines.
#[derive(Clone, Copy)]
pub(super) struct Lines {
    count: u32,
    all: [usize; Lines::MOST],
}

impl Lines {
    /// (With these a [`Way`] is four lines.)
    const MOST: usize = 29;
    const NONE: Lines = Lines { count: 0, all: [0; Lines::MOST] };

    /// These are read. (Of a long row its beginning alone: that such a one goes on the processor sees by itself.)
    pub(super) fn of<T>(&mut self, row: &[T]) {
        const EACH: usize = 4 * LINE;
        let (from, bytes) = (row.as_ptr() as usize, size_of_val(row).min(EACH));
        if bytes != 0 {
            let (first, last) = (from / LINE, (from + bytes - 1) / LINE);
            (first..=last).for_each(|line| self.at(line * LINE));
        }
    }

    /// The line with this address is read.
    pub(super) fn at(&mut self, address: usize) {
        let (line, there) = (address / LINE * LINE, self.count as usize);
        if there < Lines::MOST && !self.all[..there].contains(&line) {
            self.all[there] = line;
            self.count += 1;
        }
    }

    #[inline]
    fn fetch(&self) {
        self.all[..self.count as usize].iter().for_each(|&line| fetch(line));
    }
}

/// Tells the processor that a line may be wanted soon.
#[inline]
fn fetch(address: usize) {
    // SAFETY: a hint: the program reads nothing by it, and any address will do.
    unsafe { std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(address as *const i8) };
}

/// What a recorder knows of a program to have it at hand sooner.
#[repr(align(64))]
#[derive(Clone, Copy)]
struct Way {
    /// Whose this is (0: nobody's).
    object: usize,
    /// The place of the one that came behind it the last time.
    next: u32,
    lines: Lines,
}

const _: () = assert!(size_of::<Way>() == 4 * LINE);

/// The programs of one recorder, by the engine's objects. (`P`: what is known of one. The one in use is with the recorder, not in here: to count that two have
/// it would be to write where others read.)
pub(super) struct Book<P> {
    /// How many pipelines the engine had described when the recorder last looked.
    described: u64,
    places: Box<[Option<(usize, P)>]>,
    held: usize,
    /// Empty: nobody looks ahead.
    ways: Box<[Way]>,
    /// The place of the one in use.
    now: usize,
}

/// (The objects lie at even steps: the upper bits of a product spread these.)
#[inline]
fn place(object: usize) -> usize {
    object.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (usize::BITS - BITS)
}

impl<P> Book<P> {
    pub(super) fn new(looks_ahead: bool) -> Book<P> {
        let ways = if looks_ahead { 1 << BITS } else { 0 };
        Book {
            described: 0,
            places: (0..1usize << BITS).map(|_| None).collect(),
            held: 0,
            ways: vec![Way { object: 0, next: 0, lines: Lines::NONE }; ways].into(),
            now: 0,
        }
    }

    /// The engine has described so many pipelines ([`described`]). `false`: not as many as the last time. Then nothing is known any more, and what the recorder
    /// has in use does not count either: it may not come back in here.
    #[inline]
    pub(super) fn stands(&mut self, described: u64) -> bool {
        if self.described == described {
            return true;
        }
        self.described = described;
        self.forgets();
        false
    }

    #[cold]
    fn forgets(&mut self) {
        if self.held != 0 {
            self.held = 0;
            self.places.iter_mut().for_each(|known| *known = None);
            self.ways.iter_mut().for_each(|way| way.object = 0);
        } else if let Some(way) = self.ways.get_mut(self.now) {
            way.object = 0;
        }
    }

    /// What is known of an object, for who uses it now. ([`Self::put`] gives it back.)
    #[inline]
    pub(super) fn take(&mut self, object: usize) -> Option<P> {
        let (_, known) = self.places[place(object)].take_if(|(of, _)| *of == object)?;
        self.held -= 1;
        Some(known)
    }

    /// It is in use no longer. (Another one in its place goes.)
    #[inline]
    pub(super) fn put(&mut self, object: usize, known: P) {
        let was = self.places[place(object)].replace((object, known));
        self.held += usize::from(was.is_none());
    }

    /// This one is in use from now on, behind the one that was. `reads`: what of it a recorder reads, asked for once.
    #[inline]
    pub(super) fn comes(&mut self, object: usize, reads: impl FnOnce(&mut Lines)) {
        if self.ways.is_empty() {
            return;
        }
        let at = place(object);
        let before = std::mem::replace(&mut self.now, at);
        self.ways[before].next = at as u32;
        let way = &mut self.ways[at];
        if way.object != object {
            // (What follows a new one nobody knows. Its own lines are wanted right now.)
            *way = Way { object, next: at as u32, lines: Lines::NONE };
            reads(&mut way.lines);
        }
        let follows = way.next as usize;
        let next = &self.ways[follows];
        next.lines.fetch();
        // (And where the one behind that has its lines.)
        let behind = (&raw const self.ways[next.next as usize]) as usize;
        (0..size_of::<Way>() / LINE).for_each(|n| fetch(behind + n * LINE));
    }

    #[cfg(test)]
    pub(super) fn holds(&self) -> usize {
        self.held
    }
}

/// Folds the 32-byte graphics pipeline lookup key into a [`KeyBook`] set index.
#[inline]
fn key_place(key: &[u64; 4]) -> usize {
    const M1: u64 = 0x9e37_79b9_7f4a_7c15;
    const M2: u64 = 0x1319_8a2e_0370_7345;
    let a = u128::from(key[0] ^ key[2]) * u128::from(M1);
    let b = u128::from(key[1] ^ key[3]) * u128::from(M2);
    let h = (a as u64 ^ (a >> 64) as u64) ^ (b as u64 ^ (b >> 64) as u64);
    (h.wrapping_mul(M1) >> (u64::BITS - KEY_BITS)) as usize
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct KeyEntry {
    key: [u64; 4],
    /// Engine pipeline record (`object`, 0 when empty) and its finalized API object (`object + 0x38`).
    object: usize,
    pso: usize,
}

/// One 2-way LRU set of [`KeyBook`]: `way0` and `victim` share cache line 0; `way1` sits cleanly on cache line 1.
#[repr(C, align(64))]
#[derive(Clone, Copy, Default)]
struct KeySet {
    way0: KeyEntry,
    victim: u8,
    _pad: [u8; 15],
    way1: KeyEntry,
}

const _: () = assert!(size_of::<KeySet>() == 2 * LINE);
const _: () = assert!(std::mem::offset_of!(KeySet, way1) == LINE);

/// Graphics pipeline records cached per recorder by their 32-byte engine lookup key (`XIAOHU_NATIVE_PC_PIPELINE_KEYS`),
/// bypassing the title's globally locked hash-table lookup (`+0xB5_A5D0`) on repeated keys.
pub(super) struct KeyBook {
    described: u64,
    sets: Box<[KeySet]>,
    held: usize,
}

impl KeyBook {
    pub(super) fn new() -> KeyBook {
        KeyBook { described: described(), sets: vec![KeySet::default(); 1 << KEY_BITS].into(), held: 0 }
    }

    /// Clears all cached keys whenever the engine has created or freed a pipeline ([`described`]).
    #[inline]
    pub(super) fn stands(&mut self, now: u64) -> bool {
        if self.described == now {
            return true;
        }
        self.described = now;
        self.forgets();
        false
    }

    #[cold]
    fn forgets(&mut self) {
        if self.held != 0 {
            self.held = 0;
            self.sets.iter_mut().for_each(|set| {
                set.way0.object = 0;
                set.way1.object = 0;
                set.victim = 0;
            });
        }
    }

    /// Returns `(object, pso)` for `key` if present.
    #[inline]
    pub(super) fn get(&mut self, key: &[u64; 4]) -> Option<(usize, usize)> {
        let set = &mut self.sets[key_place(key)];
        if set.way0.object != 0 && set.way0.key == *key {
            if set.victim != 1 {
                set.victim = 1;
            }
            return Some((set.way0.object, set.way0.pso));
        }
        if set.way1.object != 0 && set.way1.key == *key {
            if set.victim != 0 {
                set.victim = 0;
            }
            return Some((set.way1.object, set.way1.pso));
        }
        None
    }

    /// Inserts a finalized `(object, pso)` pair for `key`.
    #[inline]
    pub(super) fn put(&mut self, key: [u64; 4], object: usize, pso: usize) {
        if object == 0 || pso == 0 {
            return;
        }
        let set = &mut self.sets[key_place(&key)];
        if set.way0.object == 0 || set.way0.key == key {
            self.held += usize::from(set.way0.object == 0);
            set.way0 = KeyEntry { key, object, pso };
            set.victim = 1;
        } else if set.way1.object == 0 || set.way1.key == key {
            self.held += usize::from(set.way1.object == 0);
            set.way1 = KeyEntry { key, object, pso };
            set.victim = 0;
        } else if set.victim == 0 {
            set.way0 = KeyEntry { key, object, pso };
            set.victim = 1;
        } else {
            set.way1 = KeyEntry { key, object, pso };
            set.victim = 0;
        }
    }

    #[cfg(test)]
    pub(super) fn holds(&self) -> usize {
        self.held
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn a_program_is_known_until_another_pipeline_is_described() {
        let mut book = Book::new(false);
        assert!(book.stands(0) && book.take(0x1000).is_none());
        book.put(0x1000, "a");
        book.put(0x2000, "b");
        assert_eq!((book.holds(), book.take(0x1000), book.take(0x1000), book.holds()), (2, Some("a"), None, 1));
        book.put(0x1000, "a");
        // The same number, however often it is asked for, changes nothing. Another one leaves nothing.
        assert!(book.stands(0) && book.holds() == 2);
        assert!(!book.stands(1) && book.holds() == 0);
        assert!(book.stands(1) && book.take(0x1000).is_none() && book.take(0x2000).is_none());
    }

    #[test]
    fn one_place_has_one_program_and_never_answers_for_another() {
        let other = (2usize..).find(|&n| place(n) == place(1)).unwrap();
        let mut book = Book::new(true);
        book.put(1, "a");
        assert!(book.take(other).is_none() && book.holds() == 1);
        book.put(other, "b");
        assert_eq!((book.holds(), book.take(1), book.take(other), book.holds()), (1, None, Some("b"), 0));
    }

    #[test]
    fn each_program_names_the_one_that_came_behind_it() {
        let mut book = Book::<()>::new(true);
        let asked = Cell::new(0);
        let comes = |book: &mut Book<()>, object: usize| {
            book.comes(object, |lines| {
                asked.set(asked.get() + 1);
                lines.at(object + 5);
            });
        };
        let next = |book: &Book<()>, object: usize| book.ways[place(object)].next as usize;
        let row = [0x5000usize, 0x6000, 0x7000];
        for _ in 0..2 {
            row.iter().for_each(|&object| comes(&mut book, object));
        }
        assert_eq!(row.map(|object| next(&book, object)), [0x6000, 0x7000, 0x5000].map(place));
        assert_eq!((asked.get(), book.ways[place(0x6000)].lines.all[0]), (3, 0x6000), "what is read is asked for once");
        // The last time counts.
        comes(&mut book, 0x5000);
        comes(&mut book, 0x7000);
        assert_eq!(next(&book, 0x5000), place(0x7000));
        // When another pipeline has been described nobody goes by the lines of before.
        assert!(!book.stands(1));
        comes(&mut book, 0x7000);
        assert_eq!(asked.get(), 4);
        // Who does not look ahead asks for none.
        Book::<()>::new(false).comes(1, |_| panic!("nobody wants to know"));
    }

    #[test]
    fn lines_are_there_once_and_no_more_than_fit() {
        let mut lines = Lines::NONE;
        lines.of::<u64>(&[]);
        assert_eq!(lines.count, 0);
        let long = [0u64; 1000];
        lines.of(&long[..]);
        let there = lines.count;
        assert!((4..=5).contains(&there), "the beginning of a long row");
        lines.of(&long[..1]);
        assert_eq!(lines.count, there);
        (0..100usize).for_each(|n| lines.at((1 << 20) + n * LINE + 3));
        assert_eq!(lines.count as usize, Lines::MOST);
        assert!(lines.all.iter().all(|line| line % LINE == 0));
        lines.fetch();
    }

    #[test]
    fn the_switch_looks_ahead_by_itself() {
        assert_eq!([None, Some("0"), Some(" "), Some("Off"), Some("1"), Some("on"), Some(" 2 ")].map(level), [2, 0, 0, 0, 1, 1, 2]);
        if std::env::var_os("XIAOHU_NATIVE_PC_PROGRAM_BOOK").is_none() {
            assert!(wanted::<()>().is_some());
        }
        let before = described();
        one_more();
        assert!(described() > before);
    }

    #[test]
    fn key_book_caches_evicts_lru_and_invalidates_on_described() {
        let mut kb = KeyBook::new();
        let epoch = kb.described;
        assert!(kb.stands(epoch));
        // Null record or null PSO must never be cached; zero key with non-zero pair is allowed.
        kb.put([0; 4], 0, 0x10);
        kb.put([0; 4], 0x20, 0);
        assert_eq!((kb.holds(), kb.get(&[0; 4])), (0, None));
        kb.put([0; 4], 0x20, 0x10);
        assert_eq!((kb.holds(), kb.get(&[0; 4])), (1, Some((0x20, 0x10))));
        // Updating an existing key in place does not double-count `holds`.
        kb.put([0; 4], 0x24, 0x14);
        assert_eq!((kb.holds(), kb.get(&[0; 4])), (1, Some((0x24, 0x14))));

        // Find three distinct keys mapping to the same 2-way set and verify LRU eviction.
        let k0 = [0x1000_0000u64, 0, 0x0004_0102_0003_0001, 0x0000_0000_0000_001c];
        let target = key_place(&k0);
        let mut colliding = (1u64..).map(|n| [k0[0] + n * 256, k0[1], k0[2], k0[3]]).filter(|k| key_place(k) == target);
        let (k1, k2) = (colliding.next().unwrap(), colliding.next().unwrap());
        kb.put(k0, 0x100, 0x101);
        kb.put(k1, 0x200, 0x201);
        // Touch k0 so k1 becomes the LRU victim; inserting k2 must evict k1 and keep k0.
        assert_eq!(kb.get(&k0), Some((0x100, 0x101)));
        kb.put(k2, 0x300, 0x301);
        assert_eq!((kb.get(&k0), kb.get(&k1), kb.get(&k2)), (Some((0x100, 0x101)), None, Some((0x300, 0x301))));

        // Pipeline description epoch change invalidates all cached keys.
        assert!(kb.stands(epoch) && kb.holds() > 0);
        assert!(!kb.stands(epoch + 1) && kb.holds() == 0);
        assert_eq!((kb.get(&k0), kb.get(&k2), kb.get(&[0; 4])), (None, None, None));
    }

    #[test]
    fn key_place_spreads_keys_varying_in_each_word() {
        let count = 1usize << KEY_BITS;
        for word in 0..4 {
            let mut seen = vec![false; count];
            for i in 0..count as u64 {
                let mut k: [u64; 4] = [0x1_6800_0000, 0x2_4000_0000, 0x0004_0102_0003_0001, 0x001c_0000_0000_001c];
                k[word] = k[word].wrapping_add(i.wrapping_mul(if word < 2 { 256 } else { 1 }));
                seen[key_place(&k)] = true;
            }
            let used = seen.into_iter().filter(|&b| b).count();
            assert!(used > count / 2, "word {word}: only {used}/{count} sets reached");
        }
    }
}
