//! Content-addressed interning of immutable descriptor-table word payloads
//! (`XIAOHU_TABLE_WORD_INTERN`, default OFF).
//!
//! When a command list builds a descriptor table's `u32` slot-word list
//! (`State::stand` in `draw.rs`), repeated builds of identical `8..=1024`-word
//! payloads across lists and frames normally allocate fresh bytes in each
//! `HostList`'s upload scratch chunk and copy the same words into write-combined
//! memory again.
//!
//! With `XIAOHU_TABLE_WORD_INTERN=1`, eligible word slices are interned into a
//! single append-only 4 MiB GPU upload page behind a non-blocking `try_lock`:
//! - If another recording thread holds the lock, `intern_for_list` returns
//!   `None` immediately so recording threads never block each other, and the
//!   caller falls back seamlessly to per-list scratch.
//! - Every lookup compares against a CPU-cacheable shadow mirror (`Vec<u32>`)
//!   rather than reading back from write-combined GPU upload memory.
//! - Once written into the page, a range `[offset .. offset + len * 4]` is
//!   never mutated for the lifetime of that `ID3D12Resource`.
//! - The first time a `draw::State` binds a resident page on a `HostList`, it
//!   receives one `ID3D12Resource` clone to keep in `State::held` until GPU
//!   completion; subsequent hits on the same list return `buffer: None` (zero
//!   COM `AddRef`/`Release` traffic).
//! - On VRAM pressure (`host::trim_spare_scratch`), [`trim`] releases the
//!   global reference to the page; any in-flight command list retains its own
//!   COM reference in `State::held` until its fence lands.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

/// Shortest table word slice eligible for resident interning (32 bytes).
pub(crate) const MIN_WORDS: usize = 8;
/// Longest table word slice eligible for resident interning (4 KiB).
pub(crate) const MAX_WORDS: usize = 1024;
/// Size of the single append-only resident upload page (4 MiB = 1,048,576 words).
pub(crate) const PAGE_BYTES: u64 = 4 << 20;
const PAGE_WORDS: usize = (PAGE_BYTES / 4) as usize;

/// Fast 64-bit content hash over a `u32` word slice.
#[inline]
pub(crate) fn hash_words(words: &[u32]) -> u64 {
    let mut h = (words.len() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xBF58_476D_1CE4_E5B9;
    let mut chunks = words.chunks_exact(2);
    for pair in &mut chunks {
        let v = u64::from(pair[0]) | (u64::from(pair[1]) << 32);
        h ^= v.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h = h.rotate_left(27).wrapping_mul(0x94D0_49BB_1331_11EB);
    }
    if let Some(&tail) = chunks.remainder().first() {
        h ^= u64::from(tail).wrapping_mul(0x94D0_49BB_1331_11EB);
        h = h.rotate_left(31).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^ (h >> 31)
}

#[derive(Clone, Copy)]
struct InternEntry {
    word_offset: u32,
    word_len: u16,
    next: u32,
}

/// Content-addressed append-only word intern table with a CPU-cacheable shadow
/// mirror for exact equality checks (never reads from write-combined memory).
pub(crate) struct InternStore {
    capacity_words: usize,
    shadow: Vec<u32>,
    entries: Vec<InternEntry>,
    heads: crate::host::FastMap<u64, u32>,
    hits: u64,
    misses: u64,
    full_misses: u64,
}

impl InternStore {
    pub(crate) fn new(capacity_words: usize) -> Self {
        Self {
            capacity_words,
            shadow: Vec::new(),
            entries: Vec::new(),
            heads: crate::host::FastMap::default(),
            hits: 0,
            misses: 0,
            full_misses: 0,
        }
    }

    #[inline]
    pub(crate) fn intern_with(
        &mut self,
        words: &[u32],
        write_gpu: impl FnOnce(usize, &[u32]),
    ) -> Option<u64> {
        if words.len() < MIN_WORDS || words.len() > MAX_WORDS {
            return None;
        }
        let hash = hash_words(words);
        self.intern_with_hash(hash, words, write_gpu)
    }

    fn intern_with_hash(
        &mut self,
        hash: u64,
        words: &[u32],
        write_gpu: impl FnOnce(usize, &[u32]),
    ) -> Option<u64> {
        let len = words.len();
        if let Some(&head) = self.heads.get(&hash) {
            let mut cur = head;
            while cur != u32::MAX {
                let entry = self.entries[cur as usize];
                if usize::from(entry.word_len) == len {
                    let start = entry.word_offset as usize;
                    if &self.shadow[start..start + len] == words {
                        self.hits += 1;
                        return Some((start as u64) * 4);
                    }
                }
                cur = entry.next;
            }
        }
        let start = self.shadow.len();
        if start.saturating_add(len) > self.capacity_words {
            self.full_misses += 1;
            return None;
        }
        self.shadow.extend_from_slice(words);
        write_gpu(start, words);
        let idx = self.entries.len() as u32;
        let prev = self.heads.insert(hash, idx).unwrap_or(u32::MAX);
        self.entries.push(InternEntry {
            word_offset: start as u32,
            word_len: len as u16,
            next: prev,
        });
        self.misses += 1;
        Some((start as u64) * 4)
    }

    #[cfg(test)]
    pub(crate) fn words_at(&self, byte_offset: u64, len: usize) -> Option<&[u32]> {
        if !byte_offset.is_multiple_of(4) {
            return None;
        }
        let start = (byte_offset / 4) as usize;
        self.shadow.get(start..start.checked_add(len)?)
    }

    #[cfg(test)]
    pub(crate) fn used_words(&self) -> usize {
        self.shadow.len()
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> (u64, u64, u64) {
        (self.hits, self.misses, self.full_misses)
    }

    #[cfg(test)]
    pub(crate) fn reset(&mut self) {
        self.shadow.clear();
        self.entries.clear();
        self.heads.clear();
    }
}

struct ResidentPage {
    buffer: ID3D12Resource,
    data: *mut u32,
    chunk: usize,
    width: u64,
    store: InternStore,
}

// SAFETY: `ID3D12Resource` is free-threaded; `data` is a persistently mapped
// upload pointer owned by `buffer` and written only under `CACHE`'s mutex.
unsafe impl Send for ResidentPage {}

static CACHE: Mutex<Option<ResidentPage>> = Mutex::new(None);
/// Raw COM pointer (`as_raw() as usize`) of the currently active resident page,
/// or `0` when no page is allocated.
static PAGE_CHUNK: AtomicUsize = AtomicUsize::new(0);
static CONTENDED: AtomicU64 = AtomicU64::new(0);

/// Result of a successful resident-table word lookup or insertion.
pub(crate) struct InternHit {
    pub(crate) chunk: usize,
    pub(crate) offset: u64,
    pub(crate) width: u64,
    /// Cloned COM reference supplied only on the first use of `chunk` in a
    /// `draw::State` (`has_chunk(chunk) == false`) so `State::held` keeps the
    /// page alive until GPU completion without per-hit refcount traffic.
    pub(crate) buffer: Option<ID3D12Resource>,
}

/// Returns whether `chunk` matches the currently active resident upload page.
#[inline(always)]
pub(crate) fn is_resident_chunk(chunk: usize) -> bool {
    chunk != 0 && chunk == PAGE_CHUNK.load(Ordering::Relaxed)
}

/// Non-blocking intern attempt for `words`.
///
/// Returns `None` immediately (never blocking) if `words.len()` is outside
/// `MIN_WORDS..=MAX_WORDS`, if another thread currently holds the cache lock,
/// if the host device is unavailable, or if the 4 MiB page is full.
pub(crate) fn intern_for_list(
    words: &[u32],
    has_chunk: impl FnOnce(usize) -> bool,
) -> Option<InternHit> {
    if words.len() < MIN_WORDS || words.len() > MAX_WORDS {
        return None;
    }
    let Ok(mut guard) = CACHE.try_lock() else {
        CONTENDED.fetch_add(1, Ordering::Relaxed);
        return None;
    };
    if guard.is_none() {
        let host = crate::host::host()?;
        let (buffer, data) = host.upload_buffer(crate::hostmem::Pool::Bind, PAGE_BYTES)?;
        let chunk = buffer.as_raw() as usize;
        PAGE_CHUNK.store(chunk, Ordering::Release);
        *guard = Some(ResidentPage {
            buffer,
            data: data.cast::<u32>(),
            chunk,
            width: PAGE_BYTES,
            store: InternStore::new(PAGE_WORDS),
        });
    }
    let page = guard.as_mut()?;
    let data = page.data;
    let offset = page.store.intern_with(words, |word_offset, slice| {
        // SAFETY: `InternStore` bounds `word_offset + slice.len() <= PAGE_WORDS`,
        // `data` is a persistently mapped upload buffer of `PAGE_BYTES` bytes
        // (64 KiB aligned), and `CACHE` serializes all writes.
        unsafe {
            std::ptr::copy_nonoverlapping(slice.as_ptr(), data.add(word_offset), slice.len());
        }
    })?;
    let buffer = (!has_chunk(page.chunk)).then(|| page.buffer.clone());
    Some(InternHit {
        chunk: page.chunk,
        offset,
        width: page.width,
        buffer,
    })
}

/// Drops the global reference to the resident upload page (e.g. under VRAM
/// pressure), returning reclaimed bytes (`PAGE_BYTES` or `0`). Any in-flight
/// `HostList` that bound the page keeps its own COM reference in `State::held`
/// until its GPU fence lands.
pub(crate) fn trim() -> u64 {
    if !crate::perf_flags::table_word_intern() {
        return 0;
    }
    let dropped = {
        let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        PAGE_CHUNK.store(0, Ordering::Release);
        guard.take()
    };
    if let Some(page) = dropped {
        let bytes = page.width;
        tracing::debug!(
            hits = page.store.hits,
            misses = page.store.misses,
            full_misses = page.store.full_misses,
            contended = CONTENDED.load(Ordering::Relaxed),
            used_kb = (page.store.shadow.len() * 4) / 1024,
            "resident_words: released upload page on trim"
        );
        drop(page);
        bytes
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intern_store_deduplicates_identical_words_and_matches_gpu_buffer_contents() {
        let mut store = InternStore::new(256);
        let mut gpu = vec![0u32; 256];
        let mut gpu_writes = 0usize;

        let table_a: Vec<u32> = (100..116).collect();
        let off_a1 = store
            .intern_with(&table_a, |at, slice| {
                gpu[at..at + slice.len()].copy_from_slice(slice);
                gpu_writes += 1;
            })
            .expect("first intern succeeds");
        assert_eq!(off_a1, 0);
        assert_eq!(gpu_writes, 1);
        assert_eq!(&gpu[0..16], &table_a[..]);
        assert_eq!(store.words_at(off_a1, 16), Some(&table_a[..]));

        // Identical words hit at the exact same offset with zero additional GPU writes.
        let off_a2 = store
            .intern_with(&table_a, |_, _| {
                gpu_writes += 1;
            })
            .expect("second intern hits");
        assert_eq!(off_a2, off_a1);
        assert_eq!(gpu_writes, 1);
        assert_eq!(store.stats(), (1, 1, 0));
        assert_eq!(store.used_words(), 16);
    }

    #[test]
    fn intern_store_invalidates_when_any_table_word_changes() {
        let mut store = InternStore::new(256);
        let mut gpu = vec![0u32; 256];

        let table_v1: Vec<u32> = (1..=12).collect();
        let off_v1 = store
            .intern_with(&table_v1, |at, slice| {
                gpu[at..at + slice.len()].copy_from_slice(slice);
            })
            .expect("v1 intern");

        // Mutate a single word in the table: must allocate a new offset and keep v1 untouched.
        let mut table_v2 = table_v1.clone();
        table_v2[7] ^= 1;
        let off_v2 = store
            .intern_with(&table_v2, |at, slice| {
                gpu[at..at + slice.len()].copy_from_slice(slice);
            })
            .expect("v2 intern");

        assert_ne!(off_v1, off_v2);
        assert_eq!(&gpu[(off_v1 / 4) as usize..(off_v1 / 4) as usize + 12], &table_v1[..]);
        assert_eq!(&gpu[(off_v2 / 4) as usize..(off_v2 / 4) as usize + 12], &table_v2[..]);

        // Switching back to v1 hits the original immutable offset cleanly.
        let off_v1_again = store
            .intern_with(&table_v1, |_, _| panic!("v1 must hit without rewriting GPU memory"))
            .expect("v1 hit");
        assert_eq!(off_v1_again, off_v1);
    }

    #[test]
    fn intern_store_rejects_out_of_range_lengths_and_handles_full_page_cleanly() {
        let mut store = InternStore::new(20);
        let mut writes = 0usize;

        let too_short = vec![1u32; MIN_WORDS - 1];
        assert_eq!(store.intern_with(&too_short, |_, _| writes += 1), None);

        let too_long = vec![2u32; MAX_WORDS + 1];
        assert_eq!(store.intern_with(&too_long, |_, _| writes += 1), None);
        assert_eq!(writes, 0);

        let first = vec![10u32; 12];
        assert_eq!(store.intern_with(&first, |_, _| writes += 1), Some(0));
        assert_eq!(writes, 1);

        // 12 + 10 > 20 capacity: rejected cleanly without overwriting `first`.
        let second = vec![20u32; 10];
        assert_eq!(store.intern_with(&second, |_, _| writes += 1), None);
        assert_eq!(writes, 1);
        assert_eq!(store.stats(), (0, 1, 1));
        assert_eq!(store.words_at(0, 12), Some(&first[..]));

        // Exact remaining fit (12 + 8 == 20) still succeeds.
        let third = vec![30u32; 8];
        assert_eq!(store.intern_with(&third, |_, _| writes += 1), Some(48));
        assert_eq!(writes, 2);
    }

    #[test]
    fn intern_store_handles_forced_hash_collisions_by_exact_word_equality() {
        let mut store = InternStore::new(128);
        let mut gpu = vec![0u32; 128];
        let a: Vec<u32> = (0..10).collect();
        let b: Vec<u32> = (100..110).collect();
        let forced_hash = 0xDEAD_BEEF_CAFE_BABEu64;

        let off_a = store
            .intern_with_hash(forced_hash, &a, |at, s| gpu[at..at + s.len()].copy_from_slice(s))
            .expect("insert a");
        let off_b = store
            .intern_with_hash(forced_hash, &b, |at, s| gpu[at..at + s.len()].copy_from_slice(s))
            .expect("insert b");
        assert_ne!(off_a, off_b);

        // Both must resolve to their own exact offsets despite identical hash.
        assert_eq!(store.intern_with_hash(forced_hash, &a, |_, _| panic!("a must hit")), Some(off_a));
        assert_eq!(store.intern_with_hash(forced_hash, &b, |_, _| panic!("b must hit")), Some(off_b));
        assert_eq!(&gpu[(off_a / 4) as usize..(off_a / 4) as usize + 10], &a[..]);
        assert_eq!(&gpu[(off_b / 4) as usize..(off_b / 4) as usize + 10], &b[..]);
    }

    #[test]
    fn intern_store_reset_drops_all_entries_and_starts_fresh() {
        let mut store = InternStore::new(64);
        let words = vec![7u32; 16];
        assert_eq!(store.intern_with(&words, |_, _| {}), Some(0));
        assert_eq!(store.used_words(), 16);

        store.reset();
        assert_eq!(store.used_words(), 0);
        assert_eq!(store.words_at(0, 16), None);

        let mut rewrote = false;
        assert_eq!(store.intern_with(&words, |_, _| rewrote = true), Some(0));
        assert!(rewrote);
    }

    #[test]
    fn intern_for_list_nonblocking_returns_none_when_locked_and_respects_bounds() {
        // Out-of-range length short-circuits before touching the mutex.
        let short = [1u32; MIN_WORDS - 1];
        assert!(intern_for_list(&short, |_| false).is_none());

        // Holding `CACHE` makes another thread's `intern_for_list` return `None`
        // immediately without blocking.
        let _hold = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let valid = [42u32; MIN_WORDS];
        let hit = std::thread::spawn(move || intern_for_list(&valid, |_| false))
            .join()
            .unwrap();
        assert!(hit.is_none());
    }
}
