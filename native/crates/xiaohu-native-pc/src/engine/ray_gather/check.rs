//! The check (`XIAOHU_NATIVE_PC_RAY_GATHER=2`): our look at the whole scene, then the engine's own walk, and every call that makes is held against what the look
//! says it will be, with all its arguments. After EngineHook's measuring build (see [`super`]).
//!
//! The engine does what it always does: what stands in its calls looks at the arguments and goes on to the engine's function with the same. So the picture is
//! the engine's, and a frame takes longer by the look. What other threads change of a thing between the look and the walk is a difference too; our walk looks
//! at such entries again at their turn, the check cannot. So a few in a million are right, and a kind of thing that always differs is not.
use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};

use xiaohu_native_ray_gather::compare::{ARMS, Check, Difference, SeenCall, SeenGeometry, SeenInstance, SeenNear, Tally};
use xiaohu_native_ray_gather::mem::{Memory, Process};
use xiaohu_native_ray_gather::pieces::Geometry;
use xiaohu_native_ray_gather::title::Title;
use xiaohu_native_ray_gather::walk::{Looks, look_all};

use super::asked::Asked;
use super::hand::{EightFn, GeometryFn, InstanceFn, TaggedFn, TailFn};
use super::walk::BLOCK;
use super::{Of, engines, place};
use crate::engine::parts::RAY_GATHER;

/// Since the start: walks, things in them, calls that were as our look said, and those that were not, by what differs, with the first of each.
#[derive(Default)]
struct Sums {
    walks: u64,
    things: u64,
    same: u64,
    different: u64,
    kinds: Vec<(Difference, u64)>,
    said: u64,
}

impl Sums {
    fn add(&mut self, things: usize, t: &Tally) {
        self.walks += 1;
        self.things += things as u64;
        self.same += same(t);
        self.different += u64::from(t.total_different);
        for d in &t.first {
            match self.kinds.iter_mut().find(|(first, _)| (first.what, first.kind) == (d.what, d.kind)) {
                Some((_, n)) => *n += 1,
                None => self.kinds.push((*d, 1)),
            }
        }
    }
}

static SUMS: Mutex<Option<Sums>> = Mutex::new(None);

/// All calls of a walk that were as expected.
fn same(t: &Tally) -> u64 {
    let ones = [t.same_geometry, t.same_instance, t.same_spot, t.same_strand, t.same_scene, t.same_part, t.same_tail, t.tagged[1]];
    ones.iter().chain(&t.same_body).chain(&t.same_near).chain(&t.same_given).map(|n| u64::from(*n)).sum()
}

fn text(sums: &mut Sums) -> String {
    let Sums { walks, things, same, different, said, .. } = *sums;
    let mut out = format!(
        "what rays can hit, our look beside the engine's walk: {walks} walks of {things} things since the start; {same} calls as it said, {different} differences ({} since the last line)",
        different - said
    );
    sums.said = different;
    sums.kinds.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (d, n) in sums.kinds.iter().take(12) {
        let _ = write!(out, "; {} of kind {:#x} {n} times, first {:#x} for the engine's {:#x}", d.what, d.kind, d.ours, d.theirs);
    }
    out
}

/// For the log.
pub(super) fn line() -> Option<String> {
    SUMS.lock().unwrap_or_else(PoisonError::into_inner).as_mut().map(text)
}

thread_local! {
    static LOOKS: RefCell<Looks> = RefCell::new(Looks::default());
    /// The check of the walk the engine is in on this thread; nought: none.
    static CHECK: Cell<usize> = const { Cell::new(0) };
}

/// In place of the engine's walk of a scene.
pub(super) extern "system" fn walks(scene: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the function this stands in for, with its arguments.
    let walk = || (unsafe { engines::<extern "system" fn(usize, usize, usize, usize) -> usize>(place::WALK) })(scene, b, c, d);
    if !RAY_GATHER.works() {
        return walk();
    }
    // SAFETY: the look reads what the engine's walk is about to read, on the thread that is about to run it.
    let m = unsafe { Process::new() };
    LOOKS.with_borrow_mut(|looks| {
        let world = place::world(&m, f32::INFINITY);
        look_all(&m, &Asked, &world, scene as u64, BLOCK, looks, |_, _, _| {});
        let mut check = Check::new(looks, scene as u64, &world);
        CHECK.set(&raw mut check as usize);
        let answer = walk();
        CHECK.set(0);
        let tally = check.finish(&m);
        SUMS.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default().add(looks.entities.len(), &tally);
        answer
    })
}

/// The check of the walk this thread is in, if it is in one.
fn with(f: impl FnOnce(&mut Check<'_>, &Process)) {
    let at = CHECK.get();
    if at != 0 {
        // SAFETY: the check on `walks`' frame, which is below this call on this very stack; the engine's walk does not begin another inside itself, and nobody
        // holds the check while the engine's functions run.
        let check = unsafe { &mut *(at as *mut Check<'_>) };
        // SAFETY: as in `walks`.
        f(check, &unsafe { Process::new() });
    }
}

/// What is put in the place of a call of the engine's walk.
pub(super) fn stand_in(of: Of) -> usize {
    match of {
        Of::Geometry => geometry as *const () as usize,
        Of::Instance => instance as *const () as usize,
        Of::Spot => spot as *const () as usize,
        Of::Strand => strand as *const () as usize,
        Of::Within => within as *const () as usize,
        Of::Apart => apart as *const () as usize,
        Of::Scene => scene_instance as *const () as usize,
        Of::Given(which) => GIVEN[which] as *const () as usize,
        Of::Part => part as *const () as usize,
        Of::NearThing => near_thing as *const () as usize,
        Of::NearStrand => near_strand as *const () as usize,
        Of::Tail => tail as *const () as usize,
        Of::Tagged => tagged as *const () as usize,
    }
}

#[rustfmt::skip]
#[allow(clippy::too_many_arguments)]
extern "system" fn geometry(
    scene: usize, entity: usize, piece: usize, level: usize, a5: usize, v528: usize, v530: usize, flags: usize, a9: usize, which: usize, v318: usize,
    v5a8: usize, a13: usize, a14: usize, a15: usize, attached: usize, counted: usize, a18: usize, bit56: usize, a20: usize, a21: usize,
) -> usize {
    with(|check, m| {
        let args = Geometry {
            level: level as u32,
            v528: v528 as u64,
            v530: v530 as u64,
            flags: flags as u32,
            a9: a9 as u32,
            which: which as u32,
            v318: v318 as u32,
            v5a8: v5a8 as u32,
            attached: attached as u64,
            counted: counted as u32,
            a18: a18 as u8,
            bit56: bit56 as u8,
            a20: a20 as u8,
            a21: a21 as u32,
        };
        check.geometry(m, &SeenGeometry { entity: entity as u64, piece: piece as u64, args });
    });
    // SAFETY: the function the call was to, with its arguments.
    let answer = (unsafe { engines::<GeometryFn>(place::GEOMETRY) })(
        scene, entity, piece, level, a5, v528, v530, flags, a9, which, v318, v5a8, a13, a14, a15, attached, counted, a18, bit56, a20, a21,
    );
    with(|check, m| check.geometry_answer(m, answer as u64));
    answer
}

/// The calls that add an instance: each looks at the arguments in its own way.
macro_rules! instances {
    ($($name:ident = |$check:ident, $m:ident, $seen:ident| $look:expr;)*) => {$(
        #[rustfmt::skip]
        #[allow(clippy::too_many_arguments)]
        extern "system" fn $name(
            scene: usize, record: usize, geometry: usize, rows: usize, a5: usize, a6: usize, mask: usize, a8: usize, a9: usize, a10: usize, a11: usize,
            a12: usize, a13: usize,
        ) -> usize {
            with(|$check, $m| {
                let at = rows as u64;
                let $seen = &SeenInstance {
                    record: record as u64,
                    geometry: geometry as u64,
                    rows: [$m.bytes(at), $m.bytes(at + 0x10), $m.bytes(at + 0x20), $m.bytes(at + 0x30)],
                    a6: a6 as u8,
                    mask: mask as u8,
                    a8: a8 as u32,
                    a9: a9 as u64,
                    a10: a10 as u8,
                    a11: a11 as u8,
                    a12: a12 as u8,
                    a13: a13 as u8,
                };
                $look;
            });
            // SAFETY: the function the call was to, with its arguments.
            (unsafe { engines::<InstanceFn>(place::INSTANCE) })(scene, record, geometry, rows, a5, a6, mask, a8, a9, a10, a11, a12, a13)
        }
    )*};
}

instances! {
    instance = |check, m, seen| check.instance(m, seen);
    spot = |check, m, seen| check.spot(m, seen);
    strand = |check, m, seen| check.strand(m, seen);
    within = |check, m, seen| check.body(m, &Asked, true, Asked.strand_room(), seen);
    apart = |check, m, seen| check.body(m, &Asked, false, Asked.strand_room(), seen);
    scene_instance = |check, m, seen| check.scene_instance(m, seen);
}

fn seen_call(record: usize, [a3, a4, a5, a6, a7, a8]: [usize; 6]) -> SeenCall {
    SeenCall { record: record as u64, a3: a3 as u32, a4: a4 as u32, a5: a5 as u32, a6: a6 as u8, a7: a7 as u8, a8: a8 as u8 }
}

/// The calls of the functions that do a whole entry. (None takes more than eight arguments, and none a float.)
#[rustfmt::skip]
#[allow(clippy::too_many_arguments)]
extern "system" fn given<const WHICH: usize>(scene: usize, record: usize, a3: usize, a4: usize, a5: usize, a6: usize, a7: usize, a8: usize) -> usize {
    with(|check, m| check.given(m, ARMS[WHICH].0, &seen_call(record, [a3, a4, a5, a6, a7, a8])));
    // SAFETY: the function the call was to, with its arguments.
    (unsafe { engines::<EightFn>(place::GIVEN[WHICH]) })(scene, record, a3, a4, a5, a6, a7, a8)
}

const GIVEN: [EightFn; ARMS.len()] = [given::<0>, given::<1>, given::<2>, given::<3>, given::<4>, given::<5>, given::<6>];

#[rustfmt::skip]
#[allow(clippy::too_many_arguments)]
extern "system" fn part(scene: usize, record: usize, a3: usize, a4: usize, a5: usize, a6: usize, a7: usize, a8: usize) -> usize {
    with(|check, m| check.part(m, &seen_call(record, [a3, a4, a5, a6, a7, a8])));
    // SAFETY: the function the call was to (the one for simple models), with its arguments.
    (unsafe { engines::<EightFn>(place::GIVEN[4]) })(scene, record, a3, a4, a5, a6, a7, a8)
}

macro_rules! near {
    ($($name:ident;)*) => {$(
        #[rustfmt::skip]
        #[allow(clippy::too_many_arguments)]
        extern "system" fn $name(scene: usize, record: usize, a3: usize, a4: usize, a5: usize, a6: usize, a7: usize, a8: usize) -> usize {
            with(|check, m| {
                let out = (a7 != 0).then(|| m.u32(a7 as u64));
                let seen = SeenNear { record: record as u64, a3: a3 as u32, a4: a4 as u32, a5: a5 as u16, a6: a6 as u32, out, a8: a8 as u8 };
                near!(@$name check, m, seen);
            });
            // SAFETY: the function the call was to, with its arguments.
            let answer = (unsafe { engines::<EightFn>(place::NEAR) })(scene, record, a3, a4, a5, a6, a7, a8);
            with(|check, m| check.near_answer(m, answer as u8 != 0));
            answer
        }
    )*};
    (@near_thing $check:ident, $m:ident, $seen:ident) => { $check.near_entity($m, &$seen) };
    (@near_strand $check:ident, $m:ident, $seen:ident) => { $check.near_strand($m, &$seen) };
}

near! {
    near_thing;
    near_strand;
}

extern "system" fn tail(scene: usize) -> usize {
    with(|check, m| check.tail(m));
    // SAFETY: the function the call was to, with its argument.
    (unsafe { engines::<TailFn>(place::TAIL) })(scene)
}

extern "system" fn tagged(entity: usize, pointer: usize, count: usize) -> usize {
    with(|check, m| check.tagged(m, entity as u64, pointer as u64, count as u32));
    // SAFETY: the function the call was to, with its arguments.
    let answer = (unsafe { engines::<TaggedFn>(place::TAGGED) })(entity, pointer, count);
    with(|check, _| check.tagged_answer(answer as u8 != 0));
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_counts_all_calls_and_names_what_differs() {
        let one = Difference { what: "strand-mask", kind: 6, entity: 0x40, piece: 0, which: 2, ours: 0x60, theirs: 0x20 };
        let mut tally = Tally { same_geometry: 7, same_instance: 5, same_tail: 1, total_different: 3, first: vec![one, one, Difference { what: "given-level", ..one }], ..Tally::default() };
        (tally.same_near, tally.same_body, tally.same_given[1], tally.tagged) = ([1, 2], [3, 4], 10, [9, 1, 9]);
        let mut sums = Sums::default();
        sums.add(100, &tally);
        sums.add(50, &Tally::default());
        let said = text(&mut sums);
        assert!(said.contains("2 walks of 150 things since the start; 34 calls as it said, 3 differences (3 since the last line)"), "{said}");
        assert!(said.ends_with("; strand-mask of kind 0x6 2 times, first 0x60 for the engine's 0x20; given-level of kind 0x6 1 times, first 0x60 for the engine's 0x20"), "{said}");
        assert!(text(&mut sums).contains("(0 since the last line)"));
    }

    /// Without a walk under way a call goes by; and each has a function of its own, or the check would take one for another.
    #[test]
    fn each_call_has_its_own_stand_in() {
        with(|_, _| panic!("no walk is under way"));
        let mut all: Vec<_> = super::super::CALLS.iter().map(|(of, _)| stand_in(*of)).collect();
        all.sort_unstable();
        all.dedup();
        // (The linker may make one of two whose code is the same: that harms nobody. A release build keeps 12 of the 19.)
        assert!(all.len() > 8, "{}", all.len());
    }
}
