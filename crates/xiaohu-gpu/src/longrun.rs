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
fn text(process: [u64; 5], heap_lists: [u64; 3], overlaps: Option<(usize, u64)>) -> String {
    let [handles, gdi, user, commit, working] = process;
    let [published, bytes, skipped] = heap_lists;
    let overlaps = overlaps.map_or_else(
        || "not followed (XIAOHU_POOL_OVERLAP_CHECK)".to_owned(),
        |(told, untold)| format!("told {told} (sightings of untold pairs past the cap {untold})"),
    );
    format!(
        "  long run: process handles {handles}, GDI objects {gdi}, USER objects {user}; private commit {} MB, working \
         set {} MB; visible descriptor heap lists published {published} ({} KB kept for the run), drops of other heaps \
         that published none {skipped} (XIAOHU_SKIP_UNREGISTERED_HEAP_SNAPSHOT); alias pool overlap pairs \
         {overlaps}",
        commit >> 20,
        working >> 20,
        bytes.div_ceil(1024),
    )
}

/// What the second line says, in bytes unless a count.
struct Pools {
    /// The layer's pools on the card, largest first, and in the PC's memory.
    card: Vec<(&'static str, u64)>,
    pc: u64,
    /// Of the streamed textures, those kept after the title let go of them.
    kept: u64,
    /// Free space of the layer's heaps on the card, and of it the streamed
    /// textures'.
    free: [u64; 2],
    /// The system's count of the card's memory in use, 0 where not known.
    used: u64,
    /// `crate::pieces::held`.
    geometry: [u64; 3],
    /// `crate::host::scratch_bytes`.
    scratch: [u64; 3],
    /// `crate::allocators::alive`.
    allocators: [u64; 2],
    /// `crate::list::spare_states`.
    states: u64,
}

/// The second line's text: the pools, so that a log without
/// `XIAOHU_HOSTMEM_LOG=1`, and before the card is over its budget, says which
/// of them grows.
fn pools_text(p: &Pools) -> String {
    let mb = |b: u64| b >> 20;
    let named: u64 = p.card.iter().map(|&(_, b)| b).sum::<u64>() + p.free[0];
    let pools = p.card.iter().map(|&(name, b)| format!("{name} {}", mb(b))).collect::<Vec<_>>().join(", ");
    let unnamed = match p.used {
        0 => "not known".to_owned(),
        used => format!("{}", (used as i64 - named as i64) >> 20),
    };
    format!(
        "  long run, MB by pool: on the card {}: {pools}; of the streamed textures kept unused {}; free in the layer's heaps \
         {} (the streamed textures' {}); named by no pool {unnamed}; in the PC's memory {}; geometry: pieces hold {} of {} \
         large buffers, {} of them whole; list scratch {}, spare {}, let go idle so far {}; command allocators {} alive, {} \
         free; spare draw states {}",
        mb(named),
        mb(p.kept),
        mb(p.free[0]),
        mb(p.free[1]),
        mb(p.pc),
        mb(p.geometry[0]),
        p.geometry[1],
        p.geometry[2],
        mb(p.scratch[0]),
        mb(p.scratch[1]),
        mb(p.scratch[2]),
        p.allocators[0],
        p.allocators[1],
        p.states,
    )
}

fn pools() -> Pools {
    use crate::hostmem::Place;
    let account = crate::hostmem::now();
    Pools {
        card: account.largest(Place::Card).into_iter().map(|(pool, bytes)| (pool.name(), bytes)).collect(),
        pc: account.total(Place::Pc),
        // Not under the handles' lock, which storage threads hold too: this
        // runs on the presenting thread.
        kept: crate::mips::kept_bytes_atomic(),
        free: [account.free[Place::Card as usize], account.streamed_free],
        used: crate::cardmem::last_figures().map_or(0, |f| f.used),
        geometry: crate::pieces::held(),
        scratch: crate::host::scratch_bytes(),
        allocators: crate::allocators::alive(),
        states: crate::list::spare_states(),
    }
}

/// The lines, at the memory line's pace (it calls this once it is due).
pub(crate) fn line() {
    crate::cardclock::start();
    let text = text(process_figures(), crate::descriptor::shader_heap_lists(), crate::poolheap::overlap_pairs());
    tracing::info!("{text}");
    tracing::info!("{}", pools_text(&pools()));
    for text in [crate::ontouch::line(), crate::pager::warm_age_line()].into_iter().flatten() {
        tracing::info!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_long_run_line_names_every_figure_in_its_unit() {
        let line = text([1234, 56, 78, 9 << 30, 3 << 30], [4, 2048, 17], Some((170, 3)));
        assert!(line.contains("process handles 1234, GDI objects 56, USER objects 78;"), "{line}");
        assert!(line.contains("private commit 9216 MB, working set 3072 MB;"), "{line}");
        assert!(line.contains("lists published 4 (2 KB kept for the run)"), "{line}");
        assert!(line.contains("that published none 17"), "{line}");
        assert!(line.contains("overlap pairs told 170 (sightings of untold pairs past the cap 3)"), "{line}");
        let line = text([0; 5], [0; 3], None);
        assert!(line.ends_with("overlap pairs not followed (XIAOHU_POOL_OVERLAP_CHECK)"), "{line}");
    }

    #[test]
    fn the_pool_line_adds_up_and_names_what_no_pool_holds() {
        const MB: u64 = 1 << 20;
        let mut p = Pools {
            card: vec![("texture objects", 2903 * MB), ("streamed textures", 1421 * MB), ("geometry pieces", 1280 * MB)],
            pc: 447 * MB,
            kept: 12 * MB,
            free: [1087 * MB, 690 * MB],
            used: 7000 * MB,
            geometry: [870 * MB, 5, 5],
            scratch: [120 * MB, 90 * MB, 3 * MB],
            allocators: [210, 40],
            states: 77,
        };
        let line = pools_text(&p);
        assert!(line.contains("on the card 6691: texture objects 2903, streamed textures 1421, geometry pieces 1280;"), "{line}");
        assert!(line.contains("kept unused 12; free in the layer's heaps 1087 (the streamed textures' 690);"), "{line}");
        assert!(line.contains("named by no pool 309; in the PC's memory 447;"), "{line}");
        assert!(line.contains("pieces hold 870 of 5 large buffers, 5 of them whole;"), "{line}");
        assert!(line.contains("list scratch 120, spare 90, let go idle so far 3;"), "{line}");
        assert!(line.contains("command allocators 210 alive, 40 free; spare draw states 77"), "{line}");
        p.used = 0;
        assert!(pools_text(&p).contains("named by no pool not known;"));
    }

    #[test]
    fn the_pool_line_does_not_wait_for_the_texture_lock() {
        crate::mips::test_with_lock_held(|| {
            let (done, waits) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                pools();
                let _ = done.send(());
            });
            waits.recv_timeout(std::time::Duration::from_secs(20)).expect("the line waited for the texture lock");
        });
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
