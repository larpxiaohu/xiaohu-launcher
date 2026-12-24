//! `XIAOHU_LOCK_CEILING`: what priority a background thread of ours has while
//! it holds something frame threads wait for.
//!
//! The storage readers, the texture workers and the heap makers run below
//! normal priority, so that they take no processor from the frame. But they
//! make textures and heaps through the same allocator, driver and mip-handle
//! locks as the title's jobs and the submitting thread. With every processor
//! in use, Windows takes the processor from the lower priority first: a reader
//! that loses it inside such a lock keeps the lock until it is let run again,
//! and every frame thread that wants the lock stands as long. Nothing lends
//! the holder of a lock of the standard library the waiter's priority.
//!
//! With the switch on, such a thread has normal priority from before it asks
//! for the lock until after it has let it go ([`raise`]), never more, and is
//! below normal for all the rest of its work (reading, unpacking, detiling).
//!
//! - `0` (default): nothing changes, no priority is asked for or set.
//! - `1`: the threads that land streamed textures.
//! - `2`: also those that make heaps ahead and those that let host objects go.
//!
//! Cost when on: three system calls for each [`raise`] on such a thread, one
//! look at a thread-local value on all others.

use std::cell::Cell;
use std::ffi::OsStr;
use std::marker::PhantomData;
use std::sync::OnceLock;

const SWITCH: &str = "XIAOHU_LOCK_CEILING";

/// What a background thread of ours does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    /// Reads and lands streamed textures.
    Lands,
    /// Makes heaps and buffers ahead, or lets host objects go.
    Keeps,
}

impl Work {
    /// The switch's level from which on it is raised.
    const fn from_level(self) -> u8 {
        match self {
            Work::Lands => 1,
            Work::Keeps => 2,
        }
    }
}

fn level_of(value: Option<&OsStr>) -> u8 {
    if value.and_then(OsStr::to_str).is_some_and(|v| xiaohu_core::switch::unquoted(v.trim()).trim() == "2") {
        return 2;
    }
    u8::from(xiaohu_core::switch::value_on(SWITCH, value))
}

/// The level asked for, read once.
pub(crate) fn level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| level_of(std::env::var_os(SWITCH).as_deref()))
}

thread_local! {
    /// Whether this thread is one of those [`raise`] raises.
    static RAISED_HERE: Cell<bool> = const { Cell::new(false) };
}

/// Whether the switch asks for threads that do `work` to be raised.
pub(crate) fn raises(work: Work) -> bool {
    level() >= work.from_level()
}

/// Said by a background thread of ours at its start.
pub(crate) fn joins(work: Work) {
    joins_at(level(), work);
}

fn joins_at(level: u8, work: Work) {
    RAISED_HERE.set(level >= work.from_level());
}

/// Holds this thread at normal priority until dropped; does nothing on a
/// thread that has not joined or is not below normal (raised already, or
/// asked to run higher). Take it before the lock and drop it after.
#[must_use = "the thread goes back to its own priority when this is dropped"]
pub(crate) struct Raised {
    back_to: Option<i32>,
    /// The priority is the thread's: never dropped on another.
    _here: PhantomData<*const ()>,
}

#[inline]
pub(crate) fn raise() -> Raised {
    // (Not `get`: an object let go while its thread ends can come here after
    // the thread's values are gone.)
    let here = RAISED_HERE.try_with(Cell::get).unwrap_or(false);
    Raised { back_to: if here { raise_this_thread() } else { None }, _here: PhantomData }
}

impl Drop for Raised {
    #[inline]
    fn drop(&mut self) {
        if let Some(priority) = self.back_to {
            set_priority(priority);
        }
    }
}

const NORMAL: i32 = 0;

/// The priority this thread had, if it was below normal and is normal now.
#[inline(never)]
fn raise_this_thread() -> Option<i32> {
    let had = priority();
    (had < NORMAL && set_priority(NORMAL)).then_some(had)
}

fn priority() -> i32 {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
    // SAFETY: a plain question about the calling thread. The answer for an
    // error is a large positive number, which is not below normal.
    unsafe { GetThreadPriority(GetCurrentThread()) }
}

fn set_priority(priority: i32) -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // SAFETY: sets the calling thread's own priority to a standard one.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BELOW: i32 = -1;

    /// On a thread of its own of priority `at` that joined at `level`.
    fn on_a_thread<R: Send>(level: u8, work: Work, at: i32, f: impl FnOnce() -> R + Send) -> R {
        std::thread::scope(|s| {
            s.spawn(|| {
                assert!(set_priority(at));
                joins_at(level, work);
                f()
            })
            .join()
            .unwrap()
        })
    }

    #[test]
    fn the_switch_has_three_levels_and_is_off_unset() {
        let level = |v: &str| level_of(Some(OsStr::new(v)));
        assert_eq!(level_of(None), 0);
        assert_eq!([level(""), level("0"), level("off")], [0; 3]);
        assert_eq!([level("1"), level("on"), level(" 2 "), level("\"2\"")], [1, 1, 2, 2]);
    }

    #[test]
    fn a_landing_thread_is_normal_inside_and_below_normal_again_after() {
        let seen = on_a_thread(1, Work::Lands, BELOW, || {
            let inside = {
                let _outer = raise();
                let innermost = {
                    let _inner = raise();
                    priority()
                };
                // The inner one gives nothing back: the outer one still holds.
                (innermost, priority())
            };
            (inside, priority())
        });
        assert_eq!(seen, ((NORMAL, NORMAL), BELOW));
    }

    #[test]
    fn it_goes_back_also_when_the_work_panics() {
        let after = on_a_thread(1, Work::Lands, BELOW, || {
            let work = std::panic::catch_unwind(|| {
                let _raised = raise();
                assert_eq!(priority(), NORMAL);
                panic!("on purpose");
            });
            (work.is_err(), priority())
        });
        assert_eq!(after, (true, BELOW));
    }

    #[test]
    fn nothing_changes_with_the_switch_off_or_at_a_lower_level() {
        let inside = |level, work| {
            on_a_thread(level, work, BELOW, || {
                let _raised = raise();
                priority()
            })
        };
        assert_eq!(inside(0, Work::Lands), BELOW);
        assert_eq!(inside(0, Work::Keeps), BELOW);
        assert_eq!(inside(1, Work::Keeps), BELOW);
        assert_eq!(inside(2, Work::Keeps), NORMAL);
    }

    /// A reader asked to run higher (`XIAOHU_DSTORAGE_PRIORITY`) is not lowered.
    #[test]
    fn a_thread_that_runs_higher_keeps_its_priority() {
        let seen = on_a_thread(1, Work::Lands, 1, || {
            let inside = {
                let _raised = raise();
                priority()
            };
            (inside, priority())
        });
        assert_eq!(seen, (1, 1));
    }

    /// One that never joined: the title's threads, the submitting one.
    #[test]
    fn other_threads_are_left_alone() {
        let inside = std::thread::scope(|s| {
            s.spawn(|| {
                assert!(set_priority(BELOW));
                let _raised = raise();
                priority()
            })
            .join()
            .unwrap()
        });
        assert_eq!(inside, BELOW);
    }
}
