//! What the layer does with fewer threads on a PC with few cores.
//!
//! Beside the title's own threads some seventy of the layer's live on a PC
//! with six cores and 32 GB. Most of them sleep; those here can take a
//! processor from the frame's threads for milliseconds. Five switches, each
//! off by default until a run on such a PC speaks for it, and each acting only
//! where its threads may use [`FEW`] logical processors or fewer ([`held_to`]):
//! with more, every count and every priority stays as it is, whatever the
//! switches say.
//!
//! What counts is not always the PC. A process can be held to some of its
//! processors by an affinity mask or by Windows' processor sets for it (the
//! game bar does that on processors with two core groups). And our placement
//! binds the title's threads to the fast cores of a mixed processor, or to the
//! core group with the large cache: twelve processors on a 7900X3D or a 12600K,
//! six on a 245K. Then the recorders have only those, while our background
//! threads have all the others too. Logical processors are counted, not cores:
//! eight cores without a second thread each count as eight.
//!
//! The rules take what a place would do by itself (`now`) and only ever lower
//! it. A count the player named is not brought here.

use std::marker::PhantomData;
use std::sync::OnceLock;

/// The most logical processors that are few: six cores with two threads each.
pub const FEW: usize = 12;

/// The groups of threads, a switch each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// The threads that make pipelines, from the moment the title's render
    /// phases are built: before that the title waits for them.
    Compilers,
    /// Writers of our caches, and a loop that has nothing to do.
    Quiet,
    /// The title's recording threads, which we make more of.
    Recorders,
    /// The threads that read and land what the title streams.
    Readers,
    /// The threads started for one large pass over a heap's buffer views.
    Bursts,
}

const GROUPS: usize = 5;

impl Group {
    /// The switch and its older name.
    const fn switch(self) -> (&'static str, &'static str) {
        match self {
            Group::Compilers => ("XIAOHU_FEW_CORES_COMPILERS", "VICTORY_FEW_CORES_COMPILERS"),
            Group::Quiet => ("XIAOHU_FEW_CORES_QUIET", "VICTORY_FEW_CORES_QUIET"),
            Group::Recorders => ("XIAOHU_FEW_CORES_RECORDERS", "VICTORY_FEW_CORES_RECORDERS"),
            Group::Readers => ("XIAOHU_FEW_CORES_READERS", "VICTORY_FEW_CORES_READERS"),
            Group::Bursts => ("XIAOHU_FEW_CORES_BURSTS", "VICTORY_FEW_CORES_BURSTS"),
        }
    }
}

/// The logical processors the group's threads may use, where its switch is on
/// and they are few; else `None`, and nothing changes. Looked up once.
pub fn few(group: Group) -> Option<usize> {
    static FOUND: [OnceLock<Option<usize>>; GROUPS] = [const { OnceLock::new() }; GROUPS];
    *FOUND[group as usize].get_or_init(|| {
        let (switch, alias) = group.switch();
        let asked = crate::switch::on_either(switch, alias);
        if !asked {
            return None;
        }
        let whole = crate::sim_pc::usable_processors(FEW + 1);
        let sets = default_processor_sets();
        let bound = FRAME_PROCESSORS.get().and_then(|bound| bound());
        let processors = held_to(group, whole, sets, bound);
        let few = few_of(asked, processors);
        tracing::info!(
            processors,
            whole,
            sets,
            ?bound,
            acts = few.is_some(),
            "few cores: {switch}"
        );
        few
    })
}

static FRAME_PROCESSORS: OnceLock<fn() -> Option<usize>> = OnceLock::new();

/// Tells how to ask how many logical processors the title's threads and the
/// frame's are bound to, `None` where they are not. Asked only with one of the
/// switches on.
pub fn set_frame_processors(bound: fn() -> Option<usize>) {
    let _ = FRAME_PROCESSORS.set(bound);
}

/// The logical processors the threads of `group` may use: of the `whole` ones
/// of the process, the number in Windows' processor sets for it (`sets`, 0:
/// none), and for the title's recording threads those they are `bound` to.
fn held_to(group: Group, whole: usize, sets: usize, bound: Option<usize>) -> usize {
    let mine = if sets > 0 { whole.min(sets) } else { whole };
    match bound {
        Some(bound) if bound > 0 && group == Group::Recorders => mine.min(bound),
        _ => mine,
    }
}

/// How many processors Windows' default processor sets of this process name; 0
/// where it has none.
#[cfg(windows)]
fn default_processor_sets() -> usize {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessDefaultCpuSets};
    let mut count = 0u32;
    // SAFETY: the pseudo-handle of this process and a count that outlives the
    // call; with no room given nothing but the count is written. (The call
    // itself fails for want of room where there are any.)
    unsafe { GetProcessDefaultCpuSets(GetCurrentProcess(), std::ptr::null_mut(), 0, &mut count) };
    count as usize
}

#[cfg(not(windows))]
fn default_processor_sets() -> usize {
    0
}

fn few_of(asked: bool, processors: usize) -> Option<usize> {
    (asked && (1..=FEW).contains(&processors)).then_some(processors)
}

/// Threads in play that make what draws ask for: two, and one with eight
/// processors or fewer, where the background ones then help it.
pub fn urgent_compilers(few: Option<usize>, now: usize) -> usize {
    match few {
        None => now,
        Some(..=8) => now.min(1),
        Some(_) => now.min(2),
    }
}

/// Threads in play that make what nobody asked for yet: two with six
/// processors or fewer.
pub fn background_compilers(few: Option<usize>, now: usize) -> usize {
    match few {
        Some(..=6) => now.min(2),
        _ => now,
    }
}

/// The title's recording threads: six, and with eight processors or fewer the
/// five it has by itself.
pub fn recorders(few: Option<usize>, now: usize) -> usize {
    match few {
        None => now,
        Some(..=8) => now.min(5),
        Some(_) => now.min(6),
    }
}

/// Storage readers in play: two for three processors.
pub fn readers(few: Option<usize>, now: usize) -> usize {
    few.map_or(now, |processors| now.min((processors * 2 / 3).max(1)))
}

/// Threads of a large heap pass, the calling one among them: one for four
/// processors, two at least.
pub fn heap_pass(few: Option<usize>, now: usize) -> usize {
    few.map_or(now, |processors| now.min((processors / 4).max(2)))
}

/// Holds the calling thread one step below normal until dropped
/// ([`stand_back`]).
#[must_use = "the thread goes back to its own priority when this is dropped"]
pub struct StoodBack {
    back_to: Option<i32>,
    /// The priority is the thread's: never dropped on another.
    _here: PhantomData<*const ()>,
}

/// For a thread of ours that no frame waits for: one step below normal for as
/// long as the answer lives, with [`Group::Quiet`] on a PC with few cores and
/// `when` it holds. Never take or hold a lock of the frame's threads inside: a
/// thread that stands back can lose its processor for long, and the lock with
/// it. A thread that is not at normal priority keeps what it has.
pub fn stand_back(when: bool) -> StoodBack {
    stand_back_if(when && few(Group::Quiet).is_some())
}

fn stand_back_if(yes: bool) -> StoodBack {
    let back_to = (yes && priority() == NORMAL && set_priority(BELOW_NORMAL)).then_some(NORMAL);
    StoodBack {
        back_to,
        _here: PhantomData,
    }
}

impl Drop for StoodBack {
    fn drop(&mut self) {
        if let Some(priority) = self.back_to {
            set_priority(priority);
        }
    }
}

const NORMAL: i32 = 0;
const BELOW_NORMAL: i32 = -1;

#[cfg(windows)]
fn priority() -> i32 {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
    // SAFETY: a plain question about the calling thread. The answer for an
    // error is a large positive number, which is not normal.
    unsafe { GetThreadPriority(GetCurrentThread()) }
}

#[cfg(windows)]
fn set_priority(priority: i32) -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // SAFETY: sets the calling thread's own priority to a standard one.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) != 0 }
}

#[cfg(not(windows))]
fn priority() -> i32 {
    NORMAL
}

#[cfg(not(windows))]
fn set_priority(_priority: i32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: [fn(Option<usize>, usize) -> usize; 5] = [
        urgent_compilers,
        background_compilers,
        recorders,
        readers,
        heap_pass,
    ];

    #[test]
    fn with_more_than_twelve_processors_every_count_stays_as_it_is() {
        for processors in FEW + 1..=256 {
            for asked in [false, true] {
                let few = few_of(asked, processors);
                assert_eq!(few, None, "{processors}");
                for rule in RULES {
                    for now in 0..=64 {
                        assert_eq!(rule(few, now), now, "{processors}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_processors_that_count_are_those_the_threads_may_use() {
        let of = |group, whole, sets, bound| few_of(true, held_to(group, whole, sets, bound));
        for group in [
            Group::Compilers,
            Group::Quiet,
            Group::Readers,
            Group::Bursts,
        ] {
            assert_eq!(of(group, 24, 0, None), None, "5900X");
            assert_eq!(
                of(group, 24, 0, Some(12)),
                None,
                "7900X3D: the other cores are theirs"
            );
            assert_eq!(of(group, 14, 0, Some(6)), None, "245K");
            assert_eq!(of(group, 24, 12, None), Some(12), "held by processor sets");
        }
        assert_eq!(of(Group::Recorders, 24, 0, None), None);
        assert_eq!(of(Group::Recorders, 24, 0, Some(12)), Some(12));
        assert_eq!(of(Group::Recorders, 14, 0, Some(6)), Some(6));
        assert_eq!(of(Group::Recorders, 32, 0, Some(16)), None, "7950X3D");
        assert_eq!(of(Group::Recorders, 16, 16, Some(0)), None);
        assert_eq!(
            of(Group::Recorders, 6, 12, Some(12)),
            Some(6),
            "never more than there are"
        );
        // No sets here, or as many as Windows has: never an error taken for a number.
        assert!(default_processor_sets() <= 1024);
    }

    #[test]
    fn a_switch_that_is_off_changes_nothing_on_any_pc() {
        for processors in 0..=256 {
            assert_eq!(few_of(false, processors), None);
        }
        assert_eq!(few_of(true, 0), None, "not known");
        assert_eq!(
            [few_of(true, 1), few_of(true, 6), few_of(true, 12)],
            [Some(1), Some(6), Some(12)]
        );
    }

    #[test]
    fn the_counts_of_six_cores_with_and_without_two_threads_each() {
        // As they are on such a PC with 32 GB: urgent, background, recorders,
        // readers, heap pass.
        let of = |processors: usize, now: [usize; 5]| -> [usize; 5] {
            std::array::from_fn(|i| RULES[i](few_of(true, processors), now[i]))
        };
        assert_eq!(of(12, [4, 4, 8, 12, 6]), [2, 4, 6, 8, 3]);
        assert_eq!(of(8, [4, 4, 8, 8, 4]), [1, 4, 5, 5, 2]);
        assert_eq!(of(6, [4, 4, 8, 6, 3]), [1, 2, 5, 4, 2]);
        // With 16 GB, or a card whose compiler takes one at a time.
        assert_eq!(of(12, [2, 4, 8, 6, 6]), [2, 4, 6, 6, 3]);
        assert_eq!(of(6, [0, 1, 5, 4, 1]), [0, 1, 5, 4, 1]);
    }

    #[test]
    fn a_rule_never_raises_a_count_and_leaves_one_where_there_was_one() {
        for processors in 1..=FEW {
            for rule in RULES {
                assert_eq!(rule(Some(processors), 0), 0);
                for now in 1..=64 {
                    assert!(
                        (1..=now).contains(&rule(Some(processors), now)),
                        "{processors} {now}"
                    );
                }
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_thread_stands_back_only_inside_and_only_from_normal() {
        let seen = |at: i32, yes: bool| {
            std::thread::spawn(move || {
                assert!(set_priority(at));
                let inside = {
                    let _back = stand_back_if(yes);
                    priority()
                };
                (inside, priority())
            })
            .join()
            .unwrap()
        };
        assert_eq!(seen(NORMAL, true), (BELOW_NORMAL, NORMAL));
        assert_eq!(seen(NORMAL, false), (NORMAL, NORMAL));
        assert_eq!(seen(1, true), (1, 1), "one asked to run higher");
        assert_eq!(seen(-2, true), (-2, -2), "one that stands lower");
    }

    #[test]
    fn the_older_name_of_each_switch_differs_only_in_its_beginning() {
        for group in [
            Group::Compilers,
            Group::Quiet,
            Group::Recorders,
            Group::Readers,
            Group::Bursts,
        ] {
            let (switch, alias) = group.switch();
            assert_eq!(
                switch.strip_prefix("XIAOHU_"),
                alias.strip_prefix("VICTORY_")
            );
            assert!((group as usize) < GROUPS);
        }
    }
}
