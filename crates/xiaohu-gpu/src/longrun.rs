//! One line a minute, with the memory line (`crate::shadow::memory_line`),
//! for long sessions: what of the process grows with the time played and the
//! card memory lines do not show. Handles, GDI and USER objects (a leak of
//! any shows only here, and Windows ends a process at 10,000 GDI or USER
//! objects), private commit and working set, the visible descriptor-heap
//! lists published for the run (`crate::descriptor`) and the alias pools'
//! live-overlap pairs told (`crate::poolheap`). Read the first line after the
//! world is up beside the last: each figure should stay flat after the first
//! ten minutes of a roam (notes: `s-stab-longrun.md`).

use std::ffi::c_void;

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetGuiResources(process: *mut c_void, flags: u32) -> u32;
}

/// `GR_GDIOBJECTS`, `GR_USEROBJECTS`.
#[cfg(windows)]
const GUI_KINDS: [u32; 2] = [0, 1];

/// The process's figures: handles, GDI objects, USER objects, private
/// commit bytes, working set bytes (0 where the system said nothing).
#[cfg(windows)]
fn process_figures() -> [u64; 5] {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    // SAFETY: the pseudo handle of our own process; every call only fills
    // the out value it is given, of the size it is told.
    unsafe {
        let me = GetCurrentProcess();
        let mut handles = 0u32;
        if GetProcessHandleCount(me, &mut handles) == 0 {
            handles = 0;
        }
        let [gdi, user] = GUI_KINDS.map(|kind| u64::from(GetGuiResources(me.cast(), kind)));
        let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        counters.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let (commit, working) = if K32GetProcessMemoryInfo(me, &mut counters, counters.cb) != 0 {
            (counters.PagefileUsage as u64, counters.WorkingSetSize as u64)
        } else {
            (0, 0)
        };
        [u64::from(handles), gdi, user, commit, working]
    }
}

#[cfg(not(windows))]
fn process_figures() -> [u64; 5] {
    [0; 5]
}

/// The line's text.
fn text(process: [u64; 5], heap_lists: [u64; 3], overlaps: (usize, u64)) -> String {
    let [handles, gdi, user, commit, working] = process;
    let [published, bytes, skipped] = heap_lists;
    format!(
        "  long run: process handles {handles}, GDI objects {gdi}, USER objects {user}; private commit {} MB, working \
         set {} MB; visible descriptor heap lists published {published} ({} KB kept for the run), drops of other heaps \
         that published none {skipped} (XIAOHU_SKIP_UNREGISTERED_HEAP_SNAPSHOT); alias pool overlap pairs told \
         {} (sightings of untold pairs past the cap {})",
        commit >> 20,
        working >> 20,
        bytes.div_ceil(1024),
        overlaps.0,
        overlaps.1,
    )
}

/// The line, at the memory line's pace (it calls this once it is due).
pub(crate) fn line() {
    let text = text(process_figures(), crate::descriptor::shader_heap_lists(), crate::poolheap::overlap_pairs());
    tracing::info!("{text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_long_run_line_names_every_figure_in_its_unit() {
        let line = text([1234, 56, 78, 9 << 30, 3 << 30], [4, 2048, 17], (170, 3));
        assert!(line.contains("process handles 1234, GDI objects 56, USER objects 78;"), "{line}");
        assert!(line.contains("private commit 9216 MB, working set 3072 MB;"), "{line}");
        assert!(line.contains("lists published 4 (2 KB kept for the run)"), "{line}");
        assert!(line.contains("that published none 17"), "{line}");
        assert!(line.contains("overlap pairs told 170 (sightings of untold pairs past the cap 3)"), "{line}");
    }

    #[cfg(windows)]
    #[test]
    fn the_process_figures_come_from_the_system() {
        let [handles, _gdi, _user, commit, working] = process_figures();
        assert!(handles > 0);
        assert!(commit > 0);
        assert!(working > 0);
    }
}
