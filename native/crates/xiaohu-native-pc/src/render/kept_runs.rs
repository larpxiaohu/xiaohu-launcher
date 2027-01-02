//! Multi-view descriptor runs of persistent slots, kept from frame to frame ([`crate::engine::parts::KEPT_RUNS`]).
//!
//! When a shader stage binds a non-contiguous run of views, `Recorder::run_many` copies their descriptors from the plain heap into the
//! shader-visible heap (`Views::copy_run`). Per-recorder `copies` caches clear on every frame boundary because ring blocks recycle after
//! `RING_FRAMES` frames, so every recorder re-copies ~1,300 persistent runs per frame.
//!
//! Here a run made entirely of persistent slots (`<= NULL`) gets a fixed-stride place behind the ring's blocks, keyed by `(slot, rev)` for
//! every entry in the run. Persistent writes bracket their heap updates with an odd/even seqlock revision (`Views::rev`), so a cached run is
//! reused only while every slot in the run still holds the exact descriptor version that was copied.
//!
//! Eviction follows the same rule as [`super::kept_views::KeptViews`]: a place may be reused only [`AGE`] frames after its last stamp, and
//! never while frames count by their number alone (`!may_go`). Nobody waits: a full set, an in-flight persistent write, a concurrent version
//! change during copy, or a run containing a ring slot falls back to the ring path unchanged.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release, fence};

use super::apart::Apart;

/// Longest run eligible for the kept-runs cache.
pub(super) const MAX_LEN: usize = 32;
const WAYS: usize = 4;
const SETS_8: usize = 1024;
const SETS_16: usize = 256;
const SETS_32: usize = 128;

const SLOTS_8: u32 = (SETS_8 * WAYS * 8) as u32;
const SLOTS_16: u32 = (SETS_16 * WAYS * 16) as u32;
const SLOTS_32: u32 = (SETS_32 * WAYS * 32) as u32;

/// Total descriptor-heap slots reserved behind the ring blocks (`256 * BLOCK = 65,536`).
pub(super) const SLOTS: u32 = SLOTS_8 + SLOTS_16 + SLOTS_32;
/// Total cached run places across all three size classes (`5,632`).
pub(super) const PLACES: u32 = ((SETS_8 + SETS_16 + SETS_32) * WAYS) as u32;
/// Frames after its last use before a place may be reused for another run.
pub(super) const AGE: u64 = super::views::FRAMES;

const EMPTY: u64 = 0;
const BUSY: u64 = 1;
const FIRST: u64 = 2;

struct Place<const N: usize> {
    state: AtomicU64,
    /// Monotonic odd/even write version (never reset on failed writes) so readers never suffer same-stamp ABA.
    ver: AtomicU64,
    len: AtomicU32,
    key: [AtomicU64; N],
}

impl<const N: usize> Place<N> {
    fn new() -> Self {
        Self { state: AtomicU64::new(EMPTY), ver: AtomicU64::new(0), len: AtomicU32::new(0), key: std::array::from_fn(|_| AtomicU64::new(0)) }
    }
}

enum Lookup {
    Hit(u32),
    Made(u32),
    Full,
    Failed,
}

struct Class<const N: usize> {
    first: u32,
    sets: usize,
    places: Box<[Place<N>]>,
}

impl<const N: usize> Class<N> {
    fn new(first: u32, sets: usize) -> Self {
        let places = (0..sets * WAYS).map(|_| Place::new()).collect();
        Self { first, sets, places }
    }

    #[inline]
    fn hash(key: &[u64]) -> u64 {
        let mut h = (key.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        for &word in key {
            h = (h ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            h ^= h >> 32;
        }
        h
    }

    fn slot(&self, key: &[u64], now: u64, may_go: bool, write: impl FnOnce(u32) -> bool) -> Lookup {
        debug_assert!(!key.is_empty() && key.len() <= N);
        let stamp = now + FIRST;
        let from = (Self::hash(key) >> 32) as usize % self.sets * WAYS;
        let mut oldest: Option<(u64, usize)> = None;
        for at in from..from + WAYS {
            let p = &self.places[at];
            loop {
                let v1 = p.ver.load(Acquire);
                let was = p.state.load(Acquire);
                if v1 & 1 != 0
                    || was < FIRST
                    || p.len.load(Relaxed) as usize != key.len()
                    || p.key[..key.len()].iter().zip(key).any(|(a, b)| a.load(Relaxed) != *b)
                {
                    if was != BUSY && v1 & 1 == 0 && oldest.is_none_or(|(least, _)| was < least) {
                        oldest = Some((was, at));
                    }
                    break;
                }
                fence(Acquire);
                if p.ver.load(Acquire) != v1 {
                    continue;
                }
                let same = if was >= stamp {
                    p.state.load(Acquire) == was && p.ver.load(Acquire) == v1
                } else {
                    p.state.compare_exchange(was, stamp, AcqRel, Relaxed).is_ok() && p.ver.load(Acquire) == v1
                };
                if same {
                    return Lookup::Hit(self.first + (at * N) as u32);
                }
            }
        }
        let free = oldest.filter(|&(was, _)| was == EMPTY || may_go && was.saturating_add(AGE) <= stamp);
        let Some((_, at)) = free.filter(|&(was, at)| self.places[at].state.compare_exchange(was, BUSY, AcqRel, Relaxed).is_ok()) else {
            return Lookup::Full;
        };
        let p = &self.places[at];
        p.ver.fetch_add(1, AcqRel);
        p.len.store(key.len() as u32, Relaxed);
        p.key[..key.len()].iter().zip(key).for_each(|(to, &word)| to.store(word, Relaxed));
        let first_slot = self.first + (at * N) as u32;
        let there = write(first_slot);
        p.ver.fetch_add(1, Release);
        // Locked exchange flushes descriptor writes before any other thread can observe `stamp`.
        p.state.swap(if there { stamp } else { EMPTY }, AcqRel);
        if there { Lookup::Made(first_slot) } else { Lookup::Failed }
    }

    fn in_use(&self) -> usize {
        self.places.iter().filter(|p| p.state.load(Relaxed) >= FIRST).count()
    }
}

pub(super) struct KeptRuns {
    c8: Class<8>,
    c16: Class<16>,
    c32: Class<32>,
    found: Apart,
    made: Apart,
    full: Apart,
    failed: Apart,
    busy: Apart,
    left: Apart,
}

impl KeptRuns {
    pub(super) fn new(first: u32) -> Self {
        Self {
            c8: Class::new(first, SETS_8),
            c16: Class::new(first + SLOTS_8, SETS_16),
            c32: Class::new(first + SLOTS_8 + SLOTS_16, SETS_32),
            found: Apart::default(),
            made: Apart::default(),
            full: Apart::default(),
            failed: Apart::default(),
            busy: Apart::default(),
            left: Apart::default(),
        }
    }

    /// Returns `Some((first_slot, hit))` where `hit` is `true` if the run was already present and `false` if `write` populated it.
    pub(super) fn slot(&self, key: &[u64], now: u64, may_go: bool, write: impl FnOnce(u32) -> bool) -> Option<(u32, bool)> {
        let res = match key.len() {
            1..=8 => self.c8.slot(key, now, may_go, write),
            9..=16 => self.c16.slot(key, now, may_go, write),
            17..=MAX_LEN => self.c32.slot(key, now, may_go, write),
            _ => {
                self.left.fetch_add(1, Relaxed);
                return None;
            }
        };
        match res {
            Lookup::Hit(slot) => {
                self.found.fetch_add(1, Relaxed);
                Some((slot, true))
            }
            Lookup::Made(slot) => {
                self.made.fetch_add(1, Relaxed);
                Some((slot, false))
            }
            Lookup::Full => {
                self.full.fetch_add(1, Relaxed);
                None
            }
            Lookup::Failed => {
                self.failed.fetch_add(1, Relaxed);
                None
            }
        }
    }

    /// A persistent slot in the run was mid-update (odd revision), so the run bypassed the cache.
    #[inline]
    pub(super) fn note_busy(&self) {
        self.busy.fetch_add(1, Relaxed);
    }

    /// A run was ineligible (contained a ring/transient slot or exceeded [`MAX_LEN`]).
    #[inline]
    pub(super) fn note_left(&self) {
        self.left.fetch_add(1, Relaxed);
    }

    pub(super) fn line(&self) -> String {
        let [found, made, full, failed, busy, left] = [&self.found, &self.made, &self.full, &self.failed, &self.busy, &self.left].map(|n| n.load(Relaxed));
        let in_use = self.c8.in_use() + self.c16.in_use() + self.c32.in_use();
        format!(
            "; runs of views kept from frame to frame: {found} found, {made} made, {full} without a place, {failed} changed while copied, {busy} changing, {left} not kept; {in_use} of {PLACES} places have one"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(slot: u32, rev: u32) -> u64 {
        u64::from(slot) | u64::from(rev) << 32
    }

    #[test]
    fn kept_run_hits_across_frames_and_misses_when_a_version_changes() {
        let first = 700_000;
        let runs = KeptRuns::new(first);
        let k_small = [pack(10, 2), pack(42, 4), pack(99, 2)];
        let k_mid: Vec<u64> = (0..12u32).map(|i| pack(100 + i * 3, 2)).collect();
        let k_big: Vec<u64> = (0..24u32).map(|i| pack(500 + i * 5, 2)).collect();

        for (key, lo, hi) in [
            (&k_small[..], first, first + SLOTS_8),
            (&k_mid[..], first + SLOTS_8, first + SLOTS_8 + SLOTS_16),
            (&k_big[..], first + SLOTS_8 + SLOTS_16, first + SLOTS),
        ] {
            let mut writes = 0;
            let (slot, hit) = runs.slot(key, 0, true, |_| {
                writes += 1;
                true
            }).expect("installed");
            assert!(!hit && writes == 1 && (lo..hi).contains(&slot));
            // Same key on a later frame hits without copying again.
            let (again, hit2) = runs.slot(key, 2, true, |_| {
                writes += 1;
                true
            }).expect("hit");
            assert!(hit2 && again == slot && writes == 1);
            // Changing one slot's revision misses and allocates a fresh slot range.
            let mut bumped = key.to_vec();
            bumped[0] = pack(bumped[0] as u32, ((bumped[0] >> 32) as u32) + 2);
            let (next, hit3) = runs.slot(&bumped, 2, true, |_| {
                writes += 1;
                true
            }).expect("new version");
            assert!(!hit3 && next != slot && writes == 2 && (lo..hi).contains(&next));
        }

        // A failed post-check (`write` returns false) discards the entry without leaking its place.
        let fail_key = [pack(77, 2), pack(88, 2)];
        assert_eq!(runs.slot(&fail_key, 3, true, |_| false), None);
        assert_eq!(runs.failed.load(Relaxed), 1);
        let (_, hit) = runs.slot(&fail_key, 3, true, |_| true).expect("retries cleanly");
        assert!(!hit);
    }

    #[test]
    fn places_evict_only_after_age_and_never_while_hanging() {
        let class: Class<8> = Class::new(1000, 1);
        let keys: Vec<[u64; 2]> = (0..6u32).map(|i| [pack(i + 1, 2), pack(i + 100, 2)]).collect();
        let mut slots = Vec::new();
        for key in &keys[..WAYS] {
            match class.slot(key, 10, true, |_| true) {
                Lookup::Made(s) => slots.push(s),
                _ => panic!("expected Made"),
            }
        }
        // Set is full while entries are younger than `AGE`.
        assert!(matches!(class.slot(&keys[4], 10 + AGE - 1, true, |_| true), Lookup::Full));
        // Even past `AGE`, hanging (`may_go = false`) forbids eviction.
        assert!(matches!(class.slot(&keys[4], 10 + AGE + 20, false, |_| true), Lookup::Full));
        // Touch the first 3 entries at frame 10 + AGE - 1 so only entry 3 is old enough to evict.
        for key in &keys[..3] {
            assert!(matches!(class.slot(key, 10 + AGE - 1, true, |_| true), Lookup::Hit(_)));
        }
        match class.slot(&keys[4], 10 + AGE, true, |_| true) {
            Lookup::Made(s) => assert_eq!(s, slots[3], "oldest untouched way should be evicted"),
            _ => panic!("expected eviction of oldest way"),
        }
        // Entry 5 still cannot evict the 3 freshly stamped ways or entry 4.
        assert!(matches!(class.slot(&keys[5], 10 + AGE, true, |_| true), Lookup::Full));
    }

    #[test]
    fn slot_ranges_fit_reserved_blocks_without_overlap() {
        assert_eq!(SLOTS, 256 * super::super::views::BLOCK);
        let runs = KeptRuns::new(700_000);
        assert_eq!(runs.c8.first + SLOTS_8, runs.c16.first);
        assert_eq!(runs.c16.first + SLOTS_16, runs.c32.first);
        assert_eq!(runs.c32.first + SLOTS_32, 700_000 + SLOTS);
        assert_eq!(runs.slot(&[pack(1, 2); MAX_LEN + 1], 0, true, |_| true), None);
        assert_eq!(runs.left.load(Relaxed), 1);
    }
}
