//! Exact event-texture refill deduplication and unchanged coarse-mip prefix
//! skipping (`XIAOHU_TEX_REFILL_DEDUP` / `VICTORY_TEX_REFILL_DEDUP`).
//!
//! Retains a bounded (64 MiB default, 32 MiB on `< 20 GiB` hosts, immediately
//! dropped under memory pressure) exact raw-byte snapshot per live non-mip-handle
//! event texture (`4 KiB..=8 MiB`, single contiguous run from offset 0).
//!
//! Exactness guarantee:
//! - A refill is skipped only after **exact byte-for-byte comparison** against
//!   the stored raw tiled snapshot (zero hash-collision risk).
//! - Each `Hosted` texture assigns strictly monotonic upload sequence numbers
//!   (`seq = 1, 2, 3, ...`) in queue/submission order. A refill `seq` may skip
//!   or partial-skip ONLY when the cached snapshot's sequence is exactly
//!   `seq - 1`. If an intervening event mutated the destination (`A -> B -> A`)
//!   or ran concurrently on another detile worker before committing, `seq - 1`
//!   does not match and the refill conservatively performs a full upload.
//! - For single-slice 2D multi-mip textures in Xbox tiled/linear layout, coarse
//!   mips occupy the byte prefix `[0 .. layout.bytes_from(mip))` while finer
//!   mips follow after them. When only finer mips change, every coarse mip
//!   whose entire tiled storage lies within the exact byte-identical prefix
//!   `[0 .. first_diff)` is skipped from both CPU detiling and GPU copy.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// Minimum single-run event texture size admitted into the snapshot store (4 KiB).
pub(super) const MIN_SNAPSHOT_BYTES: usize = 4 << 10;
/// Maximum single-run event texture size admitted into the snapshot store (8 MiB).
pub(super) const MAX_SNAPSHOT_BYTES: usize = 8 << 20;
/// Maximum total raw snapshot RAM retained on >= 20 GiB hosts (64 MiB).
pub(super) const DEFAULT_CAP_BYTES: usize = 64 << 20;
/// Maximum total raw snapshot RAM retained on < 20 GiB hosts (32 MiB).
pub(super) const LOW_RAM_CAP_BYTES: usize = 32 << 20;

const COMPARE_CHUNK: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ShapeSig {
    pub(super) base: u32,
    pub(super) held: u32,
    pub(super) size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RefillDecision {
    /// Every tiled byte is provably identical to `seq - 1`; skip upload
    /// allocation, CPU detiling, and GPU `CopyTextureRegion`.
    SkipAll,
    /// The coarse-mip byte prefix `[0 .. first_diff)` is provably identical to
    /// `seq - 1`; detile and upload only the leading `dirty_parts` finer mips
    /// (`dirty_upload_bytes` in upload memory).
    PartialPrefix {
        dirty_parts: usize,
        dirty_upload_bytes: u64,
        first_diff: usize,
    },
    /// Detile and upload all subresources.
    FullUpload {
        record_snapshot: bool,
        out_of_order: bool,
    },
}

/// Returns `None` iff `a == b` byte-for-byte, or `Some(offset)` giving the
/// exact first byte index where `a` and `b` differ (so `a[..offset] == b[..offset]`).
/// Compares in 4 KiB blocks first to maximize SIMD `memcmp` throughput.
pub(super) fn first_mismatch_offset(a: &[u8], b: &[u8]) -> Option<usize> {
    let common = a.len().min(b.len());
    let mut off = 0usize;
    while off + COMPARE_CHUNK <= common {
        let ca = &a[off..off + COMPARE_CHUNK];
        let cb = &b[off..off + COMPARE_CHUNK];
        if ca != cb {
            let rel = ca.iter().zip(cb).position(|(x, y)| x != y).unwrap_or(0);
            return Some(off + rel);
        }
        off += COMPARE_CHUNK;
    }
    if a[off..common] != b[off..common] {
        let rel = a[off..common]
            .iter()
            .zip(&b[off..common])
            .position(|(x, y)| x != y)
            .unwrap_or(0);
        return Some(off + rel);
    }
    if a.len() != b.len() {
        Some(common)
    } else {
        None
    }
}

/// Given the exact byte-identical tiled prefix `[0 .. first_diff)` and each
/// subresource part's tiled byte end (`layout.bytes_from(part.mip)`, ordered
/// finest mip first to coarsest mip last), returns the leading count of dirty
/// parts `1..=part_mip_ends.len()` that must still be detiled and uploaded.
/// Every skipped part `dirty_parts..` has `part_mip_ends[i] <= first_diff`.
pub(super) fn dirty_prefix_parts(first_diff: usize, part_mip_ends: &[u64]) -> usize {
    if part_mip_ends.is_empty() {
        return 0;
    }
    let unchanged_limit = first_diff as u64;
    let mut dirty_parts = part_mip_ends.len();
    while dirty_parts > 1 && part_mip_ends[dirty_parts - 1] <= unchanged_limit {
        dirty_parts -= 1;
    }
    dirty_parts
}

pub(super) fn cap_for_ram(total_phys: u64) -> usize {
    if total_phys > 0 && total_phys < (20 << 30) {
        LOW_RAM_CAP_BYTES
    } else {
        DEFAULT_CAP_BYTES
    }
}

struct SnapshotEntry {
    seq: u64,
    sig: ShapeSig,
    bytes: Vec<u8>,
    last_touch: u64,
}

struct VersionStore {
    cap_bytes: usize,
    total_bytes: usize,
    clock: u64,
    entries: HashMap<u64, SnapshotEntry>,
    lru: VecDeque<(u64, u64)>,
}

impl VersionStore {
    fn new(cap_bytes: usize) -> Self {
        Self {
            cap_bytes,
            total_bytes: 0,
            clock: 0,
            entries: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    fn touch(&mut self, hosted_id: u64) {
        self.clock = self.clock.wrapping_add(1).max(1);
        if let Some(entry) = self.entries.get_mut(&hosted_id) {
            entry.last_touch = self.clock;
            self.lru.push_back((hosted_id, self.clock));
            if self.lru.len() > self.entries.len().saturating_mul(4).saturating_add(256) {
                self.compact_lru();
            }
        }
    }

    fn compact_lru(&mut self) {
        let entries = &self.entries;
        self.lru
            .retain(|&(id, stamp)| entries.get(&id).is_some_and(|e| e.last_touch == stamp));
    }

    fn remove(&mut self, hosted_id: u64) -> bool {
        if let Some(old) = self.entries.remove(&hosted_id) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len());
            true
        } else {
            false
        }
    }

    fn evict_all(&mut self) -> u64 {
        let n = self.entries.len() as u64;
        self.entries.clear();
        self.lru.clear();
        self.total_bytes = 0;
        n
    }

    fn evict_to_fit(&mut self, needed: usize, keep_id: u64) -> u64 {
        let mut evicted = 0u64;
        while self.total_bytes.saturating_add(needed) > self.cap_bytes {
            let Some((cand_id, stamp)) = self.lru.pop_front() else {
                break;
            };
            if cand_id == keep_id {
                continue;
            }
            let is_live = self
                .entries
                .get(&cand_id)
                .is_some_and(|e| e.last_touch == stamp);
            if !is_live {
                continue;
            }
            if let Some(old) = self.entries.remove(&cand_id) {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len());
                evicted += 1;
            }
        }
        evicted
    }

    #[allow(clippy::too_many_arguments)]
    fn plan(
        &mut self,
        hosted_id: u64,
        seq: u64,
        sig: ShapeSig,
        tiled: &[u8],
        readable: bool,
        under_pressure: bool,
        single_slice_multi_mip: bool,
        part_mip_ends: &[u64],
        part_upload_ends: &[u64],
        full_upload_bytes: u64,
    ) -> (RefillDecision, u64) {
        if under_pressure {
            let evicted = self.evict_all();
            return (
                RefillDecision::FullUpload {
                    record_snapshot: false,
                    out_of_order: false,
                },
                evicted,
            );
        }
        if !readable {
            self.remove(hosted_id);
            return (
                RefillDecision::FullUpload {
                    record_snapshot: false,
                    out_of_order: false,
                },
                0,
            );
        }
        if tiled.len() < MIN_SNAPSHOT_BYTES
            || tiled.len() > MAX_SNAPSHOT_BYTES
            || tiled.len() > self.cap_bytes
        {
            self.remove(hosted_id);
            return (
                RefillDecision::FullUpload {
                    record_snapshot: false,
                    out_of_order: false,
                },
                0,
            );
        }
        if seq <= 1 {
            return (
                RefillDecision::FullUpload {
                    record_snapshot: true,
                    out_of_order: false,
                },
                0,
            );
        }

        let Some(entry) = self.entries.get(&hosted_id) else {
            return (
                RefillDecision::FullUpload {
                    record_snapshot: true,
                    out_of_order: false,
                },
                0,
            );
        };
        if entry.sig != sig || entry.bytes.len() != tiled.len() {
            return (
                RefillDecision::FullUpload {
                    record_snapshot: true,
                    out_of_order: false,
                },
                0,
            );
        }
        if entry.seq.saturating_add(1) != seq {
            // An intervening upload (e.g. `A -> B -> A` or concurrent detile
            // worker reordering) has not committed yet, or a newer upload
            // already superseded this one. Never skip or partial-skip.
            return (
                RefillDecision::FullUpload {
                    record_snapshot: true,
                    out_of_order: true,
                },
                0,
            );
        }

        match first_mismatch_offset(&entry.bytes, tiled) {
            None => (RefillDecision::SkipAll, 0),
            Some(first_diff) => {
                if single_slice_multi_mip
                    && part_mip_ends.len() > 1
                    && part_mip_ends.len() == part_upload_ends.len()
                {
                    let dirty_parts = dirty_prefix_parts(first_diff, part_mip_ends);
                    if dirty_parts > 0 && dirty_parts < part_mip_ends.len() {
                        let dirty_upload_bytes = part_upload_ends[..dirty_parts]
                            .iter()
                            .copied()
                            .max()
                            .unwrap_or(0)
                            .min(full_upload_bytes);
                        if dirty_upload_bytes > 0 && dirty_upload_bytes <= full_upload_bytes {
                            return (
                                RefillDecision::PartialPrefix {
                                    dirty_parts,
                                    dirty_upload_bytes,
                                    first_diff,
                                },
                                0,
                            );
                        }
                    }
                }
                (
                    RefillDecision::FullUpload {
                        record_snapshot: true,
                        out_of_order: false,
                    },
                    0,
                )
            }
        }
    }

    fn commit_skip(&mut self, hosted_id: u64, seq: u64) {
        if let Some(entry) = self.entries.get_mut(&hosted_id)
            && entry.seq.saturating_add(1) == seq
        {
            entry.seq = seq;
            self.touch(hosted_id);
        }
    }

    fn commit_partial(
        &mut self,
        hosted_id: u64,
        seq: u64,
        sig: ShapeSig,
        tiled: &[u8],
        first_diff: usize,
    ) -> u64 {
        if let Some(entry) = self.entries.get_mut(&hosted_id)
            && entry.sig == sig
            && entry.bytes.len() == tiled.len()
            && seq > entry.seq
        {
            if first_diff <= tiled.len() {
                entry.bytes[first_diff..].copy_from_slice(&tiled[first_diff..]);
            } else {
                entry.bytes.copy_from_slice(tiled);
            }
            entry.seq = seq;
            self.touch(hosted_id);
            return 0;
        }
        self.commit_full(hosted_id, seq, sig, tiled)
    }

    fn commit_full(&mut self, hosted_id: u64, seq: u64, sig: ShapeSig, tiled: &[u8]) -> u64 {
        if tiled.len() < MIN_SNAPSHOT_BYTES
            || tiled.len() > MAX_SNAPSHOT_BYTES
            || tiled.len() > self.cap_bytes
        {
            self.remove(hosted_id);
            return 0;
        }
        if let Some(existing) = self.entries.get_mut(&hosted_id) {
            if existing.seq >= seq {
                // Never overwrite a newer committed sequence with an older
                // out-of-order worker result.
                return 0;
            }
            if existing.bytes.len() == tiled.len() {
                existing.bytes.copy_from_slice(tiled);
                existing.seq = seq;
                existing.sig = sig;
                self.touch(hosted_id);
                return 0;
            }
            let old_len = existing.bytes.len();
            self.total_bytes = self.total_bytes.saturating_sub(old_len);
            self.entries.remove(&hosted_id);
        }
        let evicted = self.evict_to_fit(tiled.len(), hosted_id);
        if self.total_bytes.saturating_add(tiled.len()) > self.cap_bytes {
            return evicted;
        }
        self.clock = self.clock.wrapping_add(1).max(1);
        let stamp = self.clock;
        self.total_bytes += tiled.len();
        self.entries.insert(
            hosted_id,
            SnapshotEntry {
                seq,
                sig,
                bytes: tiled.to_vec(),
                last_touch: stamp,
            },
        );
        self.lru.push_back((hosted_id, stamp));
        evicted
    }
}

static STORE: OnceLock<Mutex<VersionStore>> = OnceLock::new();

fn store() -> &'static Mutex<VersionStore> {
    STORE.get_or_init(|| {
        let cap = cap_for_ram(super::total_physical_ram());
        Mutex::new(VersionStore::new(cap))
    })
}

static REFILLS_SEEN: AtomicU64 = AtomicU64::new(0);
static EXACT_HITS: AtomicU64 = AtomicU64::new(0);
static PARTIAL_HITS: AtomicU64 = AtomicU64::new(0);
static FULL_MISSES: AtomicU64 = AtomicU64::new(0);
static OUT_OF_ORDER: AtomicU64 = AtomicU64::new(0);
static SAVED_UPLOAD_BYTES: AtomicU64 = AtomicU64::new(0);
static SAVED_COPIES: AtomicU64 = AtomicU64::new(0);
static CAP_EVICTS: AtomicU64 = AtomicU64::new(0);
static PRESSURE_EVICTS: AtomicU64 = AtomicU64::new(0);

pub(super) fn is_size_eligible(size: usize) -> bool {
    (MIN_SNAPSHOT_BYTES..=MAX_SNAPSHOT_BYTES).contains(&size)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn plan(
    hosted_id: u64,
    seq: u64,
    sig: ShapeSig,
    tiled: &[u8],
    readable: bool,
    single_slice_multi_mip: bool,
    part_mip_ends: &[u64],
    part_upload_ends: &[u64],
    full_upload_bytes: u64,
) -> RefillDecision {
    let wm_trim = crate::cardmem::trim_pressure();
    let under_pressure = crate::cardmem::shared_or_commit_tight() || wm_trim;
    let (decision, pressure_evicted) = store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .plan(
            hosted_id,
            seq,
            sig,
            tiled,
            readable,
            under_pressure,
            single_slice_multi_mip,
            part_mip_ends,
            part_upload_ends,
            full_upload_bytes,
        );
    if pressure_evicted > 0 {
        PRESSURE_EVICTS.fetch_add(pressure_evicted, Relaxed);
    }
    if seq > 1 {
        REFILLS_SEEN.fetch_add(1, Relaxed);
        if let RefillDecision::FullUpload { out_of_order, .. } = decision {
            FULL_MISSES.fetch_add(1, Relaxed);
            if out_of_order {
                OUT_OF_ORDER.fetch_add(1, Relaxed);
            }
        }
    }
    decision
}

pub(super) fn commit_skip(hosted_id: u64, seq: u64, saved_bytes: u64, saved_copies: usize) {
    store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .commit_skip(hosted_id, seq);
    EXACT_HITS.fetch_add(1, Relaxed);
    SAVED_UPLOAD_BYTES.fetch_add(saved_bytes, Relaxed);
    SAVED_COPIES.fetch_add(saved_copies as u64, Relaxed);
}

pub(super) fn commit_partial(
    hosted_id: u64,
    seq: u64,
    sig: ShapeSig,
    tiled: &[u8],
    first_diff: usize,
    saved_bytes: u64,
    saved_copies: usize,
) {
    let evicted = store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .commit_partial(hosted_id, seq, sig, tiled, first_diff);
    if evicted > 0 {
        CAP_EVICTS.fetch_add(evicted, Relaxed);
    }
    PARTIAL_HITS.fetch_add(1, Relaxed);
    SAVED_UPLOAD_BYTES.fetch_add(saved_bytes, Relaxed);
    SAVED_COPIES.fetch_add(saved_copies as u64, Relaxed);
}

pub(super) fn commit_full(hosted_id: u64, seq: u64, sig: ShapeSig, tiled: &[u8]) {
    let evicted = store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .commit_full(hosted_id, seq, sig, tiled);
    if evicted > 0 {
        CAP_EVICTS.fetch_add(evicted, Relaxed);
    }
}

pub(super) fn remove(hosted_id: u64) {
    if let Some(s) = STORE.get() {
        s.lock().unwrap_or_else(|e| e.into_inner()).remove(hosted_id);
    }
}

/// Logs one summary line for `XIAOHU_TEX_REFILL_DEDUP` counters and cache
/// residency. Silent when disabled and no counters are non-zero.
pub(crate) fn summary_line(at_exit: bool) {
    let on = crate::perf_flags::tex_refill_dedup();
    let refills_seen = REFILLS_SEEN.load(Relaxed);
    let exact_hits = EXACT_HITS.load(Relaxed);
    let partial_hits = PARTIAL_HITS.load(Relaxed);
    let full_misses = FULL_MISSES.load(Relaxed);
    let out_of_order = OUT_OF_ORDER.load(Relaxed);
    let saved_bytes = SAVED_UPLOAD_BYTES.load(Relaxed);
    let saved_copies = SAVED_COPIES.load(Relaxed);
    let cap_evicts = CAP_EVICTS.load(Relaxed);
    let pressure_evicts = PRESSURE_EVICTS.load(Relaxed);
    if !on
        && refills_seen == 0
        && exact_hits == 0
        && partial_hits == 0
        && full_misses == 0
    {
        return;
    }
    let (cap_bytes, cached_textures, cached_bytes) = if let Some(s) = STORE.get() {
        let g = s.lock().unwrap_or_else(|e| e.into_inner());
        (g.cap_bytes, g.entries.len(), g.total_bytes)
    } else {
        (cap_for_ram(super::total_physical_ram()), 0, 0)
    };
    let tag = if at_exit { "exit" } else { "periodic" };
    tracing::info!(
        when = tag,
        enabled = on,
        cap_mb = cap_bytes >> 20,
        cached_textures,
        cached_mb = format_args!("{:.1}", cached_bytes as f64 / (1024.0 * 1024.0)),
        refills_seen,
        exact_hits,
        partial_hits,
        full_misses,
        out_of_order,
        saved_mb = format_args!("{:.2}", saved_bytes as f64 / (1024.0 * 1024.0)),
        saved_copies,
        cap_evicts,
        pressure_evicts,
        "texture refill dedup summary (XIAOHU_TEX_REFILL_DEDUP)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(size: usize) -> ShapeSig {
        ShapeSig {
            base: 0,
            held: 0,
            size,
        }
    }

    #[test]
    fn first_mismatch_offset_detects_exact_equality_and_single_bit_change() {
        let a = vec![0x5Au8; 16_384];
        let mut b = a.clone();
        assert_eq!(first_mismatch_offset(&a, &b), None);

        // Single bit flip in the very last byte must be caught (exactness, no hash collision).
        b[16_383] ^= 1;
        assert_eq!(first_mismatch_offset(&a, &b), Some(16_383));

        // Single bit flip at offset 0.
        b[0] ^= 0x80;
        assert_eq!(first_mismatch_offset(&a, &b), Some(0));

        // Single bit flip across a 4 KiB chunk boundary.
        let mut c = a.clone();
        c[8195] ^= 0x04;
        assert_eq!(first_mismatch_offset(&a, &c), Some(8195));
    }

    #[test]
    fn dirty_prefix_parts_skips_only_provably_unchanged_coarse_mips() {
        // 4-mip texture: tail mips 2..=3 in [0..4096), mip 1 in [4096..8192), mip 0 in [8192..24576).
        // Ordered finest -> coarsest as in Footprints::parts.
        let ends = [24_576u64, 8_192, 4_096, 4_096];

        // Change inside mip 0 (offset 8192): mips 1, 2, 3 all end <= 8192 -> only mip 0 dirty.
        assert_eq!(dirty_prefix_parts(8_192, &ends), 1);
        assert_eq!(dirty_prefix_parts(9_000, &ends), 1);

        // Change inside mip 1 (offset 4096..8192): tail mips 2, 3 end <= 4096 -> mips 0, 1 dirty.
        assert_eq!(dirty_prefix_parts(4_096, &ends), 2);
        assert_eq!(dirty_prefix_parts(8_191, &ends), 2);

        // Change inside tail block (offset < 4096): all 4 mips dirty.
        assert_eq!(dirty_prefix_parts(4_095, &ends), 4);
        assert_eq!(dirty_prefix_parts(0, &ends), 4);
    }

    #[test]
    fn exact_refill_skips_identical_and_replays_a_to_b_to_a() {
        let mut store = VersionStore::new(1 << 20);
        let id = 42;
        let len = 16_384;
        let a = vec![0x11u8; len];
        let b = vec![0x22u8; len];
        let s = sig(len);

        // seq=1: initial upload never skips.
        assert_eq!(
            store.plan(id, 1, s, &a, true, false, false, &[], &[], 16_384).0,
            RefillDecision::FullUpload {
                record_snapshot: true,
                out_of_order: false,
            }
        );
        store.commit_full(id, 1, s, &a);

        // seq=2 (identical A): provably byte-identical -> SkipAll.
        assert_eq!(
            store.plan(id, 2, s, &a, true, false, false, &[], &[], 16_384).0,
            RefillDecision::SkipAll
        );
        store.commit_skip(id, 2);

        // seq=3 (mutated to B): must upload full B.
        assert_eq!(
            store.plan(id, 3, s, &b, true, false, false, &[], &[], 16_384).0,
            RefillDecision::FullUpload {
                record_snapshot: true,
                out_of_order: false,
            }
        );
        store.commit_full(id, 3, s, &b);

        // seq=4 (restored back to A — A -> B -> A): snapshot holds B, so A MUST upload!
        assert_eq!(
            store.plan(id, 4, s, &a, true, false, false, &[], &[], 16_384).0,
            RefillDecision::FullUpload {
                record_snapshot: true,
                out_of_order: false,
            }
        );
        store.commit_full(id, 4, s, &a);

        // seq=5 (identical A again after restoration): skips cleanly again.
        assert_eq!(
            store.plan(id, 5, s, &a, true, false, false, &[], &[], 16_384).0,
            RefillDecision::SkipAll
        );
    }

    #[test]
    fn out_of_order_worker_interleaving_never_skips_and_never_regresses_snapshot() {
        let mut store = VersionStore::new(1 << 20);
        let id = 7;
        let len = 8_192;
        let a = vec![0xAAu8; len];
        let b = vec![0xBBu8; len];
        let s = sig(len);

        // seq=1 commits A.
        store.commit_full(id, 1, s, &a);

        // Worker 2 runs seq=3 (bytes A) BEFORE worker 1 commits seq=2 (bytes B)!
        // Snapshot has seq=1 != 3 - 1 -> MUST NOT skip (conservatively FullUpload + out_of_order).
        assert_eq!(
            store.plan(id, 3, s, &a, true, false, false, &[], &[], 8_192).0,
            RefillDecision::FullUpload {
                record_snapshot: true,
                out_of_order: true,
            }
        );
        // Worker 2 finishes and commits seq=3 (A).
        store.commit_full(id, 3, s, &a);

        // Worker 1 finishes seq=2 (B) late: must NOT overwrite newer seq=3 snapshot!
        store.commit_full(id, 2, s, &b);

        // seq=4 with bytes A matches the true card state (E1(A) -> E2(B) -> E3(A) => A).
        assert_eq!(
            store.plan(id, 4, s, &a, true, false, false, &[], &[], 8_192).0,
            RefillDecision::SkipAll
        );
    }

    #[test]
    fn partial_mip_prefix_skip_uploads_only_changed_finer_mips() {
        let mut store = VersionStore::new(1 << 20);
        let id = 99;
        let len = 24_576;
        let s = sig(len);
        let mip_ends = [24_576u64, 8_192, 4_096, 4_096];
        let upload_ends = [16_384u64, 20_480, 22_528, 24_576];

        let a = vec![0x33u8; len];
        store.commit_full(id, 1, s, &a);

        // Modify only mip 0 (offset >= 8192); coarse mips 1..=3 unchanged.
        let mut b = a.clone();
        b[12_000] = 0x77;
        assert_eq!(
            store
                .plan(id, 2, s, &b, true, false, true, &mip_ends, &upload_ends, 24_576)
                .0,
            RefillDecision::PartialPrefix {
                dirty_parts: 1,
                dirty_upload_bytes: 16_384,
                first_diff: 12_000,
            }
        );
        store.commit_partial(id, 2, s, &b, 12_000);

        // Refilling B again is now an exact SkipAll (snapshot was updated in place).
        assert_eq!(
            store
                .plan(id, 3, s, &b, true, false, true, &mip_ends, &upload_ends, 24_576)
                .0,
            RefillDecision::SkipAll
        );
        store.commit_skip(id, 3);

        // Modify a byte in the coarse tail (< 4096): falls back to FullUpload.
        let mut c = b.clone();
        c[128] = 0x99;
        assert_eq!(
            store
                .plan(id, 4, s, &c, true, false, true, &mip_ends, &upload_ends, 24_576)
                .0,
            RefillDecision::FullUpload {
                record_snapshot: true,
                out_of_order: false,
            }
        );
    }

    #[test]
    fn bounds_unreadable_lru_cap_and_pressure_eviction_are_enforced() {
        // Cap = 16 KiB: holds at most two 8 KiB textures.
        let mut store = VersionStore::new(16_384);
        let len = 8_192;
        let s = sig(len);
        let bytes = vec![0x42u8; len];

        assert_eq!(store.commit_full(1, 1, s, &bytes), 0);
        assert_eq!(store.commit_full(2, 1, s, &bytes), 0);
        assert_eq!(store.total_bytes, 16_384);

        // Touch texture 1 so texture 2 becomes LRU.
        assert_eq!(
            store.plan(1, 2, s, &bytes, true, false, false, &[], &[], 8_192).0,
            RefillDecision::SkipAll
        );
        store.commit_skip(1, 2);

        // Inserting texture 3 evicts LRU texture 2 (not texture 1).
        assert_eq!(store.commit_full(3, 1, s, &bytes), 1);
        assert_eq!(store.total_bytes, 16_384);
        assert!(store.entries.contains_key(&1));
        assert!(!store.entries.contains_key(&2));
        assert!(store.entries.contains_key(&3));

        // Unreadable pages invalidate existing snapshot and refuse to record.
        assert_eq!(
            store.plan(1, 3, s, &bytes, false, false, false, &[], &[], 8_192).0,
            RefillDecision::FullUpload {
                record_snapshot: false,
                out_of_order: false,
            }
        );
        assert!(!store.entries.contains_key(&1));

        // Memory pressure evicts everything immediately.
        let (dec, evicted) = store.plan(3, 2, s, &bytes, true, true, false, &[], &[], 8_192);
        assert_eq!(
            dec,
            RefillDecision::FullUpload {
                record_snapshot: false,
                out_of_order: false,
            }
        );
        assert_eq!(evicted, 1);
        assert_eq!(store.total_bytes, 0);
        assert!(store.entries.is_empty());

        // Size bounds: < 4 KiB and > 8 MiB are rejected.
        assert!(!is_size_eligible(MIN_SNAPSHOT_BYTES - 1));
        assert!(is_size_eligible(MIN_SNAPSHOT_BYTES));
        assert!(is_size_eligible(MAX_SNAPSHOT_BYTES));
        assert!(!is_size_eligible(MAX_SNAPSHOT_BYTES + 1));

        // Low-RAM cap scales down from 64 MiB to 32 MiB.
        assert_eq!(cap_for_ram(16 << 30), LOW_RAM_CAP_BYTES);
        assert_eq!(cap_for_ram(32 << 30), DEFAULT_CAP_BYTES);
    }
}
