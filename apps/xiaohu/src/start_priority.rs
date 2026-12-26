//! Says whether the game was started with a low priority for the drive or for memory, and with
//! `XIAOHU_START_PRIORITY=1` (default off) gives it the usual ones.
//!
//! A program inherits both from whatever started it. Windows' Task Scheduler starts its tasks
//! below normal, with low drive and memory priority, so a launcher, a chat program or a tool
//! that a task started hands them on to the game. Nothing shows it: Task Manager has no column
//! for either, and a raised priority class does not touch them. Measured 26 Dec 2026: cold
//! reads took 1.3 to 4 times as long, in one bad minute 20 times; our own starts that had both
//! took 98 s instead of 27 (other work ran beside them, so not all of that is the priority).
//!
//! Low ones that a player set on purpose look the same from here: so it is only said, and lifted
//! only when asked for. It is done once; a tool that sets them again later has the last word.

use std::ffi::c_void;

const IO_PRIORITY: u32 = 33;
const PAGE_PRIORITY: u32 = 39;
/// What Windows gives a program started from the desktop.
const USUAL_IO: u32 = 2;
const USUAL_PAGE: u32 = 5;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: *mut c_void,
        class: u32,
        information: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
    fn NtSetInformationProcess(process: *mut c_void, class: u32, information: *const c_void, length: u32) -> i32;
}

/// To be called on the main thread at the start of `run --execute`, before other threads read.
pub fn look() {
    let lift = xiaohu_core::switch::on_either("XIAOHU_START_PRIORITY", "VICTORY_START_PRIORITY");
    for (what, class, usual) in [("drive", IO_PRIORITY, USUAL_IO), ("memory", PAGE_PRIORITY, USUAL_PAGE)] {
        let Some(found) = get(class) else {
            continue;
        };
        if !too_low(found, usual) {
            continue;
        }
        let lifted = lift && set(class, usual) && get(class) == Some(usual);
        tracing::warn!(
            what,
            found,
            usual,
            lifted,
            "start: whatever started the game runs with a low priority and handed it on: loading can take several times as long \
             (XIAOHU_START_PRIORITY=1 gives the usual one; if it was meant so, nothing is to do)"
        );
    }
}

fn too_low(found: u32, usual: u32) -> bool {
    found < usual
}

fn get(class: u32) -> Option<u32> {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut value = 0_u32;
    // SAFETY: both classes answer with one `ULONG`, which `value` is.
    let status = unsafe {
        NtQueryInformationProcess(
            GetCurrentProcess(),
            class,
            (&raw mut value).cast(),
            size_of::<u32>() as u32,
            std::ptr::null_mut(),
        )
    };
    (status >= 0).then_some(value)
}

fn set(class: u32, value: u32) -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: both classes take one `ULONG`, which `value` is.
    unsafe {
        NtSetInformationProcess(GetCurrentProcess(), class, (&raw const value).cast(), size_of::<u32>() as u32) >= 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_less_than_usual_counts() {
        assert!(too_low(1, USUAL_IO));
        assert!(!too_low(USUAL_IO, USUAL_IO));
        assert!(!too_low(3, USUAL_IO), "somebody raised it");
        assert!(too_low(2, USUAL_PAGE));
    }

    #[test]
    fn windows_answers_and_takes_the_usual_ones() {
        for (class, usual) in [(IO_PRIORITY, USUAL_IO), (PAGE_PRIORITY, USUAL_PAGE)] {
            assert!(get(class).is_some(), "class {class}");
            assert!(set(class, usual), "class {class}");
            assert_eq!(get(class), Some(usual));
        }
    }
}
