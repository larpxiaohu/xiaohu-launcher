//! `XIAOHU_MAP_LOCK_CEILING` (alias `VICTORY_MAP_LOCK_CEILING`, default off):
//! a thread below normal priority has normal priority while it holds the
//! table of the title's physical pages ([`super::physical`]).
//!
//! The table's lock is held across the host's mapping calls, a commit and the
//! wait for reads in place. The title's streaming and other background threads
//! run below normal (`kernel::SetThreadPriority`). One that loses its
//! processor inside keeps the lock until every program of normal priority has
//! had its turn, and each thread of the title that maps, frees or commits
//! memory stands as long. Neither the process's class nor Windows' lift of
//! woken threads changes that: the class moves all of the game's threads
//! alike, and the lift is for a thread whose wait ended.
//!
//! Off: one look at a flag. On: one look at a value of the thread's own, and
//! three system calls on a thread that is below normal.
//! `XIAOHU_TITLE_PRIORITY_MIN=0` leaves no such thread, and this nothing to do.

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, SetThreadPriority,
};

use crate::modules::waits::priority_epoch;

const NORMAL: i32 = 0;

thread_local! {
    /// The count of the title's priority changes at the last look, and whether
    /// this thread was below normal then. (The count starts at 1.)
    static SEEN: Cell<(u64, bool)> = const { Cell::new((0, false)) };
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on =
            xiaohu_core::switch::on_either("XIAOHU_MAP_LOCK_CEILING", "VICTORY_MAP_LOCK_CEILING");
        if on {
            tracing::info!(
                "xmem: normal priority inside the page table's lock (XIAOHU_MAP_LOCK_CEILING)"
            );
        }
        on
    })
}

/// Holds the thread at normal priority until dropped, if it was below. Take it
/// before the lock and drop it after.
#[must_use = "the thread goes back to its own priority when this is dropped"]
pub(super) struct Raised {
    back_to: Option<i32>,
    /// The priority is the thread's: never dropped on another.
    _here: PhantomData<*const ()>,
}

#[inline]
pub(super) fn raise() -> Raised {
    raise_if(on())
}

#[inline]
fn raise_if(on: bool) -> Raised {
    Raised {
        back_to: if on { raise_this_thread() } else { None },
        _here: PhantomData,
    }
}

/// The priority this thread had, if it was below normal and is normal now.
fn raise_this_thread() -> Option<i32> {
    let epoch = priority_epoch();
    let low = SEEN
        .try_with(|seen| match seen.get() {
            (at, low) if at == epoch => low,
            _ => {
                let low = priority() < NORMAL;
                seen.set((epoch, low));
                low
            }
        })
        .unwrap_or(false);
    if !low {
        return None;
    }
    // Normal already: raised further out on this thread.
    let had = priority();
    if had >= NORMAL || !set_priority(NORMAL) {
        return None;
    }
    static RAISED: AtomicU64 = AtomicU64::new(0);
    let raised = RAISED.fetch_add(1, Ordering::Relaxed) + 1;
    if raised == 1 || (raised >= 4096 && raised.is_power_of_two()) {
        tracing::info!(
            raised,
            had,
            "xmem: a thread below normal took the page table's lock at normal priority"
        );
    }
    Some(had)
}

impl Drop for Raised {
    #[inline]
    fn drop(&mut self) {
        if let Some(had) = self.back_to {
            set_priority(had);
            // A look taken in between saw the raised priority.
            let _ = SEEN.try_with(|seen| seen.set((priority_epoch(), true)));
        }
    }
}

fn priority() -> i32 {
    // SAFETY: a plain question about the calling thread. The answer for an
    // error is a large positive number, which is not below normal.
    unsafe { GetThreadPriority(GetCurrentThread()) }
}

fn set_priority(priority: i32) -> bool {
    // SAFETY: sets the calling thread's own priority to a standard one.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a thread of its own of priority `at`.
    fn on_a_thread<R: Send>(at: i32, f: impl FnOnce() -> R + Send) -> R {
        std::thread::scope(|s| {
            s.spawn(|| {
                assert!(set_priority(at));
                f()
            })
            .join()
            .unwrap()
        })
    }

    #[test]
    fn a_low_thread_is_normal_inside_and_low_again_after() {
        let seen = on_a_thread(-1, || {
            let inside = {
                let _outer = raise_if(true);
                let innermost = {
                    let _inner = raise_if(true);
                    priority()
                };
                // The inner one gives nothing back: the outer one still holds.
                (innermost, priority())
            };
            let after = priority();
            let again = {
                let _raised = raise_if(true);
                priority()
            };
            (inside, after, again, priority())
        });
        assert_eq!(seen, ((0, 0), -1, 0, -1));
    }

    #[test]
    fn a_look_taken_while_raised_is_not_kept() {
        let seen = on_a_thread(-1, || {
            {
                let _outer = raise_if(true);
                // Another thread of the title gets its priority meanwhile.
                crate::modules::waits::bump_priority_epoch();
                let _inner = raise_if(true);
            }
            let _raised = raise_if(true);
            priority()
        });
        assert_eq!(seen, 0);
    }

    #[test]
    fn other_threads_and_the_switch_off_change_nothing() {
        for (at, on) in [(-1, false), (0, true), (1, true), (15, true)] {
            let seen = on_a_thread(at, || {
                let inside = {
                    let raised = raise_if(on);
                    (raised.back_to, priority())
                };
                (inside, priority())
            });
            assert_eq!(seen, ((None, at), at), "{at} {on}");
        }
    }
}
