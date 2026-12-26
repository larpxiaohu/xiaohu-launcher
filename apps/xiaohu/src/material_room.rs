//! Room in the title's memory for materials (build 1.0.2.1 only).
//!
//! The title keeps the constants and texture tables of every material in one
//! pool of 18 MiB, in a slab of its graphics heap that is laid out once at
//! the start. Its allocator (`+0xf9f00`) does not check that it found room:
//! with none left it marks bits far outside its own list and the title ends
//! with an access violation at `+0xfa05d` or `+0xf9f58`.
//!
//! **How full** (always, changes nothing): a line in the log each time an
//! eighth more of the pool is in use than ever before ([`tell`]).
//!
//! **Larger** (`XIAOHU_MATERIAL_POOL_MIB`, off): `64` or `on` has the slab
//! made larger by what the pool grows, once in the title's memory and once in
//! the card's copy of the graphics heap; `fit` only gives the pool what the
//! title's slab leaves unused, which costs nothing. The title's own code
//! places everything behind the pool from the sizes it is given; the room for
//! the grown record pool ([`crate::record_room`]) is kept free first. If the
//! larger slab cannot be had, the title gets its own.

use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};

use xiaohu_game::hooks::RecordPool;
use xiaohu_loader::callhook::Regs;

const SWITCH: &str = "XIAOHU_MATERIAL_POOL_MIB";
const SWITCH_ALIAS: &str = "VICTORY_MATERIAL_POOL_MIB";

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
/// The title's own size, and the largest asked for.
const STOCK_MIB: u32 = 18;
const MOST_MIB: u32 = 64;
/// The title rounds the slab up to this.
const PAGE: u64 = 64 * KIB;

/// `slabs() -> bool`: has the graphics heap's slabs made, their sizes from
/// two u64 of which the first is the slab the pool lies in; on failure it
/// takes back what it did.
const SLABS: usize = 0x5C5_FF00;
// push r15, r14, rsi, rdi, rbx; sub rsp, 40h.
const SLABS_ENTRY: [u8; 11] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40];
const SLAB_ASKED: usize = 0xA94_3918;
/// `layout(sizes, ..)`: lays the slabs out.
const LAYOUT: usize = 0xCC_8170;
// push r15, r14, r13.
const LAYOUT_ENTRY: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
/// In `sizes`, u32 each: KiB of the one buffer and of each of the two buffers
/// before the pool, records behind it, KiB of the pool.
const SIZES_AT: usize = 0x10;
/// Code that says so: the two buffers' and the pool's words, the check
/// against the slab's size, the slab's size as it is asked for.
const READS: [(usize, &[u8]); 5] = [
    (0xCC_81E5, &[0xC5, 0xFA, 0x7E, 0x49, 0x10]),
    (0xCC_8205, &[0x8B, 0x69, 0x1C]),
    (0xCC_83EC, &[0x8B, 0x40, 0x18]),
    (0xCC_84F6, &[0x48, 0x3B, 0x0D, 0x1B, 0x66, 0xAE, 0x06, 0x76, 0x01, 0xCC]),
    (0x5C5_FF68, &[0xC5, 0xF9, 0xD4, 0x05, 0xA8, 0x39, 0xCE, 0x04]),
];
/// The pool's list, a bit set for each free 16 bytes: its words' address,
/// their number and the number of bits (u32).
const FREE_BITS: usize = 0x760_E170;
const FREE_WORDS: usize = 0x760_E178;
const BITS: usize = 0x760_E17C;
const UNIT: u64 = 16;

/// What is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Room {
    /// What the title's slab leaves unused.
    Fit,
    /// So many MiB, in a larger slab.
    Mib(u32),
}

fn asked(value: Option<&OsStr>) -> Option<Room> {
    let text = xiaohu_core::switch::unquoted(value?.to_str()?.trim()).trim();
    if text.is_empty() {
        return None;
    }
    if text.eq_ignore_ascii_case("fit") {
        return Some(Room::Fit);
    }
    match xiaohu_core::switch::on_off(text) {
        Some(true) => return Some(Room::Mib(MOST_MIB)),
        Some(false) => return None,
        None => {}
    }
    match text.parse::<u32>() {
        Ok(mib) if mib > STOCK_MIB => Some(Room::Mib(mib.min(MOST_MIB))),
        Ok(_) => None,
        Err(_) => {
            tracing::warn!("{SWITCH}: {text:?} is not a size, `fit` or a switch word; the title's own size is kept");
            None
        }
    }
}

struct Plan {
    room: Room,
    pool: RecordPool,
    base: usize,
}

static PLAN: OnceLock<Plan> = OnceLock::new();
/// The function as it was.
static OWN_SLABS: AtomicUsize = AtomicUsize::new(0);
/// Bytes the slab is larger by.
static GROWN: AtomicU64 = AtomicU64::new(0);

/// Bytes the slab of the pool and of the records is larger by than the
/// title's.
pub(crate) fn grown() -> usize {
    GROWN.load(Ordering::Acquire) as usize
}

/// How much larger the slab has to be. A page over, for what the title
/// rounds up behind the pool.
fn more(room: Room) -> u64 {
    match room {
        Room::Fit => 0,
        Room::Mib(mib) => u64::from(mib - STOCK_MIB) * MIB + PAGE,
    }
}

/// In place of `slabs`: with the larger slab, and with the title's own where
/// that one cannot be had.
extern "system" fn slabs() -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn() -> u64 = unsafe { std::mem::transmute(OWN_SLABS.load(Ordering::Acquire)) };
    let Some(plan) = PLAN.get() else { return original() };
    let more = more(plan.room);
    let size = (plan.base + SLAB_ASKED) as *mut u64;
    // SAFETY: an aligned global of the image, which only this function reads,
    // on the thread that is about to.
    let own = unsafe { size.read_volatile() };
    if more == 0 || !plan.pool.seen.contains(&(own.next_multiple_of(PAGE) as usize)) {
        if more != 0 {
            tracing::warn!(own, "material pool: the title's slab has another size than known, all as the title has it");
        }
        return original();
    }
    // SAFETY: as above.
    unsafe { size.write_volatile(own + more) };
    let made = original();
    if made as u8 != 0 {
        GROWN.store(more, Ordering::Release);
        return made;
    }
    tracing::warn!("material pool: no memory for a slab larger by {} KB, the title gets its own", more / KIB);
    // SAFETY: as above.
    unsafe { size.write_volatile(own) };
    original()
}

/// The four words of `sizes` that lie in the slab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sizes {
    one_kib: u32,
    each_of_two_kib: u32,
    records: u32,
    pool_kib: u32,
}

/// Bytes of a slab of `size` that no part takes, with a pool of `pool_kib`
/// and `records` records of `record` bytes; `None` if they do not fit. The
/// title aligns the records to their size and the end to 128.
fn spare(sizes: Sizes, pool_kib: u32, records: usize, record: usize, size: u64) -> Option<u64> {
    let kib = |n: u32| u64::from(n) * KIB;
    let parts = kib(sizes.one_kib) + 2 * kib(sizes.each_of_two_kib) + kib(pool_kib);
    let records = (records as u64).checked_mul(record as u64)?;
    size.checked_sub(parts.checked_add(records)?.checked_add(record as u64 + 127)?)
}

/// The pool's KiB in a slab of `size`: as many as asked for and as fit,
/// never fewer than the title's.
fn pool_kib(room: Room, sizes: Sizes, records: usize, record: usize, size: u64) -> u32 {
    let most = match room {
        Room::Fit => MOST_MIB,
        Room::Mib(mib) => mib,
    } * 1024;
    let Some(spare) = spare(sizes, sizes.pool_kib, records, record, size) else {
        return sizes.pool_kib;
    };
    let more = u32::try_from(spare / KIB).unwrap_or(u32::MAX);
    sizes.pool_kib.saturating_add(more).min(most).max(sizes.pool_kib)
}

/// Before `layout` runs, with its registers: RCX is `sizes`, the caller's
/// own copy on its stack.
unsafe extern "C" fn laying(regs: *mut Regs) {
    let Some(plan) = PLAN.get() else { return };
    // SAFETY: the thunk's saved registers; `sizes` is alive for the call and
    // its caller's to write; the slab's size is a global set before.
    unsafe {
        let at = ((*regs).rcx as usize + SIZES_AT) as *mut Sizes4;
        let [one_kib, each_of_two_kib, records, own] = at.read_unaligned();
        let sizes = Sizes { one_kib, each_of_two_kib, records, pool_kib: own };
        let size = ((plan.base + plan.pool.region_size) as *const u64).read_volatile();
        if own != STOCK_MIB * 1024 || records as usize != plan.pool.stock {
            tracing::warn!(?sizes, "material pool: the title's sizes are not the known ones, left as they are");
            return;
        }
        let keep = crate::record_room::most().max(plan.pool.stock);
        let given = pool_kib(plan.room, sizes, keep, plan.pool.record, size);
        at.write_unaligned([one_kib, each_of_two_kib, records, given]);
        tracing::info!(
            slab_kb = size / KIB,
            slab_larger_by_kb = grown() as u64 / KIB,
            unused_kb = spare(sizes, given, keep, plan.pool.record, size).map(|b| b / KIB),
            "material pool: {given} KB instead of {own} KB ({SWITCH})"
        );
    }
}

type Sizes4 = [u32; 4];

/// The image for [`tell`], 0 where the list is not known.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// Places what is asked for. After [`crate::record_room`], whose room it
/// leaves free.
///
/// # Safety
/// `base` is the mapped title image, no title thread runs yet.
pub(crate) unsafe fn install(hash: &str, base: usize) {
    let room = [SWITCH, SWITCH_ALIAS].iter().find_map(|name| std::env::var_os(name).filter(|v| !v.is_empty()));
    let room = asked(room.as_deref());
    let retail = hash.eq_ignore_ascii_case(xiaohu_game::KNOWN_BUILDS[0].blake3);
    let events = xiaohu_game::hooks::hooks(hash).and_then(|h| h.heap_events);
    let (true, Some(events)) = (retail, events) else {
        if room.is_some() {
            tracing::warn!("material pool: not for this build, the title's own size is kept");
        }
        return;
    };
    BASE.store(base, Relaxed);
    let Some(room) = room else { return };
    // SAFETY: mapped code of the build above.
    let known = READS
        .iter()
        .chain(&[(SLABS, &SLABS_ENTRY[..]), (LAYOUT, &LAYOUT_ENTRY[..])])
        .all(|(at, code)| unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) == *code });
    if !known {
        tracing::warn!("material pool: unexpected code, the title's own size is kept");
        return;
    }
    let _ = PLAN.set(Plan { room, pool: events.record_pool, base });
    // The layout first: alone it only gives the pool what lies unused.
    // SAFETY: whole instructions at the start of two functions, compared
    // above, that no branch enters; no title thread runs yet.
    if let Err(e) = unsafe { xiaohu_loader::callhook::hook_entry(base + LAYOUT, &LAYOUT_ENTRY, laying) } {
        tracing::warn!("material pool: the title's own size is kept: {e:#}");
        return;
    }
    // SAFETY: as above.
    if let Err(e) =
        unsafe { xiaohu_loader::detour(base + SLABS, &SLABS_ENTRY, &[], slabs as *const () as usize, &OWN_SLABS) }
    {
        tracing::warn!("material pool: only what the title's slab leaves unused: {e}");
    }
}

/// The eighth of the pool that `used` of `all` units reach.
fn eighth(used: u64, all: u64) -> u64 {
    used * 8 / all.max(1)
}

/// The free bits among the first `bits` of `words`.
fn free(words: &[AtomicU32], bits: u32) -> u64 {
    let of = |(i, word): (usize, &AtomicU32)| {
        let left = bits.saturating_sub(i as u32 * 32);
        let valid = if left >= 32 { u32::MAX } else { (1 << left) - 1 };
        u64::from((word.load(Relaxed) & valid).count_ones())
    };
    words.iter().enumerate().map(of).sum()
}

/// Says when more of the pool is in use than ever before, in eighths. For
/// the title's update thread, once in some seconds: it goes over the list,
/// 144 KB.
pub(crate) fn tell() {
    static MOST: AtomicU64 = AtomicU64::new(0);
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    // SAFETY: globals of the image the layout has set long before the frames
    // begin, once; the list is never made anew or let go in play.
    let (list, bits) = unsafe {
        let at = ((base + FREE_BITS) as *const usize).read_volatile();
        let words = ((base + FREE_WORDS) as *const u32).read_volatile();
        let bits = ((base + BITS) as *const u32).read_volatile();
        if at == 0 || bits == 0 || words != bits.div_ceil(32) || bits > (256 * MIB / UNIT) as u32 {
            return;
        }
        (std::slice::from_raw_parts(at as *const AtomicU32, words as usize), bits)
    };
    let all = u64::from(bits);
    let used = all - free(list, bits);
    let most = MOST.fetch_max(used, Relaxed);
    if eighth(used, all) > eighth(most, all) {
        let mib = |units: u64| (units * UNIT) as f64 / MIB as f64;
        tracing::info!("material pool: {:.1} of {:.0} MiB in use, the most so far", mib(used), mib(all));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECORD: usize = 48;
    const SLAB: u64 = 49_283_072;
    /// 18 MiB before the pool, 36 with it.
    const OWN: Sizes = Sizes { one_kib: 4096, each_of_two_kib: 7168, records: 20_000, pool_kib: 18 * 1024 };

    fn pool() -> RecordPool {
        xiaohu_game::hooks::hooks(xiaohu_game::KNOWN_BUILDS[0].blake3).unwrap().heap_events.unwrap().record_pool
    }

    #[test]
    fn the_switch_takes_a_size_fit_or_a_word() {
        let read = |v: &str| asked(Some(OsStr::new(v)));
        assert_eq!(asked(None), None);
        for off in ["", " ", "0", "off", "no", "FALSE", "18", "5", "64MiB", "-3"] {
            assert_eq!(read(off), None, "{off:?}");
        }
        for all in ["on", "1", "yes", "64", "\"64\"", " 64 ", "4096"] {
            assert_eq!(read(all), Some(Room::Mib(64)), "{all:?}");
        }
        assert_eq!(read("24"), Some(Room::Mib(24)));
        assert_eq!(read("Fit"), Some(Room::Fit));
    }

    #[test]
    fn a_larger_slab_holds_the_pool_and_the_grown_records() {
        assert_eq!(pool().seen, &[SLAB as usize]);
        for mib in STOCK_MIB + 1..=MOST_MIB {
            // The tightest slab the title's own check lets pass.
            let least = u64::from(4096 + 2 * 7168 + 18 * 1024u32) * KIB + 40_000 * 48;
            let size = (least + 175).next_multiple_of(PAGE) + more(Room::Mib(mib));
            let given = pool_kib(Room::Mib(mib), OWN, 40_000, RECORD, size);
            assert_eq!(given, mib * 1024);
            assert!(spare(OWN, given, 40_000, RECORD, size).is_some());
        }
        assert_eq!(more(Room::Mib(64)), 46 * MIB + PAGE);
        assert_eq!(more(Room::Mib(64)) % PAGE, 0);
    }

    #[test]
    fn in_the_titles_slab_the_pool_takes_only_what_is_unused() {
        assert_eq!(more(Room::Fit), 0);
        let given = pool_kib(Room::Fit, OWN, 40_000, RECORD, SLAB);
        assert!(given > OWN.pool_kib && given < MOST_MIB * 1024);
        assert!(spare(OWN, given, 40_000, RECORD, SLAB).unwrap() < KIB);
        // Also where a larger slab was asked for and refused.
        assert_eq!(pool_kib(Room::Mib(64), OWN, 40_000, RECORD, SLAB), given);
        assert_eq!(pool_kib(Room::Mib(20), OWN, 40_000, RECORD, SLAB), 20 * 1024);
    }

    #[test]
    fn no_slab_is_overrun_and_no_pool_made_smaller() {
        let own = u64::from(36 * 1024u32) * KIB;
        for extra in (0..60 * MIB).step_by(777_777) {
            let size = own + extra;
            let given = pool_kib(Room::Mib(64), OWN, 40_000, RECORD, size);
            assert!((OWN.pool_kib..=64 * 1024).contains(&given));
            assert!(given == OWN.pool_kib || spare(OWN, given, 40_000, RECORD, size).is_some());
        }
        let huge = Sizes { one_kib: u32::MAX, each_of_two_kib: u32::MAX, ..OWN };
        assert_eq!(pool_kib(Room::Fit, huge, 40_000, RECORD, SLAB), OWN.pool_kib);
    }

    /// The registers of the title's call and its sizes: only the pool's word
    /// changes.
    #[test]
    fn the_layout_is_given_the_larger_pool() {
        let slab = SLAB + more(Room::Mib(64));
        let pool = RecordPool { region_size: 0, ..pool() };
        let _ = PLAN.set(Plan { room: Room::Mib(64), pool, base: (&raw const slab) as usize });
        let run = |sizes: &mut [u32; 8]| {
            let mut regs =
                Regs { r11: 1, r10: 2, r9: 3, r8: 4, rdx: 5, rcx: sizes.as_mut_ptr() as u64, rax: 6, flags: 7, ret: 8 };
            // SAFETY: registers and sizes of the test's own.
            unsafe { laying(&mut regs) };
        };
        let mut sizes = [1, 2, 3, 4, 4096, 7168, 20_000, 18 * 1024];
        run(&mut sizes);
        assert_eq!(sizes, [1, 2, 3, 4, 4096, 7168, 20_000, 64 * 1024]);
        // Not the sizes this was made for: left alone.
        let mut other = [1, 2, 3, 4, 4096, 7168, 20_000, 19 * 1024];
        run(&mut other);
        assert_eq!(other[7], 19 * 1024);
    }

    #[test]
    fn the_checked_code_names_the_globals_meant() {
        let aimed = |(at, code): (usize, &[u8]), field: usize| {
            let away = i32::from_le_bytes(code[field..field + 4].try_into().unwrap());
            (at + field + 4).wrapping_add_signed(away as isize)
        };
        assert_eq!(aimed(READS[3], 3), pool().region_size);
        assert_eq!(aimed(READS[4], 4), SLAB_ASKED);
        let [op, rel @ ..] = pool().laid_out.bytes;
        assert_eq!(op, 0xE8);
        assert_eq!((pool().laid_out.rva + 5).wrapping_add_signed(i32::from_le_bytes(rel) as isize), LAYOUT);
    }

    #[test]
    fn the_free_places_are_counted_to_the_last_bit() {
        let words = [u32::MAX, 0b1011, u32::MAX].map(AtomicU32::new);
        assert_eq!(free(&words, 96), 32 + 3 + 32);
        assert_eq!(free(&words, 69), 32 + 3 + 5);
        assert_eq!(free(&words, 32), 32);
        assert_eq!((eighth(0, 800), eighth(99, 800), eighth(100, 800), eighth(800, 800)), (0, 0, 1, 8));
    }
}
