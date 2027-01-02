//! A thread that only works for others stands where Windows puts it: under the engine's workers, which spin while they wait. As long as nobody needs what
//! it does at once, that is right. Whoever stands still for it lends it a rank above theirs until he goes on ([`Ranks::lend`]).
use std::sync::{Mutex, MutexGuard, PoisonError};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenThread, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL, THREAD_SET_LIMITED_INFORMATION,
};

use crate::engine::order::above_the_rest;

/// Where they stand while nobody waits: where Windows puts them, or beside the engine's workers ([`xiaohu_native_core::few::eight_as_four`]).
fn usual() -> THREAD_PRIORITY {
    usual_with(xiaohu_native_core::few::eight_as_four())
}

fn usual_with(beside: bool) -> THREAD_PRIORITY {
    if beside { THREAD_PRIORITY_ABOVE_NORMAL } else { THREAD_PRIORITY_NORMAL }
}

/// Threads that work for whoever stands still.
#[derive(Default)]
pub(super) struct Ranks(Mutex<All>);

#[derive(Default)]
struct All {
    /// Their handles, which are never closed: they work until the process ends.
    threads: Vec<usize>,
    /// How many stand still.
    waiting: u32,
}

impl All {
    fn stand(&self, rank: THREAD_PRIORITY, urgent: bool) {
        let hybrid = crate::system::cores::hybrid_on();
        let ids = if urgent || !hybrid { &[] } else { crate::system::cores::slow() };
        for &thread in &self.threads {
            // SAFETY: a thread of ours, by a handle that stays. (Where it may not be lifted it goes on as it is.)
            let _ = unsafe { SetThreadPriority(HANDLE(thread as *mut _), rank) };
            if hybrid {
                crate::system::cores::set_thread_preference(thread as *mut std::ffi::c_void, ids);
            }
        }
    }
}

impl Ranks {
    fn all(&self) -> MutexGuard<'_, All> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The calling thread is one of them from now on.
    pub(super) fn join(&self) {
        // SAFETY: the calling thread's own number.
        let Ok(me) = (unsafe { OpenThread(THREAD_SET_LIMITED_INFORMATION, false, GetCurrentThreadId()) }) else { return };
        let mut all = self.all();
        all.threads.push(me.0 as usize);
        if all.waiting > 0 {
            all.stand(above_the_rest(), true);
        } else if usual() != THREAD_PRIORITY_NORMAL {
            all.stand(usual(), false);
        }
    }

    /// Somebody begins to stand still for them, until what this returns is gone.
    pub(super) fn lend(&self) -> Lent<'_> {
        let mut all = self.all();
        all.waiting += 1;
        if all.waiting == 1 {
            all.stand(above_the_rest(), true);
        }
        Lent(self)
    }
}

pub(super) struct Lent<'a>(&'a Ranks);

impl Drop for Lent<'_> {
    fn drop(&mut self) {
        let mut all = self.0.all();
        all.waiting -= 1;
        if all.waiting == 0 {
            all.stand(usual(), false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn they_stand_where_windows_puts_them_unless_somebody_asks() {
        assert_eq!([usual_with(false), usual_with(true)], [THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL]);
        if std::env::var_os("XIAOHU_NATIVE_EIGHT_AS_FOUR").is_none() {
            assert_eq!(usual(), THREAD_PRIORITY_NORMAL);
        }
    }
}
