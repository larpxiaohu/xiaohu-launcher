//! What a PC with few cores does otherwise.
//!
//! How many threads fight for a processor goes by its cores, not by how many processors Windows counts: two threads on one core share what works in it.
//! Whoever has something to do otherwise there asks [`on`] with the name of its switch. On a PC with more than twelve fast processors it is never on, whatever a
//! switch says: nothing here changes anything for eight cores with two threads each.
//!
//! `XIAOHU_NATIVE_FEW_CORES=1`: all of it on such a PC; `0`: none. A part's own switch goes before that.
//!
//! `XIAOHU_NATIVE_FEW_CORES_SET=1` ([`set`]): what changes nothing that is seen or heard and spares the processor work, together, to be measured as one
//! and to come on by itself as one. Off until runs with twelve and with eight processors have shown it.
//!
//! What has been measured on twelve processors or fewer comes on by itself where the counted processors ([`counted`]) are twelve or fewer and this process
//! does not run under Wine ([`twelve_or_fewer`], [`on_twelve_or_fewer`]): `=0` turns each off there, `=1` turns it on anywhere
//! (but for `XIAOHU_NATIVE_PC_JOB_SLEEP_SMALL`, whose `=1` counts with twelve processors or fewer alone, under Wine too).
//! With `XIAOHU_NATIVE_FEW_BY_FAST=1` (off by itself) [`counted`] uses [`processors::fast`] where the processor has two kinds of core (`fast < usable`),
//! and stays [`processors::usable`] where all cores are of one kind.
use std::ffi::{c_char, c_void};
use std::sync::OnceLock;

use super::processors;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleA(name: *const c_char) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *const c_void;
}

/// So many usable processors or fewer: what helps a full processor comes on by itself, unless on Wine.
pub const TWELVE: usize = 12;

/// Whether this process runs under Wine (`ntdll.dll` exports `wine_get_version`).
pub fn on_wine() -> bool {
    static WINE: OnceLock<bool> = OnceLock::new();
    *WINE.get_or_init(|| {
        // SAFETY: plain lookups in ntdll, always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr());
            !ntdll.is_null() && !GetProcAddress(ntdll, c"wine_get_version".as_ptr()).is_null()
        }
    })
}

/// Whether `processors` (as [`counted`] gives them) are twelve or fewer, and not on Wine.
pub const fn is_twelve_or_fewer(processors: usize, wine: bool) -> bool {
    processors <= TWELVE && !wine
}

/// Whether `XIAOHU_NATIVE_FEW_BY_FAST=1` is set (off by itself): on a processor with two kinds of core (`fast < usable`) the "few" rules go by
/// [`processors::fast`] instead of [`processors::usable`]. On a processor with one kind of core (`fast == usable`) nothing changes.
pub fn by_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = super::switch::on(BY_FAST);
        if on {
            let (usable, fast, cores) = (processors::usable(), processors::fast(), processors::fast_cores());
            if fast < usable {
                tracing::info!("processors: {usable} usable, {fast} fast on {cores} cores: few-core rules go by {fast} fast ({BY_FAST}=1)");
            } else {
                tracing::info!("processors: {usable} usable (all of one kind): {BY_FAST}=1 changes nothing");
            }
        }
        on
    })
}

/// How many processors the "few" rules count: `fast` when `by_fast` is on and the processor has two kinds of core (`fast < usable`), else `usable`.
pub const fn counted_with(usable: usize, fast: usize, by_fast: bool) -> usize {
    if by_fast && fast < usable { fast } else { usable }
}

/// How many processors the "few" rules count for this process: the one place that decides between [`processors::usable`] and [`processors::fast`].
pub fn counted() -> usize {
    counted_with(processors::usable(), processors::fast(), by_fast())
}

/// Whether the counted processors ([`counted`]) are twelve or fewer and this process does not run under Wine.
pub fn twelve_or_fewer() -> bool {
    is_twelve_or_fewer(counted(), on_wine())
}

/// Whether a switch that comes on by itself on twelve counted processors or fewer (not on Wine) is on: an explicit word of its own goes first
/// (`=0` turns it off there; `=1` turns it on anywhere).
pub fn on_twelve_or_fewer(switch: &str) -> bool {
    on_twelve_with(said(switch), counted(), on_wine())
}

pub const fn on_twelve_with(own: Option<bool>, processors: usize, wine: bool) -> bool {
    match own {
        Some(on) => on,
        None => is_twelve_or_fewer(processors, wine),
    }
}

const BY_FAST: &str = "XIAOHU_NATIVE_FEW_BY_FAST";
const ALL: &str = "XIAOHU_NATIVE_FEW_CORES";
const SET: &str = "XIAOHU_NATIVE_FEW_CORES_SET";
const SIX: &str = "XIAOHU_NATIVE_SIX_AS_FOUR";
const EIGHT: &str = "XIAOHU_NATIVE_EIGHT_AS_FOUR";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Four fast cores or fewer.
    Four,
    /// More, but no more than twelve fast processors: six cores with two threads each, eight with one.
    Six,
    Many,
}

/// This PC's, or that of what the process was held to when somebody first asked.
pub fn class() -> Class {
    static CLASS: OnceLock<Class> = OnceLock::new();
    *CLASS.get_or_init(|| {
        let (usable, fast, cores) = (processors::usable(), processors::fast(), processors::fast_cores());
        let class = of(fast, cores);
        let is = match class {
            Class::Four => "four cores or fewer",
            Class::Six => "six",
            Class::Many => "many",
        };
        tracing::info!("processors: {usable} for this process, {fast} of the fast kind on {cores} cores: a PC with {is} ({ALL})");
        class
    })
}

fn of(fast: usize, cores: usize) -> Class {
    match (fast, cores) {
        (13.., _) => Class::Many,
        (_, ..=4) => Class::Four,
        _ => Class::Six,
    }
}

/// Whether so many processors are so few that the engine's own threads leave none for the rest: four, whatever cores they are on. ([`Class::Four`] is
/// another thing: four cores with two threads each are in it, and one with slow cores beside four fast ones.)
pub const fn is_four_threads(usable: usize) -> bool {
    usable <= 4
}

/// The same of what this process may use, and with `XIAOHU_NATIVE_SIX_AS_FOUR=1` of five and six ([`six_as_four`]), with [`eight_as_four`] up to eight.
pub fn four_threads() -> bool {
    is_four_threads(processors::usable()) || six_as_four()
}

/// Whether a PC with five or six processors does what one with four does (`XIAOHU_NATIVE_SIX_AS_FOUR=1`): six cores with one thread each have thirteen workers
/// that look for jobs as well, and a player's log of such a PC had reads that waited for seconds. Off until a run held to six processors has shown it.
pub fn six_as_four() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let usable = processors::usable();
        let on = six_with(super::switch::on(SIX), usable);
        if on {
            tracing::info!("processors: {usable} threads do what four do ({SIX}=1)");
        }
        on || eight_as_four()
    })
}

const fn six_with(asked: bool, usable: usize) -> bool {
    asked && matches!(usable, 5..=6)
}

/// With `XIAOHU_NATIVE_EIGHT_AS_FOUR=1` a PC with five to eight does what [`six_as_four`] says, and more: up to twelve fast processors the engine's workers stand
/// above normal, and what brings textures stood under them. With this the thread that sends textures to the card stands beside them (`render/lend.rs`),
/// and so does the unpacking of what has waited for 50 ms, on the threads that read all the time and not on their helpers (`system/reads.rs`). For a
/// player with eight threads of a rented server whose textures did not come when he drove fast. Off until a run held to eight has shown it.
pub fn eight_as_four() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let usable = processors::usable();
        let on = eight_with(super::switch::on(EIGHT), usable);
        if on {
            tracing::info!("processors: {usable} threads do what four do, and what brings textures stands beside the engine's workers ({EIGHT}=1)");
        }
        on
    })
}

const fn eight_with(asked: bool, usable: usize) -> bool {
    asked && matches!(usable, 5..=8)
}

/// Whether the part with this switch is on. `by_itself`: also without a word of the player's. (Not before runs with six and with four cores have shown it.)
pub fn on(switch: &str, by_itself: bool) -> bool {
    decided(class(), said(switch), said(ALL), by_itself)
}

fn said(switch: &str) -> Option<bool> {
    std::env::var_os(switch).is_some().then(|| super::switch::on(switch))
}

/// Whether the parts of the set are on without a word of their own. Whoever asks looks at the part's own switch first.
pub fn set() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !super::switch::on(SET) {
            return false;
        }
        let on = in_set(class(), processors::usable() == processors::fast(), said(ALL));
        let why = if on { "" } else { ": it is for twelve processors or fewer of one kind, and XIAOHU_NATIVE_FEW_CORES=0 goes before it" };
        tracing::info!("processors: the set for few cores is {} ({SET}){why}", if on { "on" } else { "off" });
        on
    })
}

/// `alike`: there are no slow cores beside the fast ones. (Where there are some, the workers that look for jobs may do so there, in nobody's way: no run on such
/// a processor has shown anything yet.)
fn in_set(class: Class, alike: bool, all: Option<bool>) -> bool {
    class != Class::Many && alike && all != Some(false)
}

fn decided(class: Class, own: Option<bool>, all: Option<bool>, by_itself: bool) -> bool {
    class != Class::Many && own.or(all).unwrap_or(by_itself)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_goes_by_cores_where_the_processors_are_few() {
        // A 9800X3D; held to FFF, FF, 555, 5555 and 3F of it; twelve cores with one thread each; sixteen fast processors on fewer cores.
        let pcs = [(16, 8), (12, 6), (8, 4), (6, 6), (8, 8), (6, 3), (12, 12), (16, 7)];
        use Class::*;
        assert_eq!(pcs.map(|(fast, cores)| of(fast, cores)), [Many, Six, Four, Six, Six, Four, Six, Many]);
    }

    #[test]
    fn four_threads_are_no_more_than_four() {
        assert_eq!([1, 2, 3, 4].map(is_four_threads), [true; 4]);
        assert_eq!([5, 6, 8, 12, 16, 24, 32].map(is_four_threads), [false; 7]);
    }

    #[test]
    fn five_and_six_do_as_four_only_where_somebody_asks() {
        assert_eq!([4, 5, 6, 7, 8, 12, 16].map(|usable| six_with(true, usable)), [false, true, true, false, false, false, false]);
        assert_eq!([4, 5, 6, 7, 8, 12, 16].map(|usable| six_with(false, usable)), [false; 7]);
    }

    #[test]
    fn five_to_eight_do_as_four_only_where_somebody_asks() {
        assert_eq!([4, 5, 6, 7, 8, 9, 12, 16].map(|usable| eight_with(true, usable)), [false, true, true, true, true, false, false, false]);
        assert_eq!([4, 5, 6, 7, 8, 9, 12, 16].map(|usable| eight_with(false, usable)), [false; 8]);
        if [SIX, EIGHT].iter().all(|name| std::env::var_os(name).is_none()) {
            assert!(!six_as_four() && !eight_as_four(), "nobody asked for it");
        }
    }

    #[test]
    fn the_set_is_for_few_cores_of_one_kind() {
        for all in [None, Some(true)] {
            assert_eq!([Class::Four, Class::Six, Class::Many].map(|class| in_set(class, true, all)), [true, true, false]);
        }
        assert!(!in_set(Class::Six, false, None) && !in_set(Class::Six, true, Some(false)));
        if std::env::var_os(SET).is_none() {
            assert!(!set(), "nobody asked for it");
        }
    }

    #[test]
    fn a_pc_with_many_cores_never_changes() {
        for own in [None, Some(true), Some(false)] {
            for all in [None, Some(true), Some(false)] {
                assert!(!decided(Class::Many, own, all, true));
            }
        }
        for class in [Class::Four, Class::Six] {
            assert_eq!([true, false].map(|by_itself| decided(class, None, None, by_itself)), [true, false]);
            assert!(decided(class, None, Some(true), false) && decided(class, Some(true), Some(false), false));
            assert!(!decided(class, Some(false), Some(true), true) && !decided(class, None, Some(false), true));
        }
    }

    #[test]
    fn twelve_or_fewer_usable_processors_not_on_wine() {
        assert_eq!([1, 4, 6, 8, 12].map(|n| is_twelve_or_fewer(n, false)), [true; 5]);
        // Six fast cores and eight slow ones have twenty usable processors: not among them.
        assert_eq!([13, 14, 16, 20, 24].map(|n| is_twelve_or_fewer(n, false)), [false; 5]);
        assert_eq!([4, 8, 12, 16].map(|n| is_twelve_or_fewer(n, true)), [false; 4]);
        // Explicit `=0` turns it off on 12 or fewer; explicit `=1` turns it on anywhere, Wine included.
        assert!(!on_twelve_with(Some(false), 12, false) && !on_twelve_with(Some(false), 4, false));
        assert!(on_twelve_with(Some(true), 16, false) && on_twelve_with(Some(true), 20, false) && on_twelve_with(Some(true), 12, true));
        assert!(on_twelve_with(None, 12, false) && !on_twelve_with(None, 20, false) && !on_twelve_with(None, 12, true));
    }

    #[test]
    fn few_by_fast_goes_by_fast_cores_on_hybrids_and_changes_nothing_on_alike() {
        if std::env::var_os(BY_FAST).is_none() {
            assert!(!by_fast());
        }
        // (usable, fast): 6P+8E no-HT (14), 8P+16E (24), 8P+12E (20), 6P-HT+4E (16), Ryzen 16 alike, 8 alike.
        let pcs = [(14, 6), (24, 8), (20, 8), (16, 12), (16, 16), (8, 8)];
        assert_eq!(pcs.map(|(u, f)| counted_with(u, f, false)), [14, 24, 20, 16, 16, 8]);
        assert_eq!(pcs.map(|(u, f)| counted_with(u, f, true)), [6, 8, 8, 12, 16, 8]);
        assert_eq!(pcs.map(|(u, f)| is_twelve_or_fewer(counted_with(u, f, false), false)), [false, false, false, false, false, true]);
        assert_eq!(pcs.map(|(u, f)| is_twelve_or_fewer(counted_with(u, f, true), false)), [true, true, true, true, false, true]);
        assert_eq!(pcs.map(|(u, f)| is_twelve_or_fewer(counted_with(u, f, true), true)), [false; 6]);
        // Processors with one kind of core (fast == usable) never change.
        for n in 1..=64 {
            assert_eq!(counted_with(n, n, true), counted_with(n, n, false), "{n}");
            for wine in [false, true] {
                assert_eq!(
                    is_twelve_or_fewer(counted_with(n, n, true), wine),
                    is_twelve_or_fewer(counted_with(n, n, false), wine),
                    "{n} wine={wine}"
                );
            }
        }
    }
}
