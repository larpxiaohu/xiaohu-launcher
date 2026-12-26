//! A guard in the title's choice of a vehicle for a script. The five natives
//! that give a script a vehicle near a place (the closest one is
//! 0xC9BAE7E4AD0BA2FC) ask one function whether a vehicle will do.
//!
//! The title makes its vehicles and peds of parts, which it gives them and
//! takes from them while they stand there, by need. The question reads through
//! three of them unlooked, and one that is not there ends the run:
//! - the vehicle's seats (0xC0000005 at +0x4AAD563, a read of 0x8);
//! - the mind of a ped in them (at +0x4BEBB60, a read of 0x650);
//! - a ped's body (at +0x4D4F66, a read of 0x8), also in a trailer.
//!
//! The title has no one mark for "finished", so [`Parts::lacks`] looks for
//! these parts, all of them before the question begins ([`will_do`]). Where
//! one is missing the answer is no: the script gets another vehicle, or none,
//! as if this one were not there yet. That is never another answer than the
//! title's: from there on it only says no before it comes to the missing part,
//! or ends at it.
//!
//! Parts that go after that look are not noticed.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const SWITCH: &str = "XIAOHU_BARE_VEHICLE_GUARD";
const SWITCH_ALIAS: &str = "VICTORY_BARE_VEHICLE_GUARD";

/// In an entity: its number, and its kind (a byte; 2 is a vehicle).
const NUMBER: usize = 0x9C;
const KIND: usize = 0x30;
const VEHICLE: u8 = 2;
/// In the seats and in a body: whose they are. Zero until the part is ready.
const OWNER: usize = 0x8;
/// In the seats: who sits there. The title has room for so many.
const OCCUPANTS: usize = 0x40;
const MOST_SEATS: u32 = 16;
/// In a mind: what it does.
const TASKS: usize = 0x650;
/// In a hitch: the first entity that hangs there, and the next one beside.
const FIRST: usize = 0x18;
const NEXT: usize = 0x20;
/// More than that hangs on no vehicle; what is beyond goes unlooked.
const MOST_HITCHED: u32 = 32;

type OfNumber = extern "system" fn(u32) -> usize;

/// The title's own ways to an entity's parts: null for one that is not there.
struct Parts {
    /// The first half of the question: `(vehicle, what counts, its train too)`.
    will_do: extern "system" fn(usize, usize, u32) -> u32,
    seats: OfNumber,
    /// How many seats their owner has.
    seat_count: extern "system" fn(usize) -> u32,
    /// `(seats + OCCUPANTS, index)`.
    occupant: extern "system" fn(usize, u32) -> usize,
    body: OfNumber,
    mind: OfNumber,
    hitch: OfNumber,
}

static PARTS: OnceLock<Parts> = OnceLock::new();
static PASSED_OVER: AtomicU32 = AtomicU32::new(0);
static GUARDS: AtomicBool = AtomicBool::new(false);

/// So many vehicles were passed over since the start, each question anew.
pub(crate) fn passed_over() -> u32 {
    // Relaxed: who asks for a vehicle and then for this is on one thread.
    PASSED_OVER.load(Ordering::Relaxed)
}

/// Whether the guard is in place.
pub(crate) fn guards() -> bool {
    // Relaxed: set before the title runs.
    GUARDS.load(Ordering::Relaxed)
}

/// # Safety
/// `at` is readable, with room for a `T`.
unsafe fn read<T: Copy>(at: usize) -> T {
    // SAFETY: the caller's promise.
    unsafe { (at as *const T).read_unaligned() }
}

impl Parts {
    /// The part the title would read through in vain when it is asked about
    /// `vehicle`; none: the question can be put.
    ///
    /// # Safety
    /// `vehicle` is a vehicle of the title, on a thread that may ask about it.
    unsafe fn lacks(&self, vehicle: usize) -> Option<&'static str> {
        // SAFETY: the caller's promise.
        unsafe {
            let number = read(vehicle + NUMBER);
            let seats = (self.seats)(number);
            if seats == 0 || read::<usize>(seats + OWNER) == 0 {
                return Some("no seats");
            }
            self.crew_lacks(seats, true)
                .or_else(|| self.hitched_lack(number, &mut 0))
        }
    }

    /// The peds in the seats. The title looks at the minds of those in the
    /// vehicle asked about only, at the bodies also in what hangs on it.
    ///
    /// # Safety
    /// As [`Self::lacks`]; `seats` are a vehicle's, with their owner.
    unsafe fn crew_lacks(&self, seats: usize, minds: bool) -> Option<&'static str> {
        // SAFETY: the caller's promise; a part that is there can be read.
        unsafe {
            let count = (self.seat_count)(read(seats + OWNER)).min(MOST_SEATS);
            for i in 0..count {
                let ped = (self.occupant)(seats + OCCUPANTS, i);
                if ped == 0 {
                    continue;
                }
                let number = read(ped + NUMBER);
                let body = (self.body)(number);
                if body == 0 || read::<usize>(body + OWNER) == 0 {
                    return Some("somebody without a body in it");
                }
                if minds {
                    let mind = (self.mind)(number);
                    if mind == 0 || read::<usize>(mind + TASKS) == 0 {
                        return Some("somebody without a mind in it");
                    }
                }
            }
            None
        }
    }

    /// The vehicles that hang on the entity of that number, and on those. One
    /// without seats is nothing to the title there.
    ///
    /// # Safety
    /// As [`Self::lacks`].
    unsafe fn hitched_lack(&self, number: u32, seen: &mut u32) -> Option<&'static str> {
        // SAFETY: the caller's promise; the list is the title's own.
        unsafe {
            let hitch = (self.hitch)(number);
            let mut hung = if hitch == 0 { 0 } else { read(hitch + FIRST) };
            while hung != 0 && *seen < MOST_HITCHED {
                *seen += 1;
                let number = read(hung + NUMBER);
                if read::<u8>(hung + KIND) == VEHICLE {
                    let seats = (self.seats)(number);
                    let lack = if seats == 0 {
                        None
                    } else if read::<usize>(seats + OWNER) == 0 {
                        Some("no seats")
                    } else {
                        self.crew_lacks(seats, false)
                    };
                    if let Some(lack) = lack.or_else(|| self.hitched_lack(number, seen)) {
                        return Some(lack);
                    }
                }
                let beside = (self.hitch)(number);
                hung = if beside == 0 { 0 } else { read(beside + NEXT) };
            }
            None
        }
    }
}

/// In place of the title's first half of the question: no for a vehicle that
/// is not finished, which ends the question with that; else the title's own.
extern "system" fn will_do(vehicle: usize, counts: usize, train: u32) -> u32 {
    let Some(parts) = PARTS.get() else {
        return 0;
    };
    // SAFETY: the vehicle the title asks about here, on its thread.
    if let Some(lack) = unsafe { parts.lacks(vehicle) } {
        // Relaxed: a count.
        if PASSED_OVER.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::warn!(
                "bare vehicle: a script asked for a vehicle near a place while one there was not finished ({lack}); it was passed over, as each further one will be (said once; {SWITCH})"
            );
        }
        return 0;
    }
    (parts.will_do)(vehicle, counts, train)
}

/// Places the guard in the image at `base`.
///
/// # Safety
/// The image is mapped at `base`, stays so, and no title thread runs yet.
pub(crate) unsafe fn install(hash: &str, base: usize) {
    const WITHOUT: &str = "a script that looks for a vehicle may end the title";
    if xiaohu_core::switch::asked_either(SWITCH, SWITCH_ALIAS) == Some(false) {
        tracing::info!("bare vehicle: the title's choice of a vehicle stays as it is ({SWITCH})");
        return;
    }
    let Some(site) = xiaohu_game::hooks::hooks(hash).and_then(|h| h.vehicle_question) else {
        tracing::debug!("bare vehicle: no such place known in this build: {WITHOUT}");
        return;
    };
    for (rva, code) in site.all_code() {
        // SAFETY: by contract, code of the image.
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != code {
            tracing::warn!(
                "bare vehicle: the code at title+{rva:#x} is not the code the table names: {WITHOUT}"
            );
            return;
        }
    }
    let of_number = |rva: usize| {
        // SAFETY: a function of the title with these arguments, compared above.
        unsafe { std::mem::transmute::<usize, OfNumber>(base + rva) }
    };
    // SAFETY: as above.
    let parts = unsafe {
        Parts {
            will_do: std::mem::transmute::<usize, extern "system" fn(usize, usize, u32) -> u32>(
                base + site.will_do.rva,
            ),
            seats: of_number(site.seats.rva),
            seat_count: std::mem::transmute::<usize, extern "system" fn(usize) -> u32>(
                base + site.seat_count.rva,
            ),
            occupant: std::mem::transmute::<usize, extern "system" fn(usize, u32) -> usize>(
                base + site.occupant.rva,
            ),
            body: of_number(site.body.rva),
            mind: of_number(site.mind.rva),
            hitch: of_number(site.hitch.rva),
        }
    };
    let at = site.rva + site.call_at;
    let call = site.call().try_into().expect("five bytes");
    // Before the title's call goes to `will_do`, which needs them.
    if PARTS.set(parts).is_err() {
        return;
    }
    // SAFETY: a direct call, compared above; `will_do` has its destination's
    // arguments and answer.
    match unsafe { xiaohu_loader::call_site(base + at, call, will_do as *const () as usize) } {
        Ok(()) => {
            GUARDS.store(true, Ordering::Relaxed);
            tracing::debug!("hook: vehicles that are not finished are passed over at title+{at:#x}")
        }
        Err(e) => tracing::warn!("bare vehicle: title+{at:#x} not guarded: {e}: {WITHOUT}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    /// The call names the title's first half of the question, a `false` from
    /// it goes to the question's end, and what the title reads unlooked stands
    /// behind it.
    #[test]
    fn the_table_is_what_the_titles_code_says() {
        let s = xiaohu_game::hooks::hooks(xiaohu_game::KNOWN_BUILDS[0].blake3)
            .unwrap()
            .vehicle_question
            .unwrap();
        let to = |end: usize| {
            let by = i32::from_le_bytes(s.code[end - 4..end].try_into().unwrap());
            (s.rva + end).wrapping_add_signed(by as isize)
        };
        assert_eq!((s.call()[0], s.rva + s.call_at), (0xE8, 0x4AA_D4FA));
        assert_eq!(to(s.call_at + 5), s.will_do.rva);
        // mov ebp, 0: the answer; test al, al; je: to where EBP is given back.
        assert_eq!(s.code[32..39], [0xBD, 0, 0, 0, 0, 0x84, 0xC0]);
        assert_eq!(s.code[39..41], [0x0F, 0x84]);
        assert_eq!(to(s.code.len()), 0x4AA_D5EB);
        assert!(s.rva + s.code.len() < 0x4AA_D563);
        // The slots of the parts, and the room for occupants.
        let last = |c: &[u8]| c[c.len() - 1];
        assert_eq!((last(s.seats.code), last(s.hitch.code)), (0x77, 0x39));
        assert_eq!((s.body.code[36], s.mind.code[36]), (0x12, 0x46));
        assert_eq!(u32::from(s.occupant.code[2]) + 1, MOST_SEATS);
        assert_eq!(usize::from(s.occupant.code[10]), 0x44);
        assert_eq!(s.all_code().len(), 8);
    }

    thread_local! {
        /// The parts there are, by what they are and whose number.
        static THERE: RefCell<HashMap<(&'static str, u32), usize>> = RefCell::default();
        static ASKED: Cell<u32> = const { Cell::new(0) };
    }

    fn part(what: &'static str, number: u32) -> usize {
        THERE.with_borrow(|t| t.get(&(what, number)).copied().unwrap_or(0))
    }
    extern "system" fn seats(number: u32) -> usize {
        part("seats", number)
    }
    extern "system" fn body(number: u32) -> usize {
        part("body", number)
    }
    extern "system" fn mind(number: u32) -> usize {
        part("mind", number)
    }
    extern "system" fn hitch(number: u32) -> usize {
        part("hitch", number)
    }
    extern "system" fn four(owner: usize) -> u32 {
        assert_ne!(owner, 0, "the title reads through it");
        4
    }
    /// The test's seats hold the peds' addresses themselves.
    extern "system" fn occupant(at: usize, index: u32) -> usize {
        // SAFETY: the test's own block.
        unsafe { read(at + 8 * index as usize) }
    }
    extern "system" fn yes(_: usize, counts: usize, train: u32) -> u32 {
        assert_eq!((counts, train), (77, 1), "handed on as they came");
        ASKED.set(ASKED.get() + 1);
        1
    }

    const PARTS_HERE: Parts = Parts {
        will_do: yes,
        seats,
        seat_count: four,
        occupant,
        body,
        mind,
        hitch,
    };

    fn block() -> usize {
        Box::leak(Box::new([0u64; 0x100])).as_mut_ptr() as usize
    }
    fn put<T>(at: usize, value: T) {
        // SAFETY: inside a block of the test.
        unsafe { (at as *mut T).write_unaligned(value) }
    }
    fn entity(number: u32, kind: u8) -> usize {
        let e = block();
        put(e + NUMBER, number);
        put(e + KIND, kind);
        e
    }
    fn give(what: &'static str, number: u32, owner: usize) -> usize {
        let p = block();
        put(p + OWNER, owner);
        THERE.with_borrow_mut(|t| t.insert((what, number), p));
        p
    }
    fn take(what: &'static str, number: u32) -> usize {
        THERE.with_borrow_mut(|t| t.remove(&(what, number)).unwrap())
    }
    fn give_back(what: &'static str, number: u32, at: usize) {
        THERE.with_borrow_mut(|t| t.insert((what, number), at));
    }
    /// A ped with all it needs in that seat.
    fn sits(seats: usize, index: usize, number: u32) {
        let ped = entity(number, 3);
        give("body", number, ped);
        put(give("mind", number, ped) + TASKS, 1usize);
        put(seats + OCCUPANTS + 8 * index, ped);
    }

    /// A car (1) with a driver (10) and one behind (12), and a trailer (2)
    /// with somebody in it (20), beside it a thing that is no vehicle (3), and
    /// on the trailer another one (4) without seats.
    fn car_and_trailer() -> usize {
        let car = entity(1, VEHICLE);
        let inside = give("seats", 1, car);
        sits(inside, 0, 10);
        sits(inside, 2, 12);
        let (thing, trailer, last) = (entity(3, 5), entity(2, VEHICLE), entity(4, VEHICLE));
        sits(give("seats", 2, trailer), 1, 20);
        put(give("hitch", 1, car) + FIRST, thing);
        put(give("hitch", 3, thing) + NEXT, trailer);
        put(give("hitch", 2, trailer) + FIRST, last);
        car
    }

    #[test]
    fn a_vehicle_with_all_its_parts_is_asked_about() {
        let car = car_and_trailer();
        // SAFETY: the test's vehicle.
        let lacks = || unsafe { PARTS_HERE.lacks(car) };
        assert_eq!(lacks(), None);
        // The title does not look at the mind of who sits in a trailer.
        take("mind", 20);
        assert_eq!(lacks(), None);
        // An empty one, with nothing on it.
        let empty = entity(5, VEHICLE);
        give("seats", 5, empty);
        // SAFETY: as above.
        assert_eq!(unsafe { PARTS_HERE.lacks(empty) }, None);
    }

    #[test]
    fn each_part_the_title_reads_unlooked_is_missed() {
        let car = car_and_trailer();
        // SAFETY: the test's vehicle.
        let lacks = || unsafe { PARTS_HERE.lacks(car) };
        for (what, number, says) in [
            ("seats", 1, "no seats"),
            ("body", 10, "without a body"),
            ("body", 12, "without a body"),
            ("body", 20, "without a body"),
            ("mind", 10, "without a mind"),
            ("mind", 12, "without a mind"),
        ] {
            let at = take(what, number);
            assert!(lacks().unwrap().contains(says), "{what} {number}");
            give_back(what, number, at);
            // There, but not ready yet.
            let ready = at + if what == "mind" { TASKS } else { OWNER };
            // SAFETY: the test's part.
            let was: usize = unsafe { read(ready) };
            put(ready, 0usize);
            assert!(
                lacks().unwrap().contains(says),
                "{what} {number}, not ready"
            );
            put(ready, was);
            assert_eq!(lacks(), None);
        }
    }

    #[test]
    fn a_list_that_goes_in_a_ring_comes_to_an_end() {
        let car = car_and_trailer();
        let trailer = entity(2, VEHICLE);
        put(part("hitch", 2) + NEXT, trailer);
        // SAFETY: the test's vehicle.
        assert_eq!(unsafe { PARTS_HERE.lacks(car) }, None);
    }

    /// Only for a finished vehicle does the title get its question.
    #[test]
    fn an_unfinished_vehicle_will_not_do() {
        assert!(PARTS.set(PARTS_HERE).is_ok());
        let car = car_and_trailer();
        assert_eq!((will_do(car, 77, 1), ASKED.get(), passed_over()), (1, 1, 0));
        let at = take("mind", 12);
        assert_eq!((will_do(car, 77, 1), ASKED.get(), passed_over()), (0, 1, 1));
        give_back("mind", 12, at);
        assert_eq!((will_do(car, 77, 1), ASKED.get(), passed_over()), (1, 2, 1));
    }
}
