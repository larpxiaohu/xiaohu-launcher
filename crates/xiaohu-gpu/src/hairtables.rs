//! Opt-in recording-time snapshotting of hair colour lookup table uploads
//! (`XIAOHU_HAIR_TABLE_SNAPSHOT`, alias `VICTORY_HAIR_TABLE_SNAPSHOT`, default OFF).
//!
//! Each frame the title populates two small colour-table textures from a staging
//! buffer whose rows can be overwritten before command-list submission (most
//! visible at 30 FPS as grey hair flashes). When enabled, the hair resolve
//! compute dispatches (`CS_ResolveToGBufferTiled_0..7`) record the two bound
//! texture objects at root table 0 offsets `31 * 32` and `32 * 32`, and
//! subsequent buffer-to-texture footprint copies into either texture are
//! snapshotted on the recording thread before the source rows are reused.

use std::sync::Mutex;
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

use crate::descriptor::View;

/// Compute shader hashes for `CS_ResolveToGBufferTiled_0` through `_7`.
const RESOLVE_HASHES: [&str; 8] = [
    "1c8165626a581de4",
    "0ccc14877cbec21e",
    "a83a0864ccef9b67",
    "738350c1a01b713a",
    "d240837d597ce9d1",
    "f7fecc64e2b98ed5",
    "0c0380d9ec648626",
    "54bcc8478432ba15",
];

/// Byte offsets within compute root descriptor table 0 for the two hair colour
/// lookup table SRVs.
pub(crate) const VIEWS_AT: [u64; 2] = [31 * 32, 32 * 32];

/// Lock-free recording-path lookup paired with a generation counter and mutex
/// so `forget()` from `Resource::drop` can never be overwritten by an older
/// descriptor lookup that started just before the texture was released.
struct TrackedTables {
    slots: [AtomicUsize; 2],
    forgets: AtomicU64,
    lock: Mutex<()>,
}

static TABLES: TrackedTables = TrackedTables::new();
static SNAPSHOT_COUNT: AtomicU64 = AtomicU64::new(0);

impl TrackedTables {
    const fn new() -> Self {
        Self {
            slots: [const { AtomicUsize::new(0) }; 2],
            forgets: AtomicU64::new(0),
            lock: Mutex::new(()),
        }
    }

    #[cfg(test)]
    fn note(&self, views: [Option<View>; 2]) {
        self.note_with(|| views.clone());
    }

    fn note_with(&self, mut read_views: impl FnMut() -> [Option<View>; 2]) {
        for _ in 0..2 {
            let before = self.forgets.load(Acquire);
            let views = read_views();
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.forgets.load(Acquire) != before {
                continue;
            }
            for (slot, view) in self.slots.iter().zip(views) {
                if let Some(View::Shader(resource, _)) = view {
                    slot.store(resource, Release);
                }
            }
            return;
        }
    }

    #[inline]
    fn holds(&self, resource: usize) -> bool {
        resource != 0 && self.slots.iter().any(|s| s.load(Relaxed) == resource)
    }

    fn forget(&self, resource: usize) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.forgets.fetch_add(1, Release);
        for slot in &self.slots {
            if slot.load(Relaxed) == resource {
                slot.store(0, Release);
            }
        }
    }
}

/// Returns `true` if `hash` is one of the eight tiled hair-resolve compute shaders.
pub(crate) fn is_hair_resolve(hash: &str) -> bool {
    RESOLVE_HASHES.iter().any(|&h| h.eq_ignore_ascii_case(hash))
}

/// Updates the tracked hair colour table textures when `XIAOHU_HAIR_TABLE_SNAPSHOT=1`.
pub(crate) fn note_with(read_views: impl FnMut() -> [Option<View>; 2]) {
    if !crate::perf_flags::hair_table_snapshot() {
        return;
    }
    TABLES.note_with(read_views);
}

/// Clears `resource` from the tracked slots when the title releases it.
#[inline]
pub(crate) fn forget(resource: usize) {
    if !crate::perf_flags::hair_table_snapshot() {
        return;
    }
    if resource != 0 && TABLES.holds(resource) {
        TABLES.forget(resource);
    }
}

/// Returns `true` if a copy into `resource` (when `dst_is_footprint == false`)
/// targets a tracked hair colour table and `XIAOHU_HAIR_TABLE_SNAPSHOT=1`.
#[inline]
pub(crate) fn should_snapshot(dst_is_footprint: bool, resource: usize) -> bool {
    if dst_is_footprint || !crate::perf_flags::hair_table_snapshot() {
        return false;
    }
    let hit = TABLES.holds(resource);
    if hit {
        let count = SNAPSHOT_COUNT.fetch_add(1, Relaxed) + 1;
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| {
            tracing::info!(
                snapshots = count,
                "XIAOHU_HAIR_TABLE_SNAPSHOT=1: snapshotting hair colour table uploads at recording"
            );
        });
    }
    hit
}

/// When the bytes of a footprint copy are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fill {
    /// Those kept when the title made the call.
    Snapshot,
    /// Title memory, now.
    Now,
    /// Title memory, when the list is submitted (every other copy).
    AtSubmission,
}

/// `kept`: the call's bytes were kept as it was made. `tracked`: the copy goes
/// into a hair colour table. `written`: a step before it on its list, or a
/// submission still on the card, may write the source; its bytes are then not
/// there yet, and what was kept is what the title had there before.
pub(crate) fn fill(kept: bool, tracked: impl FnOnce() -> bool, written: impl FnOnce() -> bool) -> Fill {
    if !(kept || tracked()) || written() {
        Fill::AtSubmission
    } else if kept {
        Fill::Snapshot
    } else {
        Fill::Now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_still_to_be_written_is_read_at_submission() {
        assert_eq!(fill(true, || unreachable!(), || false), Fill::Snapshot);
        assert_eq!(fill(false, || true, || false), Fill::Now);
        assert_eq!(fill(true, || unreachable!(), || true), Fill::AtSubmission);
        assert_eq!(fill(false, || true, || true), Fill::AtSubmission);
        // Any other copy asks nothing about its source.
        assert_eq!(fill(false, || false, || unreachable!()), Fill::AtSubmission);
    }

    #[test]
    fn resolves_all_eight_hair_hashes_only() {
        for hash in RESOLVE_HASHES {
            assert!(is_hair_resolve(hash), "{hash}");
        }
        assert!(!is_hair_resolve("9a33a94e28209a2f"));
        assert!(!is_hair_resolve("1c81"));
        assert!(!is_hair_resolve(""));
    }

    #[test]
    fn tracked_tables_note_hold_and_forget() {
        let tables = TrackedTables::new();
        assert!(!tables.holds(0) && !tables.holds(0x100));
        tables.note([Some(View::Shader(0x100, None)), Some(View::Shader(0x200, None))]);
        assert!(tables.holds(0x100) && tables.holds(0x200) && !tables.holds(0x300));
        tables.note([None, Some(View::Constant(0x300, 256))]);
        assert!(tables.holds(0x100) && tables.holds(0x200) && !tables.holds(0x300));
        tables.forget(0x100);
        assert!(!tables.holds(0x100) && tables.holds(0x200));
        tables.forget(0x999);
        assert!(tables.holds(0x200));
    }

    #[test]
    fn concurrent_forget_blocks_stale_publication() {
        let tables = TrackedTables::new();
        let mut first = true;
        let mut calls = 0;
        tables.note_with(|| {
            calls += 1;
            if first {
                first = false;
                tables.forget(0x500);
                [Some(View::Shader(0x500, None)), Some(View::Shader(0x600, None))]
            } else {
                [None, Some(View::Shader(0x600, None))]
            }
        });
        assert_eq!(calls, 2);
        assert!(!tables.holds(0x500));
        assert!(tables.holds(0x600));
    }
}
