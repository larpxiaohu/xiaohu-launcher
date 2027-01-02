//! Of a buffer the engine fills again and again, only what changed goes to the card (`XIAOHU_NATIVE_PC_CHANGED_BYTES=1`; off until it is measured).
//!
//! When the engine is through with writing a buffer it does not say which part it wrote (in five players' logs not once), so all of it is copied: 15 to 30 MiB
//! a frame, 0.5 to 5 ms of its threads. Much of that is what the card has already. Here the bytes that went there last are kept beside, in ordinary memory;
//! what comes next is compared with them, and only the parts that differ are copied.
//!
//! **What must hold: the bytes kept are those on the card.**
//! 1. What is copied is taken from the kept bytes, behind they were brought up to date. So the two are the same whatever the engine writes meanwhile.
//! 2. Whoever writes there in another way has them forgotten, when he is through ([`forget`]): other buffers over the same bytes, a buffer made anew, one that goes.
//!    Somebody may be comparing at that moment. He has a number for it, and what he brings back under an old number is not taken ([`Book::back`]).
//! 3. What the card writes itself is never compared: buffers its programs may write (by their bind bits, `buffers.rs`), and the 64 KiB around whatever its
//!    copies, clocks and queries wrote ([`by_card`]). Nor is memory both see in place.
//!
//! A buffer is kept from its third filling on, and left alone when nearly all of it changes each time.
//!
//! (Whose the idea, the sizes and the rule for leaving one alone are: CREDITS.md. Written anew here.)
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::space::GRANULE;
use crate::engine::parts::{CHANGED_AVX512, CHANGED_BYTES};

/// Buffers of so many bytes are compared: smaller ones are copied faster, larger ones are the porter's ([`super::porter`]).
const LEAST: u64 = 16 << 10;
const LARGEST: u64 = 4 << 20;
/// What is compared at a time. One such part that did not change goes along between two that did: a copy more costs more than its bytes.
const PART: usize = 4 << 10;
/// So many bytes are kept at the most, of so many buffers.
const ROOM: u64 = 128 << 20;
const MOST: usize = 4096;
/// After so many comparisons it is looked whether they were worth it: with more than so many percent changed they were not.
const TRIED: u32 = 16;
const TOO_MUCH: u64 = 85;

#[derive(Debug, PartialEq)]
enum State {
    /// It was filled once.
    Seen,
    /// Somebody has its bytes just now.
    Away,
    Here(Vec<u8>),
    /// Nearly all of it changes each time.
    Whole,
}

struct Kept {
    len: u64,
    number: u64,
    state: State,
    times: u32,
    changed: u64,
}

/// What to do with a buffer that was filled.
#[derive(Debug, PartialEq)]
pub(super) enum Turn {
    /// All of it is copied (may be handed to [`super::porter`]), and [`filled`] is told.
    Whole,
    /// All of it is copied synchronously on the caller's thread (never handed to [`super::porter`]), and [`filled`] is told.
    Now,
    /// All of it is copied, from bytes that are brought [`back`] under this number.
    Keep(u64),
    /// What differs from these is copied, and they are brought back.
    Compare(u64, Vec<u8>),
}

/// No two of them share a byte.
struct Book {
    all: BTreeMap<u64, Kept>,
    /// Bytes of those that are here or away.
    bytes: u64,
    last: u64,
    /// 64 KiB the card wrote something in.
    by_card: BTreeSet<u64>,
}

fn granules(at: u64, len: u64) -> std::ops::RangeInclusive<u64> {
    at / GRANULE..=(at + len.max(1) - 1) / GRANULE
}

impl Book {
    const fn new() -> Book {
        Book { all: BTreeMap::new(), bytes: 0, last: 0, by_card: BTreeSet::new() }
    }

    fn takes(&mut self, at: u64, len: u64) -> Turn {
        if !self.by_card.is_empty() && self.by_card.range(granules(at, len)).next().is_some() {
            return Turn::Whole;
        }
        let full = self.bytes + len > ROOM;
        if let Some(kept) = self.all.get_mut(&at).filter(|kept| kept.len == len) {
            match std::mem::replace(&mut kept.state, State::Away) {
                State::Here(bytes) => return Turn::Compare(kept.number, bytes),
                State::Seen if !full => {
                    self.bytes += len;
                    return Turn::Keep(kept.number);
                }
                State::Whole => {
                    kept.state = State::Whole;
                    return Turn::Whole;
                }
                // (Two fill it at once, or room is full while Seen: copy synchronously so pc-porter never races an in-flight diff or doubles fill #2.)
                was => kept.state = was,
            }
            return Turn::Now;
        }
        self.forget(at, len);
        if self.all.len() < MOST {
            self.last += 1;
            self.all.insert(at, Kept { len, number: self.last, state: State::Seen, times: 0, changed: 0 });
            return Turn::Now;
        }
        Turn::Whole
    }

    /// `changed`: how many of them were copied.
    fn back(&mut self, at: u64, number: u64, bytes: Vec<u8>, changed: u64) {
        let Some(kept) = self.all.get_mut(&at).filter(|kept| kept.number == number && kept.state == State::Away) else { return };
        kept.times += 1;
        kept.changed += changed;
        kept.state = State::Here(bytes);
        if kept.times == TRIED {
            if kept.changed * 100 > kept.len * u64::from(TRIED) * TOO_MUCH {
                kept.state = State::Whole;
                self.bytes -= kept.len;
            }
            (kept.times, kept.changed) = (0, 0);
        }
    }

    /// Those that share a byte with these.
    fn forget(&mut self, at: u64, len: u64) {
        while let Some((&from, kept)) = self.all.range(..at + len.max(1)).next_back()
            && from + kept.len > at
        {
            if matches!(kept.state, State::Here(_) | State::Away) {
                self.bytes -= kept.len;
            }
            self.all.remove(&from);
        }
    }

    /// What was filled whole without us: one that is seen for the first time stays seen, and one of which all is copied anyway stays that.
    fn filled(&mut self, at: u64, len: u64) {
        if !self.all.get(&at).is_some_and(|kept| kept.len == len && matches!(kept.state, State::Seen | State::Whole)) {
            self.forget(at, len);
        }
    }
}

static BOOK: Mutex<Book> = Mutex::new(Book::new());
/// There is something in it.
static ANY: AtomicBool = AtomicBool::new(false);

/// Since the start: buffers compared and their bytes, and what of these was copied; bytes copied whole because the card's programs may write them.
static COMPARED: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static CARDS: AtomicU64 = AtomicU64::new(0);

fn book() -> MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
thread_local! {
    /// It is on for this thread.
    pub(super) static TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a buffer of so many bytes is one for this.
pub(super) fn is_for(len: u64) -> bool {
    #[cfg(test)]
    if TEST.get() {
        return (LEAST..=LARGEST).contains(&len);
    }
    (LEAST..=LARGEST).contains(&len) && CHANGED_BYTES.on()
}

/// The engine filled a buffer: `len` bytes at the title's address `at`, that [`is_for`] this.
pub(super) fn takes(at: u64, len: u64) -> Turn {
    let turn = book().takes(at, len);
    ANY.store(true, Release);
    turn
}

/// The bytes that are on the card now, `changed` of which were copied.
pub(super) fn back(at: u64, number: u64, bytes: Vec<u8>, changed: u64) {
    COMPARED.fetch_add(1, Relaxed);
    BYTES.fetch_add(bytes.len() as u64, Relaxed);
    COPIED.fetch_add(changed, Relaxed);
    book().back(at, number, bytes, changed);
}

/// Somebody wrote these bytes on the card without us, and is through; or nothing lies there any more.
pub(super) fn forget(at: u64, len: u64) {
    if ANY.load(Acquire) {
        book().forget(at, len);
    }
}

/// The same for a buffer that was filled whole.
pub(super) fn filled(at: u64, len: u64) {
    if ANY.load(Acquire) {
        book().filled(at, len);
    }
}

/// The card writes these bytes of the title's in a list that is being recorded.
pub(super) fn by_card(at: u64, len: u64) {
    // (Also while it is held off: it may be let go again.)
    let on = CHANGED_BYTES.on() || CHANGED_BYTES.is_in_place();
    #[cfg(test)]
    let on = on || TEST.get();
    if on && len != 0 {
        let mut book = book();
        book.by_card.extend(granules(at, len));
        book.forget(at, len);
    }
}

/// The buffer that lay there is gone, and what the card wrote in it.
pub(super) fn gone(at: u64, len: u64) {
    if ANY.load(Acquire) {
        let mut book = book();
        book.forget(at, len);
        // (Others may lie in the first and the last 64 KiB.)
        let (first, end) = (at.div_ceil(GRANULE), (at + len) / GRANULE);
        if !book.by_card.is_empty() && first < end {
            let inside: Vec<u64> = book.by_card.range(first..end).copied().collect();
            inside.iter().for_each(|g| _ = book.by_card.remove(g));
        }
    }
}

/// A buffer that would be one for this, if the card's programs could not write it.
pub(super) fn is_the_cards(len: u64) {
    CARDS.fetch_add(len, Relaxed);
}

/// Compares two equal-length byte slices using 64-byte AVX-512F loads (256 bytes per iteration).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn equal_avx512(a: &[u8], b: &[u8]) -> bool {
    use std::arch::x86_64::{__m512i, _mm512_loadu_si512, _mm512_or_si512, _mm512_test_epi64_mask, _mm512_xor_si512};
    debug_assert_eq!(a.len(), b.len());
    let (a_blocks, a_tail) = a.as_chunks::<256>();
    let (b_blocks, b_tail) = b.as_chunks::<256>();
    for (ac, bc) in a_blocks.iter().zip(b_blocks) {
        // SAFETY: each chunk is 256 bytes = 4 * 64-byte unaligned loads.
        unsafe {
            let ap = ac.as_ptr().cast::<__m512i>();
            let bp = bc.as_ptr().cast::<__m512i>();
            let x0 = _mm512_xor_si512(_mm512_loadu_si512(ap), _mm512_loadu_si512(bp));
            let x1 = _mm512_xor_si512(_mm512_loadu_si512(ap.add(1)), _mm512_loadu_si512(bp.add(1)));
            let x2 = _mm512_xor_si512(_mm512_loadu_si512(ap.add(2)), _mm512_loadu_si512(bp.add(2)));
            let x3 = _mm512_xor_si512(_mm512_loadu_si512(ap.add(3)), _mm512_loadu_si512(bp.add(3)));
            let any = _mm512_or_si512(_mm512_or_si512(x0, x1), _mm512_or_si512(x2, x3));
            if _mm512_test_epi64_mask(any, any) != 0 {
                return false;
            }
        }
    }
    a_tail == b_tail
}

/// Compares two equal-length byte slices using 32-byte AVX2 loads (128 bytes per iteration).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn equal_avx2(a: &[u8], b: &[u8]) -> bool {
    use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_or_si256, _mm256_testz_si256, _mm256_xor_si256};
    debug_assert_eq!(a.len(), b.len());
    let (a_blocks, a_tail) = a.as_chunks::<128>();
    let (b_blocks, b_tail) = b.as_chunks::<128>();
    for (ac, bc) in a_blocks.iter().zip(b_blocks) {
        // SAFETY: each chunk is 128 bytes = 4 * 32-byte unaligned loads.
        unsafe {
            let ap = ac.as_ptr().cast::<__m256i>();
            let bp = bc.as_ptr().cast::<__m256i>();
            let x0 = _mm256_xor_si256(_mm256_loadu_si256(ap), _mm256_loadu_si256(bp));
            let x1 = _mm256_xor_si256(_mm256_loadu_si256(ap.add(1)), _mm256_loadu_si256(bp.add(1)));
            let x2 = _mm256_xor_si256(_mm256_loadu_si256(ap.add(2)), _mm256_loadu_si256(bp.add(2)));
            let x3 = _mm256_xor_si256(_mm256_loadu_si256(ap.add(3)), _mm256_loadu_si256(bp.add(3)));
            let any = _mm256_or_si256(_mm256_or_si256(x0, x1), _mm256_or_si256(x2, x3));
            if _mm256_testz_si256(any, any) == 0 {
                return false;
            }
        }
    }
    a_tail == b_tail
}

fn differing_with(now: &[u8], before: &[u8], equal: impl Fn(&[u8], &[u8]) -> bool) -> Vec<std::ops::Range<usize>> {
    let mut all: Vec<std::ops::Range<usize>> = Vec::new();
    for (n, (a, b)) in now.chunks(PART).zip(before.chunks(PART)).enumerate() {
        if equal(a, b) {
            continue;
        }
        let (from, to) = (n * PART, n * PART + a.len());
        match all.last_mut() {
            Some(last) if from - last.end <= PART => last.end = to,
            _ => all.push(from..to),
        }
    }
    all
}

/// The stretches of `now` that are not what `before` says, in whole parts.
pub(super) fn differing(now: &[u8], before: &[u8]) -> Vec<std::ops::Range<usize>> {
    #[cfg(target_arch = "x86_64")]
    if CHANGED_AVX512.on() {
        if std::is_x86_feature_detected!("avx512f") {
            // SAFETY: AVX-512F detected at runtime.
            return differing_with(now, before, |a, b| unsafe { equal_avx512(a, b) });
        }
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 detected at runtime.
            return differing_with(now, before, |a, b| unsafe { equal_avx2(a, b) });
        }
    }
    differing_with(now, before, |a, b| a == b)
}

pub(super) fn line() -> String {
    if !CHANGED_BYTES.is_in_place() {
        return String::new();
    }
    let n = |v: &AtomicU64| v.load(Relaxed);
    let (buffers, bytes, cards) = {
        let book = book();
        (book.all.len(), book.bytes, book.by_card.len())
    };
    format!(
        "; {} compared with what the card has ({} MiB, {} MiB of them copied), {buffers} known and {} MiB of them kept; {} MiB copied whole that the card's programs may write, \
         {cards} pieces of 64 KiB with something else of the card's",
        n(&COMPARED),
        n(&BYTES) >> 20,
        n(&COPIED) >> 20,
        bytes >> 20,
        n(&CARDS) >> 20,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEN: u64 = 64 << 10;

    /// Fills a buffer of which `changed` bytes are others; whether it was compared.
    fn fill(book: &mut Book, at: u64, changed: u64) -> bool {
        match book.takes(at, LEN) {
            Turn::Whole | Turn::Now => false,
            Turn::Keep(number) => {
                book.back(at, number, vec![0; LEN as usize], LEN);
                false
            }
            Turn::Compare(number, bytes) => {
                book.back(at, number, bytes, changed);
                true
            }
        }
    }

    #[test]
    fn what_differs_comes_in_whole_parts_and_neighbours_go_together() {
        let before = vec![1u8; 10 * PART + 100];
        let mut now = before.clone();
        assert!(differing(&now, &before).is_empty());
        now[0] = 2;
        // (One part between two goes along, two do not.)
        now[2 * PART + 5] = 2;
        now[5 * PART + PART - 1] = 2;
        now[10 * PART + 99] = 2;
        assert_eq!(differing(&now, &before), [0..3 * PART, 5 * PART..6 * PART, 10 * PART..10 * PART + 100]);
        assert_eq!(differing(&vec![9; now.len()], &before).iter().map(|all| (all.start, all.end)).collect::<Vec<_>>(), [(0, now.len())]);
    }

    #[test]
    fn a_buffer_is_compared_from_its_third_filling_on() {
        let mut book = Book::new();
        let at = 5 << 20;
        assert_eq!([0; 4].map(|_| fill(&mut book, at, 4096)), [false, false, true, true]);
        assert_eq!(book.bytes, LEN);
        // Another length at the same place is another buffer.
        assert_eq!(book.takes(at, LEN / 2), Turn::Now);
        assert_eq!((book.all.len(), book.bytes), (1, 0));
    }

    #[test]
    fn what_somebody_else_wrote_is_forgotten_also_while_it_is_compared() {
        let mut book = Book::new();
        let at = 5 << 20;
        (0..3).for_each(|_| _ = fill(&mut book, at, 0));
        // A neighbour changes nothing, one byte does.
        book.forget(at + LEN, 100);
        book.forget(at - 100, 100);
        let Turn::Compare(number, bytes) = book.takes(at, LEN) else { panic!("it is kept") };
        // (Who comes meanwhile copies all of it.)
        assert_eq!(book.takes(at, LEN), Turn::Now);
        book.filled(at, LEN);
        assert!(book.all.is_empty() && book.bytes == 0);
        book.back(at, number, bytes, 0);
        assert!(book.all.is_empty() && book.bytes == 0, "an old number brings nothing back");
        // Nor when the same place is known again.
        assert_eq!(book.takes(at, LEN), Turn::Now);
        book.back(at, number, vec![0; LEN as usize], 0);
        assert_eq!(book.all[&at].state, State::Seen);
        // Several at once.
        (0..4).for_each(|n| _ = fill(&mut book, at + n * LEN, 0));
        book.forget(at + LEN - 1, LEN + 2);
        assert_eq!(book.all.keys().copied().collect::<Vec<_>>(), [at + 3 * LEN]);
    }

    #[test]
    fn what_changes_all_the_time_is_left_alone() {
        let mut book = Book::new();
        let (much, little) = (5 << 20, 6 << 20);
        let compared = |book: &mut Book, at, changed| (0..60).filter(|_| fill(book, at, changed)).count();
        assert_eq!(compared(&mut book, much, LEN), TRIED as usize - 1);
        assert_eq!(book.all[&much].state, State::Whole);
        assert_eq!((compared(&mut book, little, LEN / 2), book.bytes), (58, LEN));
        // It stays that when it is filled without us, until it goes.
        book.filled(much, LEN);
        assert_eq!(book.takes(much, LEN), Turn::Whole);
        book.forget(much, 1);
        assert!(!book.all.contains_key(&much));
    }

    #[test]
    fn seen_and_concurrent_away_fills_stay_synchronous_while_whole_allows_porter() {
        let mut book = Book::new();
        let at = 8 << 20;
        assert_eq!(book.takes(at, LEN), Turn::Now);
        let Turn::Keep(num) = book.takes(at, LEN) else { panic!("expected Keep on second fill") };
        assert_eq!(book.takes(at, LEN), Turn::Now, "State::Away must never hand off asynchronously to pc-porter");
        book.back(at, num, vec![0; LEN as usize], LEN);
        book.by_card.extend(granules(at, LEN));
        assert_eq!(book.takes(at, LEN), Turn::Whole);
    }

    #[test]
    fn no_more_is_kept_than_there_is_room_for() {
        let mut book = Book::new();
        let fits = ROOM / LEN;
        for n in 0..fits + 5 {
            (0..2).for_each(|_| _ = fill(&mut book, n * LEN, 0));
        }
        assert_eq!(book.bytes, ROOM);
        assert!(fill(&mut book, 0, 0) && !fill(&mut book, fits * LEN, 0));
        // Where one goes another is kept.
        book.forget(0, LEN);
        assert!(!fill(&mut book, fits * LEN, 0) && fill(&mut book, fits * LEN, 0));
    }

    #[test]
    fn what_the_card_writes_is_never_compared() {
        let mut book = Book::new();
        let at = 5 << 20;
        book.by_card.extend(granules(at + LEN - 8, 8));
        assert!((0..5).all(|_| !fill(&mut book, at, 0)) && book.all.is_empty());
        assert_eq!(granules(at - 1, 2), at / GRANULE - 1..=at / GRANULE);
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn simd_buffer_comparison_matches_scalar_across_offsets_and_tails() {
        let before: Vec<u8> = (0..6 * PART + 193).map(|i| (i.wrapping_mul(31) ^ 0x5a) as u8).collect();
        let check = |now: &[u8]| {
            let want = differing_with(now, &before, |a, b| a == b);
            if std::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 verified above.
                assert_eq!(differing_with(now, &before, |a, b| unsafe { equal_avx2(a, b) }), want);
            }
            if std::is_x86_feature_detected!("avx512f") {
                // SAFETY: AVX-512F verified above.
                assert_eq!(differing_with(now, &before, |a, b| unsafe { equal_avx512(a, b) }), want);
            }
        };
        check(&before);
        // Single-byte diffs across lane, 128B, 256B, part, and unaligned tail boundaries.
        for pos in [0, 31, 32, 63, 64, 127, 128, 255, 256, PART - 1, PART, 2 * PART + 65, 5 * PART + 255, 6 * PART, 6 * PART + 127, 6 * PART + 192] {
            let mut now = before.clone();
            now[pos] ^= 1;
            check(&now);
        }
        let mut multi = before.clone();
        multi[17] ^= 0xff;
        multi[2 * PART + 200] ^= 0x80;
        multi[6 * PART + 190] ^= 0x01;
        check(&multi);
    }
}
