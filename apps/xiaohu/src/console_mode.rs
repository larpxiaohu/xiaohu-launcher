//! A click into the start window must not stop the game while it loads.
//!
//! In the old Windows console (every console of Windows 10, and of Windows 11 without Windows
//! Terminal) a left click begins to mark text, and whoever writes to that window then waits until a
//! key is pressed ("QuickEdit", on by default). The launcher passes our lines on to such a window:
//! it waits, the pipe to it fills, and until the game's first picture the game's own threads write
//! their lines themselves (`xiaohu_core::logging`), so the load stands still.
//!
//! So `run`, `play` and `preload` take QuickEdit out of the console's mode and put it back at an
//! orderly end. The mode belongs to the console, not to the process: this helps though our own
//! output is a pipe. Text can still be marked meanwhile, through the window's menu (Edit, Mark).
//! After a crash QuickEdit stays off in that window until it closes. Without a console nothing is
//! done.
//!
//! `XIAOHU_CONSOLE_QUICK_EDIT=1` (alias `VICTORY_CONSOLE_QUICK_EDIT=1`) leaves the console alone.

use std::sync::atomic::{AtomicBool, Ordering};

const NAME: &str = "XIAOHU_CONSOLE_QUICK_EDIT";
const ALIAS: &str = "VICTORY_CONSOLE_QUICK_EDIT";

/// `ENABLE_QUICK_EDIT_MODE`: a click marks text.
const QUICK_EDIT: u32 = 0x40;
/// `ENABLE_EXTENDED_FLAGS`: without it Windows ignores what a call says about [`QUICK_EDIT`].
const EXTENDED: u32 = 0x80;

/// Whether this process took QuickEdit out and has not put it back yet.
static TAKEN: AtomicBool = AtomicBool::new(false);

/// A console's input mode `mode` with QuickEdit `on` or off; `None` where it is so already.
fn with_quick_edit(mode: u32, on: bool) -> Option<u32> {
    let changed = if on {
        mode | QUICK_EDIT
    } else {
        mode & !QUICK_EDIT
    };
    (changed != mode).then_some(changed | EXTENDED)
}

/// Sets QuickEdit of the console this process belongs to. Whether it was changed.
#[cfg(windows)]
fn set(on: bool) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{GetConsoleMode, SetConsoleMode};
    // The console's own input: standard input may be a pipe or nothing. It opens for whoever has a
    // console, and setting a mode needs both rights.
    let Ok(input) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONIN$")
    else {
        return false;
    };
    let mut mode = 0;
    // SAFETY: a console input handle that lives past both calls, and a place for one mode.
    unsafe {
        GetConsoleMode(input.as_raw_handle(), &mut mode) != 0
            && with_quick_edit(mode, on)
                .is_some_and(|mode| SetConsoleMode(input.as_raw_handle(), mode) != 0)
    }
}

#[cfg(not(windows))]
fn set(_on: bool) -> bool {
    false
}

/// Puts QuickEdit back if this process took it out. Any thread, any number of times.
pub fn put_back() {
    if TAKEN.swap(false, Ordering::AcqRel) {
        set(true);
    }
}

/// Puts QuickEdit back when dropped.
#[must_use = "QuickEdit comes back when this is dropped"]
pub struct Held;

impl Drop for Held {
    fn drop(&mut self) {
        put_back();
    }
}

/// Takes QuickEdit out until the returned value is dropped or the title ends in an orderly way
/// (which drops nothing: `lifecycle::end` stops the process).
pub fn without_quick_edit() -> Held {
    if xiaohu_core::switch::asked_either(NAME, ALIAS) != Some(true) && set(false) {
        TAKEN.store(true, Ordering::Release);
        xiaohu_hle::modules::lifecycle::on_orderly_shutdown(Box::new(put_back));
        tracing::info!(
            "console: a click into this window no longer stops the program while it runs ({NAME}=1: as Windows has it)"
        );
    }
    Held
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a console of Windows 10 has: processed, line and echo input, mouse, insert, QuickEdit,
    /// extended flags, auto position.
    const USUAL: u32 = 0x1f7;

    #[test]
    fn only_quick_edit_changes_and_comes_back() {
        let off = with_quick_edit(USUAL, false).unwrap();
        assert_eq!(off, 0x1b7);
        assert_eq!(with_quick_edit(off, true), Some(USUAL));
    }

    #[test]
    fn a_console_that_has_it_so_is_left_alone() {
        assert_eq!(with_quick_edit(0x1b7, false), None);
        assert_eq!(with_quick_edit(USUAL, true), None);
    }

    /// Without the extended flag Windows would ignore the change.
    #[test]
    fn a_change_always_carries_the_extended_flag() {
        assert_eq!(with_quick_edit(0x47, false), Some(0x87));
        assert_eq!(with_quick_edit(0x07, true), Some(0xc7));
    }

    #[cfg(windows)]
    #[test]
    fn the_flags_are_windows_own() {
        use windows_sys::Win32::System::Console::{ENABLE_EXTENDED_FLAGS, ENABLE_QUICK_EDIT_MODE};
        assert_eq!(
            (QUICK_EDIT, EXTENDED),
            (ENABLE_QUICK_EDIT_MODE, ENABLE_EXTENDED_FLAGS)
        );
    }
}
