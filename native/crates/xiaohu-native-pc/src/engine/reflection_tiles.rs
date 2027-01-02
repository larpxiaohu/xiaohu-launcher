//! The second list of tiles for the reflections keeps buffers of its own.
//!
//! The engine makes its reflections' pictures and buffers anew whenever a quality changes, each from the object its slot holds (+0x1eea9e0). Light
//! gathered at the screen's size (the finest quality) needs only one of the two lists of tiles, and the second one's slots get the first one's
//! buffers and views (+0x1eece61). At the next lower quality the engine made the second list from what its slots held, which was the first one's: both
//! lists in one buffer, or the first one's given up under it, and reflections broke into squares until the next start. So before the engine makes
//! them, the second list gets back what it had of its own.
//!
//! The same when the renderer ends (+0x358d170): it gives back what every slot holds, and what two slots share went back twice.
//! (That one is NOTICE#28's find.)
//!
//! Ported from NOTICE#04 0.9.0 (`apps/NOTICE#02/src/hooks.rs`, `reflection_tiles`), found and made there by man4red; GPL-3.0-or-later.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::*};

use xiaohu_native_game::hooks::{Hooks, ReflectionTiles};

type Slots = [AtomicUsize; ReflectionTiles::KINDS];

/// The engine's function that makes them.
static SETUP: AtomicUsize = AtomicUsize::new(0);
/// The one that gives them back.
static DESTROY: AtomicUsize = AtomicUsize::new(0);
/// Where the slots are: of the first list and of the second, buffers and then views.
static AT: OnceLock<[(usize, usize); 2]> = OnceLock::new();
/// What the second list has of its own while its slots hold what is the first one's.
static OWN: [Slots; 2] = [const { [const { AtomicUsize::new(0) }; ReflectionTiles::KINDS] }; 2];

/// Runs `setup` with every slot of `second` that holds the object of the same slot of `first` given back what it held before that, or nothing. What
/// `setup` takes out of `second` for the first one's goes to `own`. How many were shared.
fn with_own(lists: &[(&Slots, &Slots, &Slots)], setup: impl FnOnce()) -> usize {
    let each = || lists.iter().flat_map(|&(first, second, own)| first.iter().zip(second).zip(own));
    let shares = |a: &AtomicUsize, b: &AtomicUsize| {
        let object = b.load(Relaxed);
        object != 0 && object == a.load(Relaxed)
    };
    let mut shared = 0;
    for ((a, b), own) in each() {
        if shares(a, b) {
            b.store(own.swap(0, Relaxed), Relaxed);
            shared += 1;
        }
    }
    let before: Vec<usize> = each().map(|((_, b), _)| b.load(Relaxed)).collect();
    setup();
    for (((a, b), own), before) in each().zip(before) {
        if before != 0 && shares(a, b) {
            own.store(before, Relaxed);
        }
    }
    shared
}

/// The engine's lists, and what the second one has of its own.
fn lists(at: &[(usize, usize); 2]) -> [(&'static Slots, &'static Slots, &'static Slots); 2] {
    // SAFETY: pointers of the engine's own data, `KINDS` side by side, which only the two functions below write, on the thread that is there.
    let slots = |address: usize| unsafe { &*(address as *const Slots) };
    [0, 1].map(|i| (slots(at[i].0), slots(at[i].1), &OWN[i]))
}

extern "system" fn made(reset: usize) {
    // SAFETY: the function whose place this took, with its own argument.
    let engines: extern "system" fn(usize) = unsafe { std::mem::transmute(SETUP.load(Acquire)) };
    let Some(at) = AT.get() else { return engines(reset) };
    let shared = with_own(&lists(at), || engines(reset));
    if shared != 0 {
        tracing::info!("the engine: {shared} slots of the reflections' second list of tiles got their own objects back");
    }
    super::refl_rays::sync();
}

/// The engine gives all of them back: each object once.
extern "system" fn gone() {
    // SAFETY: the function whose place this took, which takes nothing.
    let engines: extern "system" fn() = unsafe { std::mem::transmute(DESTROY.load(Acquire)) };
    let Some(at) = AT.get() else { return engines() };
    let shared = with_own(&lists(at), || engines());
    if shared != 0 {
        tracing::info!("the engine: {shared} slots of the reflections' second list of tiles gave their own objects back");
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the reflections' lists of tiles";
    let tiles = super::known(hooks.reflection_tiles.as_ref(), WHAT)?;
    AT.set(tiles.slots.map(|(first, second)| (base + first, base + second))).map_err(|_| format!("the engine: {WHAT} are changed already"))?;
    // SAFETY: by contract; the first takes one pointer, the second nothing, and neither answers.
    unsafe {
        super::before(base, &tiles.setup, made as *const () as usize, &SETUP, WHAT)?;
        // (Only for the very end: the game starts without it, too.)
        if let Err(why) = super::before(base, &tiles.destroy, gone as *const () as usize, &DESTROY, WHAT) {
            tracing::warn!("{why}; it gives them back as it always did");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots() -> Slots {
        [const { AtomicUsize::new(0) }; ReflectionTiles::KINDS]
    }

    fn values(of: &Slots) -> [usize; ReflectionTiles::KINDS] {
        of.each_ref().map(|v| v.load(Relaxed))
    }

    /// The engine's: each list from the object in its slot or a new one; at the screen's size the second slots get what the first ones have.
    fn engine(first: &Slots, second: &Slots, full: bool, next: &AtomicUsize) {
        for (a, b) in first.iter().zip(second) {
            for slot in [a, b] {
                if slot.load(Relaxed) == 0 && !(full && std::ptr::eq(slot, b)) {
                    slot.store(next.fetch_add(0x10, Relaxed), Relaxed);
                }
            }
            if full {
                b.store(a.load(Relaxed), Relaxed);
            }
        }
    }

    #[test]
    fn the_second_list_keeps_its_own_over_a_quality_that_needs_one() {
        let (first, second, own, next) = (slots(), slots(), slots(), AtomicUsize::new(0x100));
        let run = |full| with_own(&[(&first, &second, &own)], || engine(&first, &second, full, &next));
        assert_eq!(run(false), 0);
        let (a, b) = (values(&first), values(&second));
        assert!(a.iter().all(|v| !b.contains(v)));
        for _ in 0..3 {
            assert_eq!(run(true), 0);
            assert_eq!((values(&second), values(&own)), (a, b));
            // Once more at the same quality.
            assert_eq!(run(true), 3);
            assert_eq!((values(&second), values(&own)), (a, b));
            assert_eq!(run(false), 3);
            assert_eq!((values(&first), values(&second), values(&own)), (a, b, [0; 3]));
        }
        // None was made or lost on the way.
        assert_eq!(next.load(Relaxed), 0x100 + 6 * 0x10);
    }

    #[test]
    fn a_start_at_the_finest_quality_gets_a_second_list_after_it() {
        let (first, second, own, next) = (slots(), slots(), slots(), AtomicUsize::new(0x100));
        let run = |full| with_own(&[(&first, &second, &own)], || engine(&first, &second, full, &next));
        assert_eq!(run(true), 0);
        assert_eq!(run(false), 3);
        assert!(values(&first).iter().zip(values(&second)).all(|(a, b)| *a != b));
    }

    #[test]
    fn every_object_is_given_back_once() {
        let (first, second, own, next) = (slots(), slots(), slots(), AtomicUsize::new(0x100));
        let lists = [(&first, &second, &own)];
        with_own(&lists, || engine(&first, &second, false, &next));
        with_own(&lists, || engine(&first, &second, true, &next));
        assert_eq!(values(&first), values(&second), "shared");
        // The engine's: what each slot holds goes back, and the slot is empty.
        let mut back = Vec::new();
        with_own(&lists, || back.extend(first.iter().chain(&second).map(|slot| slot.swap(0, Relaxed)).filter(|object| *object != 0)));
        back.sort_unstable();
        assert_eq!(back, [0x100, 0x110, 0x120, 0x130, 0x140, 0x150]);
        assert_eq!((values(&first), values(&second), values(&own)), ([0; 3], [0; 3], [0; 3]));
    }

    #[test]
    fn the_slots_lie_apart() {
        let tiles = super::super::places().unwrap().reflection_tiles.as_ref().expect("this build's");
        let mut all = tiles.slots.map(|(a, b)| [a, b]).concat();
        all.sort_unstable();
        assert!(all.iter().all(|at| at % 8 == 0));
        assert!(all.windows(2).all(|w| w[1] - w[0] >= ReflectionTiles::KINDS * 8));
    }
}
