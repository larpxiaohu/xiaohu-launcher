//! The room the title keeps its ray-tracing structures in. The title picks its
//! size by the quality of its ray tracing: 500 MB on a Series X, but 250 MB on
//! a Series S and at the lowest quality. When it is full the title leaves
//! structures out, other ones from frame to frame, and what they stand for is
//! missing for the rays: a building that comes and goes in a reflection.
//!
//! The room is the layer's reserved buffer (`xiaohu_gpu::rt`, `Block`): only the
//! tiles structures lie in take memory of the card, so a larger one costs what
//! is put into it.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use xiaohu_game::hooks::StructureRoom;

/// What a Series X has at every quality but the lowest and the highest.
const SERIES_X_ROOM: u64 = 500 << 20;

/// The title's choice of the sizes, as it was.
static CHOOSE: AtomicUsize = AtomicUsize::new(0);
/// Where the title keeps the size of the room (bytes, a qword).
static BYTES_AT: AtomicUsize = AtomicUsize::new(0);
/// Where the title counts the structures it found no room for (two qwords).
static FAILURES_AT: AtomicUsize = AtomicUsize::new(0);

/// `XIAOHU_BVH_FULL_ROOM` (alias `VICTORY_BVH_FULL_ROOM`, default off): never
/// less room than a Series X has.
fn full_room() -> bool {
    xiaohu_core::switch::on_either("XIAOHU_BVH_FULL_ROOM", "VICTORY_BVH_FULL_ROOM")
}

/// The room for structures where the title picked `title` bytes.
fn room(title: u64, full: bool) -> u64 {
    if full { title.max(SERIES_X_ROOM) } else { title }
}

/// In place of the title's choice of the sizes for a quality: its own choice,
/// then the size of the room made larger where asked.
extern "system" fn choose(quality: u32) -> u64 {
    // SAFETY: the function as it was, which takes the quality; its `rax` is passed back.
    let original: extern "system" fn(u32) -> u64 = unsafe { std::mem::transmute(CHOOSE.load(Ordering::Acquire)) };
    let answer = original(quality);
    let at = BYTES_AT.load(Ordering::Acquire) as *mut u64;
    // SAFETY: the title's own aligned global, which the function just wrote on this thread.
    let title = unsafe { at.read_volatile() };
    let bytes = room(title, full_room());
    if bytes != title {
        // SAFETY: as above.
        unsafe { at.write_volatile(bytes) };
    }
    tracing::info!(
        quality,
        title_mb = title >> 20,
        mb = bytes >> 20,
        "ray tracing: the room for the title's structures (XIAOHU_BVH_FULL_ROOM=1: never less than on a Series X)"
    );
    answer
}

/// Whether `now` structures without room are worth a line after `told`: the
/// first, then each time their number has doubled.
fn worth_telling(told: u64, now: u64) -> bool {
    now != 0 && now >= told.saturating_mul(2).max(1)
}

/// With each report: says when the title found no room for structures.
fn report() {
    static TOLD: AtomicU64 = AtomicU64::new(0);
    let at = FAILURES_AT.load(Ordering::Acquire) as *const u64;
    if at.is_null() {
        return;
    }
    // SAFETY: two aligned qwords among the title's globals, in the mapped image. The title
    // counts in one and copies it into the other, so the larger one is the count.
    let failed = unsafe { at.read_volatile().max(at.add(1).read_volatile()) };
    if !worth_telling(TOLD.load(Ordering::Relaxed), failed) {
        return;
    }
    TOLD.store(failed, Ordering::Relaxed);
    // SAFETY: as in `choose`; `install` set it before this could run.
    let bytes = unsafe { (BYTES_AT.load(Ordering::Acquire) as *const u64).read_volatile() };
    tracing::info!(
        failed,
        room_mb = bytes >> 20,
        "ray tracing: the title found no room for {failed} structures since the start; what they stand for is missing in \
         reflections and shadows of rays (XIAOHU_BVH_FULL_ROOM=1 gives it a Series X's room)"
    );
}

/// Places the detour in the image at `base` and starts the count's line;
/// `failures`: the offset of the title's counts. Only with host ray tracing,
/// before the title runs.
pub fn install(sizes: &StructureRoom, failures: Option<usize>, base: usize) {
    let f = sizes.choose;
    BYTES_AT.store(base + sizes.bytes, Ordering::Release);
    // SAFETY: the table is for this exact image (its hash), mapped at `base`; the detour compares
    // the entry's bytes, and no title code runs yet.
    match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, choose as *const () as usize, &CHOOSE) } {
        Ok(()) => tracing::debug!("hook: the sizes of the title's structure memory at title+{:#x}", f.rva),
        Err(e) => tracing::warn!("hook: the sizes of the title's structure memory at title+{:#x} not placed: {e}", f.rva),
    }
    if let Some(rva) = failures {
        FAILURES_AT.store(base + rva, Ordering::Release);
        xiaohu_gpu::on_every_report(report);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn a_small_room_grows_to_a_series_x_s_only_when_asked_and_a_larger_one_stays() {
        for title in [250 * MB, 500 * MB, 700 * MB] {
            assert_eq!(room(title, false), title);
        }
        assert_eq!(room(250 * MB, true), 500 * MB);
        assert_eq!(room(500 * MB, true), 500 * MB);
        assert_eq!(room(700 * MB, true), 700 * MB);
    }

    #[test]
    fn structures_without_room_are_told_at_the_first_and_at_each_doubling() {
        assert!(!worth_telling(0, 0));
        assert!(worth_telling(0, 1));
        assert!(!worth_telling(1, 1));
        assert!(worth_telling(1, 2));
        assert!(!worth_telling(100, 199));
        assert!(worth_telling(100, 200));
    }

    #[test]
    fn the_choice_s_entry_can_be_moved() {
        for sizes in [xiaohu_game::KNOWN_BUILDS[0].blake3].into_iter().filter_map(xiaohu_game::hooks::hooks).filter_map(|h| h.bvh_sizes) {
            assert!((5..=19).contains(&sizes.choose.entry.len()));
            assert!(sizes.choose.rip_relative.is_empty());
            assert_eq!(sizes.bytes % 8, 0);
        }
    }
}
