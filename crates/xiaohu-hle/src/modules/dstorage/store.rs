//! The decoded-result store: the bytes a BCPack request with a file source
//! decoded to, kept across runs so that the same request again is a read
//! of the store and a copy, with no inflate and no BCPack decode.
//!
//! An entry is keyed by what decides its bytes: the file as the title
//! opened it (its path, size and modification time), the source offset and
//! size, the size between the zlib and BCPack stages (with zlib), the
//! options' decoding bits and the destination size. A request from a
//! memory source is never served, and a decode that failed is never
//! stored.
//!
//! Two files in `dstorage` of the cache: `data.bin`, records appended one
//! after another (magic, path length, key, path, decoded bytes), and
//! `index.bin`, one fixed record per entry (key, where its data record
//! starts, its lengths, the decoded bytes' CRC-32, the record's own CRC-32),
//! written after the data record. Both start with the store's identity: a
//! magic and the BLAKE3 of the store's format, the BCPack decoder's source
//! and tables, and this module's sources; another identity empties both.
//! At the start the index is read whole: a record whose CRC fails or that
//! points past the data is ignored, a torn record at the end and data no
//! record names (a run killed while writing) are cut off. A hit reads the
//! record and checks its magic, key, path and CRC before it is served; one
//! that fails is dropped from the index and decoded again.
//!
//! Entries are written by one thread from a RAM-scaled queue of at most
//! 64 MiB (< 20 GiB RAM), 128 MiB (20..44 GiB RAM), or 256 MiB (>= 44 GiB
//! RAM) of decoded bytes. One reservation per key covers the copy, the queue
//! and the write. A result that does not fit is not stored (counted).
//! The store stops taking entries at `XIAOHU_DSTORAGE_CACHE_GB` of data
//! (256 by default), or sooner when storing more would leave its drive
//! with less than [`KEEP_FREE`] free ([`Room`]).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::OpenOptions;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};

use super::{BCPACK, MEMORY_SOURCE, Request, ZLIB};

/// `XIAOHU_DSTORAGE_CACHE_CHECK=1`, diagnostics builds: a hit is decoded
/// as well and the two compared.
pub(crate) fn check() -> bool {
    static CHECK: OnceLock<bool> = OnceLock::new();
    cfg!(feature = "diagnostics")
        && *CHECK.get_or_init(|| std::env::var_os("XIAOHU_DSTORAGE_CACHE_CHECK").is_some_and(|v| v == "1"))
}

const MAGIC: &[u8; 16] = b"xiaohu dstorage\0";
/// The layout of the two files.
const FORMAT: u32 = 1;
/// Magic and identity.
const HEADER: u64 = 48;
const KEY: usize = 48;
/// Key, data offset, path length, decoded length, decoded CRC, own CRC.
const INDEX_RECORD: usize = KEY + 8 + 4 + 4 + 4 + 4;
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"LDSR");
/// Magic, path length, key.
const RECORD_HEAD: usize = 4 + 4 + KEY;
/// Scales the writer queue cap by total host physical RAM:
/// `< 20 GiB -> 64 MiB` (saves 192 MiB on 16 GB PCs),
/// `20..44 GiB -> 128 MiB`, `>= 44 GiB` (or unknown `0`) `-> 256 MiB`.
fn queue_bytes_for_ram(total_phys_bytes: u64) -> u64 {
    const GIB: u64 = 1 << 30;
    if total_phys_bytes == 0 {
        256 << 20
    } else if total_phys_bytes < 20 * GIB {
        64 << 20
    } else if total_phys_bytes < 44 * GIB {
        128 << 20
    } else {
        256 << 20
    }
}

/// Decoded bytes waiting for the writer, scaled once by `GlobalMemoryStatusEx`
/// total physical RAM.
fn queue_bytes() -> u64 {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    *LIMIT.get_or_init(|| queue_bytes_for_ram(super::total_phys_bytes()))
}

/// Bound metadata even for tiny or empty results. At 4 KiB per result
/// the byte budget already limits the queue to this many keys.
fn queue_keys() -> usize {
    (queue_bytes() / 4096) as usize
}
const DEFAULT_CAP_GB: u64 = 256;
/// Minimum decoded size admitted to the opt-in segmented LRU plain-zlib cache
/// (`XIAOHU_DSTORAGE_ZLIB_LRU=1`), avoiding churn on tiny payloads.
const ZLIB_STORE_MIN_BYTES: u32 = 16 * 1024;
/// Default ceiling (MiB) for the opt-in segmented LRU plain-zlib cache.
const DEFAULT_ZLIB_CAP_MB: u64 = 8192;
/// Target payload size per rotated plain-zlib segment (256 MiB).
const ZLIB_SEGMENT_BYTES: u64 = 256 << 20;
/// Maximum deferred segment unlink retries retained before pausing eviction.
const MAX_ZLIB_RETRIES: usize = 32;
/// Keys removed per write-lock slice when retiring an evicted zlib segment.
const EVICT_LOCK_CHUNK: usize = 128;
/// What the store leaves free on its drive: the rest of the cache, the
/// logs and a page file on the same drive need room too, and a full drive
/// fails far from the store (#5223).
const KEEP_FREE: u64 = 10 << 30;
/// Bytes stored between two looks at the drive's free space.
const LOOK_EVERY: u64 = 256 << 20;
/// Largest thread-local read/write scratch buffer retained between requests.
const SCRATCH_RETAIN_CAP: usize = 8 << 20;
/// Payloads up to this size are merged with their record header into one write.
const WRITE_MERGE_MAX: usize = 16 << 10;
/// Records read per chunk when loading `index.bin` at startup (~64 KiB).
const INDEX_CHUNK_RECORDS: usize = 910;

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;
const FILE_SHARE_DELETE: u32 = 4;
const SEGMENT_SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
/// Maximum per-segment reopened synchronous reader handle slots.
const SEGMENT_READER_SLOTS: usize = 16;

/// Not opened yet, being read, serving, or failed to open (nothing served
/// or stored).
const OFF: u8 = 0;
const LOADING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;
static STATE: AtomicU8 = AtomicU8::new(OFF);
/// Cleared when a write fails or the cap is reached: nothing more is stored.
static WRITING: AtomicBool = AtomicBool::new(true);
static FULL: AtomicBool = AtomicBool::new(false);

// Counts since the last report (the last two are the store's size).
static HITS: AtomicU64 = AtomicU64::new(0);
static HIT_BYTES: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static BAD: AtomicU64 = AtomicU64::new(0);
static MEMORY: AtomicU64 = AtomicU64::new(0);
static UNREADY: AtomicU64 = AtomicU64::new(0);
static UNKNOWN_FILE: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);
static STORED_BYTES: AtomicU64 = AtomicU64::new(0);
static DUPLICATES: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static OVER_CAP: AtomicU64 = AtomicU64::new(0);
static CHECKED: AtomicU64 = AtomicU64::new(0);
static DIFFERENT: AtomicU64 = AtomicU64::new(0);
static ENTRIES: AtomicU64 = AtomicU64::new(0);
static DATA_END: AtomicU64 = AtomicU64::new(0);

// Opt-in segmented LRU plain-zlib cache counters (`XIAOHU_DSTORAGE_ZLIB_LRU=1`).
static ZLIB_HITS: AtomicU64 = AtomicU64::new(0);
static ZLIB_HIT_BYTES: AtomicU64 = AtomicU64::new(0);
static ZLIB_MISSES: AtomicU64 = AtomicU64::new(0);
static ZLIB_STORED: AtomicU64 = AtomicU64::new(0);
static ZLIB_STORED_BYTES: AtomicU64 = AtomicU64::new(0);
static ZLIB_SEGMENTS_LIVE: AtomicU64 = AtomicU64::new(0);
static ZLIB_SEGMENTS_OPENED: AtomicU64 = AtomicU64::new(0);
static ZLIB_SEGMENTS_EVICTED: AtomicU64 = AtomicU64::new(0);
static ZLIB_EVICTED_BYTES: AtomicU64 = AtomicU64::new(0);
static ZLIB_USED_BYTES: AtomicU64 = AtomicU64::new(0);
static ZLIB_CAP_BYTES: AtomicU64 = AtomicU64::new(0);
static ZLIB_INFO_LOGGED: AtomicBool = AtomicBool::new(false);

/// Emits one INFO summary line per run (and DEBUG on later ticks) when
/// `XIAOHU_DSTORAGE_ZLIB_LRU=1` has served, stored, or rotated plain-zlib data.
pub(super) fn report_zlib_lru_summary() {
    if !xiaohu_gpu::dstorage_zlib_lru() {
        return;
    }
    let hits = ZLIB_HITS.load(Relaxed);
    let misses = ZLIB_MISSES.load(Relaxed);
    let stored = ZLIB_STORED.load(Relaxed);
    let evicted = ZLIB_SEGMENTS_EVICTED.load(Relaxed);
    if hits == 0 && misses == 0 && stored == 0 && evicted == 0 {
        return;
    }
    let hit_mb = ZLIB_HIT_BYTES.load(Relaxed) as f64 / (1024.0 * 1024.0);
    let stored_mb = ZLIB_STORED_BYTES.load(Relaxed) as f64 / (1024.0 * 1024.0);
    let evicted_mb = ZLIB_EVICTED_BYTES.load(Relaxed) as f64 / (1024.0 * 1024.0);
    let used_mb = ZLIB_USED_BYTES.load(Relaxed) >> 20;
    let cap_mb = ZLIB_CAP_BYTES.load(Relaxed) >> 20;
    let segments_live = ZLIB_SEGMENTS_LIVE.load(Relaxed);
    let segments_opened = ZLIB_SEGMENTS_OPENED.load(Relaxed);
    if !ZLIB_INFO_LOGGED.swap(true, Relaxed) {
        tracing::info!(
            hits,
            hit_mb = format_args!("{hit_mb:.1}"),
            misses,
            stored,
            stored_mb = format_args!("{stored_mb:.1}"),
            segments_live,
            segments_opened,
            segments_evicted = evicted,
            evicted_mb = format_args!("{evicted_mb:.1}"),
            used_mb,
            cap_mb,
            "dstorage store (XIAOHU_DSTORAGE_ZLIB_LRU): segmented LRU zlib cache active"
        );
    } else {
        tracing::debug!(
            hits,
            hit_mb = format_args!("{hit_mb:.1}"),
            misses,
            stored,
            stored_mb = format_args!("{stored_mb:.1}"),
            segments_live,
            segments_opened,
            segments_evicted = evicted,
            evicted_mb = format_args!("{evicted_mb:.1}"),
            used_mb,
            cap_mb,
            "dstorage store (XIAOHU_DSTORAGE_ZLIB_LRU): segmented LRU zlib cache stats"
        );
    }
}

#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let mut h = self.0;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

type IndexMap = HashMap<Key, Loc, BuildHasherDefault<KeyHasher>>;

#[derive(Default)]
struct Pending {
    keys: HashSet<Key, BuildHasherDefault<KeyHasher>>,
    bytes: u64,
}

struct Store {
    data: PathBuf,
    cap: u64,
    /// Opt-in (`XIAOHU_DSTORAGE_ZLIB_LRU=1`): segmented LRU plain-zlib cache.
    zlib_lru: bool,
    zlib_cap: u64,
    zlib_auto_cap: bool,
    segment_bytes: u64,
    /// Monotonic LRU access clock for plain-zlib segments.
    clock: AtomicU64,
    /// By the exact 48-byte request key: where the entry's data record is.
    index: RwLock<IndexMap>,
    pending: Arc<Mutex<Pending>>,
    queue: Mutex<VecDeque<Kept>>,
    wake: Condvar,
}

impl Store {
    #[cfg(test)]
    fn new(dir: &Path, cap: u64) -> Self {
        Self::with_zlib(dir, cap, false, None, ZLIB_SEGMENT_BYTES)
    }

    fn with_zlib(
        dir: &Path,
        cap: u64,
        zlib_lru: bool,
        zlib_cap_override: Option<u64>,
        segment_bytes: u64,
    ) -> Self {
        Self {
            data: dir.join("data.bin"),
            cap,
            zlib_lru,
            zlib_cap: zlib_cap_override.unwrap_or(DEFAULT_ZLIB_CAP_MB << 20),
            zlib_auto_cap: zlib_cap_override.is_none(),
            segment_bytes: segment_bytes.max(1),
            clock: AtomicU64::new(0),
            index: RwLock::new(IndexMap::default()),
            pending: Arc::default(),
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
        }
    }
}

/// Share-delete reader pinned by `Loc` across segment eviction so concurrent
/// readers finish safely while Windows defers physical file deletion.
struct SegmentReader {
    data: std::fs::File,
    slots: OnceLock<Box<[OnceLock<Option<std::fs::File>>]>>,
    last_used: AtomicU64,
}

impl PartialEq for SegmentReader {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for SegmentReader {}

fn reader_slot_index() -> usize {
    static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
    thread_local! {
        static SLOT: usize = NEXT_SLOT.fetch_add(1, Relaxed) % SEGMENT_READER_SLOTS;
    }
    SLOT.with(|&slot| slot)
}

impl SegmentReader {
    fn open(path: &Path) -> std::io::Result<Arc<Self>> {
        let data = OpenOptions::new()
            .read(true)
            .share_mode(SEGMENT_SHARE)
            .open(path)?;
        Ok(Arc::new(Self {
            data,
            slots: OnceLock::new(),
            last_used: AtomicU64::new(0),
        }))
    }

    /// Reopens a per-worker synchronous read handle so concurrent readers avoid
    /// serializing on one Windows `FILE_OBJECT` lock, falling back to `self.data`
    /// if the file is already delete-pending.
    fn reader(&self) -> &std::fs::File {
        let slot = reader_slot_index();
        let slots = self
            .slots
            .get_or_init(|| (0..SEGMENT_READER_SLOTS).map(|_| OnceLock::new()).collect());
        slots
            .get(slot)
            .and_then(|cell| cell.get_or_init(|| self.reopen()).as_ref())
            .unwrap_or(&self.data)
    }

    fn reopen(&self) -> Option<std::fs::File> {
        use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::ReOpenFile;
        // SAFETY: `self.data` stays open for the lifetime of `&self`.
        let handle = unsafe { ReOpenFile(self.data.as_raw_handle(), GENERIC_READ, SEGMENT_SHARE, 0) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        // SAFETY: `ReOpenFile` returned a freshly owned handle.
        Some(unsafe { std::fs::File::from_raw_handle(handle) })
    }

    #[inline]
    fn touch(&self, store: &Store) {
        let epoch = store.clock.fetch_add(1, Relaxed).wrapping_add(1);
        self.last_used.fetch_max(epoch, Relaxed);
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Loc {
    /// `None` for BCPack entries in `data.bin`; `Some` for rotated plain-zlib
    /// entries in `zlib-<id>.dat` (`XIAOHU_DSTORAGE_ZLIB_LRU=1`).
    segment: Option<Arc<SegmentReader>>,
    offset: u64,
    path_len: u32,
    len: u32,
    crc: u32,
}

impl Loc {
    fn record_len(&self) -> u64 {
        // In u64, not usize: a corrupt index record's `path_len` and `len`
        // must not wrap the sum (and thus the bounds check) on 32-bit.
        RECORD_HEAD as u64 + u64::from(self.path_len) + u64::from(self.len)
    }
}

struct Entry {
    key: Key,
    path: Arc<str>,
    bytes: Vec<u8>,
}

static STORE: OnceLock<Store> = OnceLock::new();

fn parse_cap_bytes(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CAP_GB)
        .saturating_mul(1 << 30)
}

fn parse_zlib_cap_bytes(raw: Option<&str>) -> Option<u64> {
    raw?.trim()
        .parse::<u64>()
        .ok()
        .map(|mb| mb.saturating_mul(1 << 20))
}

/// Computes the automatic plain-zlib cache ceiling bounded by available free
/// disk space above [`KEEP_FREE`]. When free space cannot be queried (`None`),
/// retains existing cached segments without permitting new growth.
fn default_zlib_cap(used: u64, free: Option<u64>) -> u64 {
    let max_cap = DEFAULT_ZLIB_CAP_MB << 20;
    let Some(free) = free else {
        return max_cap.min(used);
    };
    let available = free.saturating_sub(KEEP_FREE);
    max_cap.min(used.saturating_add(available) / 2)
}

/// Disable writes and detach queued entries under the same lock, so no
/// racing producer can push an entry after the queue is cleared.
fn stop_writing_with(store: &Store, writing: &AtomicBool) {
    let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
    writing.store(false, Release);
    // Drop reservations and free payloads outside the queue lock.
    let abandoned = std::mem::take(&mut *queue);
    drop(queue);
    drop(abandoned);
}

/// The queue also owns reservations. Drain it if its only consumer unwinds.
struct WriterGuard<'a> {
    store: &'a Store,
    writing: &'a AtomicBool,
}

impl Drop for WriterGuard<'_> {
    fn drop(&mut self) {
        stop_writing_with(self.store, self.writing);
    }
}

/// Marks store startup as failed, disables writes, and drains any entries
/// queued while `STATE == LOADING` so their decoded buffers are not leaked
/// for the rest of the process lifetime.
fn fail_open_with(store: &Store, state: &AtomicU8, writing: &AtomicBool) {
    state.store(FAILED, Release);
    stop_writing_with(store, writing);
}

/// Enqueues `entry` if writing is still enabled under `store.queue`'s lock.
/// Returns `false` (dropping `entry` immediately) once `stop_writing_with`
/// has disabled writes.
fn enqueue_entry(store: &Store, writing: &AtomicBool, entry: Kept) -> bool {
    enqueue_entry_with_wake(store, writing, entry, || store.wake.notify_one())
}

fn enqueue_entry_with_wake(store: &Store, writing: &AtomicBool, entry: Kept, wake: impl FnOnce()) -> bool {
    let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
    if !writing.load(Acquire) || queue.try_reserve(1).is_err() {
        return false;
    }
    // The single writer waits only while this same mutex's queue is empty.
    // Once there is work, another push cannot make it start sooner.
    let was_empty = queue.is_empty();
    queue.push_back(entry);
    drop(queue);
    if was_empty {
        wake();
    }
    true
}

/// What the store does where its own files lie on a drive with moving heads
/// (`XIAOHU_DSTORAGE_CACHE_HDD`, alias `VICTORY_DSTORAGE_CACHE_HDD`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnSeekingDrive {
    /// As on any other drive (`1`, unset).
    ServesAndKeeps,
    /// Answers with what it has and writes nothing beside the title's reads
    /// (`read`).
    Serves,
    /// Neither (`0`): every packed read goes to the title's file.
    Off,
}

fn on_seeking_drive(asked: Option<&str>, seeks: Option<bool>) -> OnSeekingDrive {
    if seeks != Some(true) {
        return OnSeekingDrive::ServesAndKeeps;
    }
    match asked.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("read") => OnSeekingDrive::Serves,
        Some("0" | "off" | "false" | "no") => OnSeekingDrive::Off,
        _ => OnSeekingDrive::ServesAndKeeps,
    }
}

/// What the switch says: its first name, or the old one where that is empty,
/// without the quotes `cmd` keeps.
fn asked_of([new, old]: [Option<String>; 2]) -> Option<String> {
    let word = |v: String| {
        let v = v.trim();
        v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(v).trim().to_owned()
    };
    [new, old].into_iter().flatten().map(word).find(|v| !v.is_empty())
}

/// [`on_seeking_drive`] for the drive the folder `dir` lies on. Asked of the
/// folder, before a file in it is opened: `0` leaves them alone.
fn on_this_drive(dir: &Path) -> OnSeekingDrive {
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let seeks = OpenOptions::new()
        .access_mode(0)
        .share_mode(SEGMENT_SHARE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .ok()
        .and_then(|folder| super::seek_penalty(&folder));
    let asked =
        asked_of(["XIAOHU_DSTORAGE_CACHE_HDD", "VICTORY_DSTORAGE_CACHE_HDD"].map(|name| std::env::var(name).ok()));
    let does = on_seeking_drive(asked.as_deref(), seeks);
    if seeks == Some(true) {
        tracing::info!(?does, "dstorage store: on a hard disk (XIAOHU_DSTORAGE_CACHE_HDD)");
    }
    does
}

/// Keeps decoded results in `dir` (a folder of the cache) across runs. The
/// store is read on a thread of its own; until it is, nothing is served.
pub(crate) fn open(dir: PathBuf) {
    let cap = parse_cap_bytes(std::env::var("XIAOHU_DSTORAGE_CACHE_GB").ok().as_deref());
    let zlib_lru = xiaohu_gpu::dstorage_zlib_lru();
    let zlib_cap = parse_zlib_cap_bytes(
        std::env::var("XIAOHU_DSTORAGE_ZLIB_CAP_MB")
            .or_else(|_| std::env::var("VICTORY_DSTORAGE_ZLIB_CAP_MB"))
            .ok()
            .as_deref(),
    );
    let store = Store::with_zlib(&dir, cap, zlib_lru, zlib_cap, ZLIB_SEGMENT_BYTES);
    if STORE.set(store).is_err() {
        return;
    }
    STATE.store(LOADING, Release);
    let started = std::thread::Builder::new()
        .name("dstorage store".into())
        .spawn(move || {
            crate::modules::placement::place_background_worker();
            let Some(store) = STORE.get() else { return };
            let _writer = WriterGuard { store, writing: &WRITING };
            match start(store, &dir, on_this_drive(&dir), &STATE, &WRITING) {
                Ok(Some(files)) => write(store, files),
                Ok(None) => {}
                Err(error) => {
                    STATE.store(FAILED, Release);
                    tracing::warn!(dir = %dir.display(), %error, "dstorage store: cannot be opened; nothing is stored or served");
                }
            }
        });
    if started.is_err() {
        if let Some(store) = STORE.get() {
            fail_open_with(store, &STATE, &WRITING);
        } else {
            STATE.store(FAILED, Release);
            WRITING.store(false, Release);
        }
    }
}

/// Reads what is kept in `dir` as far as the store `does` anything there. The
/// files, for the writer, where it keeps new results too.
fn start(
    store: &Store,
    dir: &Path,
    does: OnSeekingDrive,
    state: &AtomicU8,
    writing: &AtomicBool,
) -> std::io::Result<Option<Files>> {
    match does {
        OnSeekingDrive::ServesAndKeeps => {
            let files = load(store, dir)?;
            state.store(READY, Release);
            Ok(Some(files))
        }
        OnSeekingDrive::Serves => {
            // Before the first answer, or results are queued that nobody writes.
            stop_writing_with(store, writing);
            load_with(store, dir, false)?;
            state.store(READY, Release);
            Ok(None)
        }
        OnSeekingDrive::Off => {
            fail_open_with(store, state, writing);
            Ok(None)
        }
    }
}

/// The store's identity: its format and the decoder (its source and
/// tables), which fix an entry's bytes. A change to what a key means or
/// to the stages before the decoder (`super::unpacked_source`) raises
/// [`FORMAT`].
fn identity() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(&FORMAT.to_le_bytes());
    let parts: [&[u8]; 2] = if super::bcpack_crate_enabled() {
        xiaohu_formats::bcpack_crate::IDENTITY
    } else {
        xiaohu_formats::bcpack::IDENTITY
    };
    for part in parts {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    *hash.finalize().as_bytes()
}

/// One rotated plain-zlib segment pair (`zlib-<id:016x>.dat` / `.idx`).
struct ZlibSegment {
    id: u64,
    reader: Arc<SegmentReader>,
    keys: Vec<Key>,
    data: std::fs::File,
    index: std::fs::File,
    data_end: u64,
    index_end: u64,
}

/// Writer-owned state for segmented LRU plain-zlib storage.
#[derive(Default)]
struct ZlibFiles {
    /// Active (appendable) segment is `segments.last_mut()`; earlier segments are
    /// closed and eligible for least-recently-used eviction.
    segments: Vec<ZlibSegment>,
    /// Unlink retries `(id, data_bytes)` still charged until both files delete.
    retries: VecDeque<(u64, u64)>,
    next_id: u64,
    used: u64,
    cap: u64,
}

/// The open data and index files and where each ends.
struct Files {
    data: std::fs::File,
    index: std::fs::File,
    data_end: u64,
    index_end: u64,
    header: [u8; HEADER as usize],
    zlib: ZlibFiles,
}

fn segment_paths(dir: &Path, id: u64) -> (PathBuf, PathBuf) {
    let stem = dir.join(format!("zlib-{id:016x}"));
    (stem.with_extension("dat"), stem.with_extension("idx"))
}

fn remove_pair(data: &Path, index: &Path) -> std::io::Result<()> {
    for path in [index, data] {
        if let Err(error) = std::fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    Ok(())
}

/// `keep`: to write into it; else it is only read, and one of another identity
/// is an error.
fn open_zlib_segment(dir: &Path, id: u64, header: &[u8], keep: bool) -> std::io::Result<ZlibSegment> {
    let (data_path, index_path) = segment_paths(dir, id);
    let open = |path: &Path| {
        OpenOptions::new()
            .read(true)
            .write(keep)
            .create(keep)
            .truncate(false)
            .share_mode(SEGMENT_SHARE)
            .open(path)
    };
    let data = open(&data_path)?;
    let index = open(&index_path)?;
    if !headers_match(&data, &index, header)? {
        if !keep {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        index.set_len(0)?;
        data.set_len(0)?;
        write_all_at(&data, header, 0)?;
        write_all_at(&index, header, 0)?;
    }
    let reader = SegmentReader::open(&data_path)?;
    Ok(ZlibSegment {
        id,
        reader,
        keys: Vec::new(),
        data,
        index,
        data_end: HEADER,
        index_end: HEADER,
    })
}

fn restore_zlib_segment(
    dir: &Path,
    id: u64,
    header: &[u8],
    map: &mut IndexMap,
    keep: bool,
) -> std::io::Result<Option<ZlibSegment>> {
    let (data_path, index_path) = segment_paths(dir, id);
    if !data_path.try_exists()? || !index_path.try_exists()? {
        if keep {
            remove_pair(&data_path, &index_path)?;
        }
        return Ok(None);
    }
    let mut seg = open_zlib_segment(dir, id, header, keep)?;
    let data_len = seg.data.metadata()?.len();
    let index_len = seg.index.metadata()?.len();
    let whole = (index_len - HEADER) as usize / INDEX_RECORD;
    let mut staged: Vec<(Key, Loc)> = Vec::new();
    staged.try_reserve_exact(whole).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
    seg.keys.try_reserve_exact(whole).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
    let mut data_end = HEADER;
    let mut index_end = HEADER;
    let mut chunk = Vec::new();
    grow_zeroed(&mut chunk, INDEX_CHUNK_RECORDS.min(whole) * INDEX_RECORD)?;
    let mut remaining = whole;
    let mut at = HEADER;
    while remaining > 0 {
        let take = remaining.min(INDEX_CHUNK_RECORDS);
        let bytes = take * INDEX_RECORD;
        read_all_at(&seg.index, &mut chunk[..bytes], at)?;
        for (i, record) in chunk[..bytes].chunks_exact(INDEX_RECORD).enumerate() {
            let word = |off: usize| {
                u32::from_le_bytes(record[off..off + 4].try_into().unwrap_or_default())
            };
            let own = word(INDEX_RECORD - 4);
            let loc = Loc {
                segment: Some(Arc::clone(&seg.reader)),
                offset: u64::from_le_bytes(record[KEY..KEY + 8].try_into().unwrap_or_default()),
                path_len: word(KEY + 8),
                len: word(KEY + 12),
                crc: word(KEY + 16),
            };
            if zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]) != own
                || loc.offset < data_end
                || loc.offset.saturating_add(loc.record_len()) > data_len
            {
                continue;
            }
            let key = Key(record[..KEY].try_into().unwrap_or([0; KEY]));
            if !key.plain_zlib() {
                continue;
            }
            data_end = loc.offset + loc.record_len();
            index_end = at + ((i + 1) * INDEX_RECORD) as u64;
            seg.keys.push(key);
            staged.push((key, loc));
        }
        remaining -= take;
        at += bytes as u64;
    }
    if keep && index_len > index_end {
        seg.index.set_len(index_end)?;
    }
    if keep && data_len > data_end {
        seg.data.set_len(data_end)?;
    }
    if data_end == HEADER {
        drop(seg);
        if keep {
            remove_pair(&data_path, &index_path)?;
        }
        return Ok(None);
    }
    seg.data_end = data_end;
    seg.index_end = index_end;
    map.try_reserve(staged.len()).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
    for (key, loc) in staged {
        map.insert(key, loc);
    }
    Ok(Some(seg))
}

impl ZlibFiles {
    fn publish(&self) {
        ZLIB_SEGMENTS_LIVE.store(self.segments.len() as u64, Relaxed);
        ZLIB_USED_BYTES.store(self.used, Relaxed);
        ZLIB_CAP_BYTES.store(self.cap, Relaxed);
    }

    fn retry_unlink(&mut self, dir: &Path) {
        let Some((id, bytes)) = self.retries.pop_front() else {
            return;
        };
        let (data_path, index_path) = segment_paths(dir, id);
        if remove_pair(&data_path, &index_path).is_ok() {
            self.used = self.used.saturating_sub(bytes);
            self.publish();
        } else {
            self.retries.push_back((id, bytes));
        }
    }

    /// Evicts the least recently used segment among `self.segments[..closed]`,
    /// removing only keys still pointing to that exact segment generation in
    /// bounded lock slices and deferring physical deletion via share-delete.
    fn retire_lru(&mut self, store: &Store, dir: &Path, closed: usize) -> bool {
        if closed == 0 || self.retries.len() >= MAX_ZLIB_RETRIES {
            return false;
        }
        let Some((victim_idx, _)) = self.segments[..closed]
            .iter()
            .enumerate()
            .min_by_key(|(_, seg)| (seg.reader.last_used.load(Relaxed), seg.id))
        else {
            return false;
        };
        let victim = self.segments.remove(victim_idx);
        for chunk in victim.keys.chunks(EVICT_LOCK_CHUNK) {
            let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
            for key in chunk {
                if index
                    .get(key)
                    .and_then(|loc| loc.segment.as_ref())
                    .is_some_and(|reader| Arc::ptr_eq(reader, &victim.reader))
                {
                    index.remove(key);
                }
            }
            ENTRIES.store(index.len() as u64, Relaxed);
        }
        let id = victim.id;
        let bytes = victim.data_end.saturating_sub(HEADER);
        let (data_path, index_path) = segment_paths(dir, id);
        // Drop writer handles first; pinned readers keep their share-delete
        // handles alive until finished while Windows unlinks the names now.
        drop(victim);
        ZLIB_SEGMENTS_EVICTED.fetch_add(1, Relaxed);
        ZLIB_EVICTED_BYTES.fetch_add(bytes, Relaxed);
        if let Err(error) = remove_pair(&data_path, &index_path) {
            tracing::warn!(id, %error, "dstorage store: deferring zlib segment deletion");
            self.retries.push_back((id, bytes));
            self.publish();
            return false;
        }
        self.used = self.used.saturating_sub(bytes);
        self.publish();
        true
    }
}

/// How far the data may grow and still leave [`KEEP_FREE`] on the drive,
/// as of the last look at its free space; looked at again once
/// [`LOOK_EVERY`] more is stored. A drive whose free space cannot be
/// asked takes nothing more.
struct Room {
    /// Where the data may end.
    limit: u64,
    /// Where the data ends when the free space is looked at again.
    look_at: u64,
}

impl Room {
    /// Nothing looked at yet: the first entry looks.
    fn new() -> Self {
        Self { limit: 0, look_at: 0 }
    }

    /// Whether `len` more bytes after `end` leave the drive [`KEEP_FREE`],
    /// with `free` asked when it is time to look.
    fn allows(&mut self, end: u64, len: u64, free: impl FnOnce() -> Option<u64>) -> bool {
        let after = end.saturating_add(len);
        if after > self.look_at {
            self.limit = free().map_or(end, |free| end.saturating_add(free.saturating_sub(KEEP_FREE)));
            self.look_at = end.saturating_add(LOOK_EVERY);
        }
        after <= self.limit
    }
}

fn read_all_at(file: &std::fs::File, mut out: &mut [u8], mut at: u64) -> std::io::Result<()> {
    let _hitch = xiaohu_gpu::hitch_file_read_of(xiaohu_gpu::FileReadSource::DstorageStore);
    while !out.is_empty() {
        match file.seek_read(out, at)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => {
                out = &mut out[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

fn write_all_at(file: &std::fs::File, mut bytes: &[u8], mut at: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, at)? {
            0 => return Err(std::io::ErrorKind::WriteZero.into()),
            n => {
                bytes = &bytes[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

/// Only a confirmed short or different header permits a rebuild. Check
/// both files before truncating either, even if the first is new.
fn headers_match(data: &std::fs::File, index: &std::fs::File, header: &[u8]) -> std::io::Result<bool> {
    let mut matched = true;
    for file in [data, index] {
        if file.metadata()?.len() < HEADER {
            matched = false;
            continue;
        }
        let mut found = [0u8; HEADER as usize];
        read_all_at(file, &mut found, 0)?;
        matched &= found == header;
    }
    Ok(matched)
}

/// Opens the two files (emptied if another identity made them) and reads
/// the index.
fn load(store: &Store, dir: &Path) -> std::io::Result<Files> {
    load_with(store, dir, true)
}

/// [`load`], or without `keep` the same reading alone: no file is made, emptied,
/// cut or deleted. Files that are not there or of another identity are an error
/// then: there is nothing to serve.
fn load_with(store: &Store, dir: &Path, keep: bool) -> std::io::Result<Files> {
    let open = |name: &str| {
        OpenOptions::new()
            .read(true)
            .write(keep)
            .create(keep)
            .truncate(false)
            // A second process does not write the same store.
            .share_mode(FILE_SHARE_READ)
            .open(dir.join(name))
    };
    let (data, index) = (open("data.bin")?, open("index.bin")?);
    let mut header = [0u8; HEADER as usize];
    header[..16].copy_from_slice(MAGIC);
    header[16..].copy_from_slice(&identity());
    if !headers_match(&data, &index, &header)? {
        if !keep {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let had = data.metadata()?.len();
        data.set_len(0)?;
        index.set_len(0)?;
        write_all_at(&data, &header, 0)?;
        write_all_at(&index, &header, 0)?;
        tracing::info!(
            dir = %dir.display(),
            emptied_mb = had >> 20,
            "dstorage store: new (another decoder, format or none before)"
        );
        let mut files = Files {
            data,
            index,
            data_end: HEADER,
            index_end: HEADER,
            header,
            zlib: ZlibFiles {
                cap: store.zlib_cap,
                ..ZlibFiles::default()
            },
        };
        if store.zlib_lru {
            let mut map = IndexMap::default();
            load_zlib_segments(store, dir, &header, &mut map, &mut files.zlib, keep)?;
            ENTRIES.store(map.len() as u64, Relaxed);
            *store.index.write().unwrap_or_else(|e| e.into_inner()) = map;
            while files.zlib.used > files.zlib.cap && !files.zlib.segments.is_empty() {
                if !files.zlib.retire_lru(store, dir, files.zlib.segments.len()) {
                    break;
                }
            }
            files.zlib.publish();
        }
        return Ok(files);
    }
    let data_len = data.metadata()?.len();
    let index_len = index.metadata()?.len();
    let whole = (index_len - HEADER) as usize / INDEX_RECORD;
    let mut map = IndexMap::default();
    map.try_reserve(whole).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
    let (mut data_end, mut bad) = (HEADER, 0u64);
    let mut chunk = Vec::new();
    grow_zeroed(&mut chunk, INDEX_CHUNK_RECORDS.min(whole) * INDEX_RECORD)?;
    let mut remaining = whole;
    let mut at = HEADER;
    while remaining > 0 {
        let take = remaining.min(INDEX_CHUNK_RECORDS);
        let bytes = take * INDEX_RECORD;
        read_all_at(&index, &mut chunk[..bytes], at)?;
        for record in chunk[..bytes].chunks_exact(INDEX_RECORD) {
            let word = |off: usize| u32::from_le_bytes(record[off..off + 4].try_into().unwrap_or_default());
            let own = word(INDEX_RECORD - 4);
            let loc = Loc {
                segment: None,
                offset: u64::from_le_bytes(record[KEY..KEY + 8].try_into().unwrap_or_default()),
                path_len: word(KEY + 8),
                len: word(KEY + 12),
                crc: word(KEY + 16),
            };
            if zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]) != own
                || loc.offset < HEADER
                || loc.offset.saturating_add(loc.record_len()) > data_len
            {
                bad += 1;
                continue;
            }
            let key = Key(record[..KEY].try_into().unwrap_or([0; KEY]));
            let end = loc.offset + loc.record_len();
            // A later record of a key (one stored again after a bad read) wins.
            map.insert(key, loc);
            data_end = data_end.max(end);
        }
        remaining -= take;
        at += bytes as u64;
    }
    let index_end = HEADER + (whole * INDEX_RECORD) as u64;
    if keep && index_len > index_end {
        index.set_len(index_end)?;
    }
    if keep && data_len > data_end {
        data.set_len(data_end)?;
    }
    let mut zlib = ZlibFiles {
        cap: store.zlib_cap,
        ..ZlibFiles::default()
    };
    if store.zlib_lru {
        load_zlib_segments(store, dir, &header, &mut map, &mut zlib, keep)?;
    }
    ENTRIES.store(map.len() as u64, Relaxed);
    DATA_END.store(data_end, Relaxed);
    *store.index.write().unwrap_or_else(|e| e.into_inner()) = map;
    if store.zlib_lru {
        while keep && zlib.used > zlib.cap && !zlib.segments.is_empty() {
            if !zlib.retire_lru(store, dir, zlib.segments.len()) {
                break;
            }
        }
        zlib.publish();
    }
    tracing::info!(
        dir = %dir.display(),
        entries = ENTRIES.load(Relaxed),
        mb = data_end >> 20,
        cap_gb = store.cap >> 30,
        zlib_lru = store.zlib_lru,
        zlib_segments = zlib.segments.len(),
        zlib_mb = zlib.used >> 20,
        zlib_cap_mb = zlib.cap >> 20,
        bad_records = bad,
        torn_index_bytes = index_len - index_end,
        unindexed_data_bytes = data_len - data_end,
        "dstorage store: read"
    );
    Ok(Files {
        data,
        index,
        data_end,
        index_end,
        header,
        zlib,
    })
}

fn load_zlib_segments(
    store: &Store,
    dir: &Path,
    header: &[u8; HEADER as usize],
    map: &mut IndexMap,
    zlib: &mut ZlibFiles,
    keep: bool,
) -> std::io::Result<()> {
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(stem) = name.strip_prefix("zlib-")
            && let Some(hex) = stem.strip_suffix(".dat").or_else(|| stem.strip_suffix(".idx"))
            && hex.len() == 16
            && let Ok(id) = u64::from_str_radix(hex, 16)
        {
            zlib.next_id = zlib.next_id.max(id.saturating_add(1));
            if entry.file_type().is_ok_and(|ft| ft.is_file()) {
                ids.push(id);
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    for id in ids {
        match restore_zlib_segment(dir, id, header, map, keep) {
            Ok(Some(seg)) => {
                seg.reader.touch(store);
                zlib.used = zlib.used.saturating_add(seg.data_end.saturating_sub(HEADER));
                zlib.segments.push(seg);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(id, %error, "dstorage store: skipping unavailable zlib segment");
            }
        }
    }
    if store.zlib_auto_cap {
        zlib.cap = default_zlib_cap(zlib.used, crate::modules::storage::disk_free(dir));
    }
    Ok(())
}

enum WriteOutcome {
    Stored,
    Duplicate,
    OverCap,
    Oversized,
}

const WRITE_INDEX_BATCH: usize = 32;

#[derive(Default)]
struct IndexBatch {
    records: Vec<u8>,
    pending: Vec<(Key, Loc)>,
}

/// On a PC with few cores the writer's checksums and writes of whole entries
/// stand back in play (`XIAOHU_FEW_CORES_QUIET`). Only these: no lock of the
/// store is held or taken while the answer lives. The storage readers want the
/// index's, the queue's and the pending entries', and in a load they can stand
/// at normal priority.
fn stand_back_in_play() -> xiaohu_core::few_cores::StoodBack {
    xiaohu_core::few_cores::stand_back(xiaohu_gpu::pipeline::world_reached())
}

/// Writes data first. The writer publishes its index records as a group.
fn stage_entry(
    store: &Store,
    files: &mut Files,
    entry: &Entry,
    write_buf: &mut Vec<u8>,
    batch: &mut IndexBatch,
) -> std::io::Result<WriteOutcome> {
    if store.zlib_lru && entry.key.plain_zlib() {
        let dir = store.data.parent().unwrap_or(Path::new("."));
        return append_zlib_entry(store, files, dir, entry, write_buf);
    }
    if batch.pending.iter().any(|(key, _)| *key == entry.key)
        || store.index.read().unwrap_or_else(|e| e.into_inner()).contains_key(&entry.key)
    {
        return Ok(WriteOutcome::Duplicate);
    }
    let bytes = &entry.bytes;
    let (Ok(path_len), Ok(len)) = (u32::try_from(entry.path.len()), u32::try_from(bytes.len())) else {
        return Ok(WriteOutcome::Oversized);
    };
    let _back = stand_back_in_play();
    let loc = Loc {
        segment: None,
        offset: files.data_end,
        path_len,
        len,
        crc: zlib_rs::crc32::crc32(0, bytes),
    };
    if files.data_end.saturating_add(loc.record_len()) > store.cap {
        return Ok(WriteOutcome::OverCap);
    }
    let head_len = RECORD_HEAD + entry.path.len();
    let merge = bytes.len() <= WRITE_MERGE_MAX;
    write_buf.clear();
    write_buf.try_reserve(if merge { head_len + bytes.len() } else { head_len })
        .map_err(|_| std::io::ErrorKind::OutOfMemory)?;
    batch.records.try_reserve(INDEX_RECORD).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
    batch.pending.try_reserve(1).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
    write_buf.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
    write_buf.extend_from_slice(&loc.path_len.to_le_bytes());
    write_buf.extend_from_slice(&entry.key.0);
    write_buf.extend_from_slice(entry.path.as_bytes());
    if merge {
        write_buf.extend_from_slice(bytes);
    }
    let mut record = [0u8; INDEX_RECORD];
    record[..KEY].copy_from_slice(&entry.key.0);
    record[KEY..KEY + 8].copy_from_slice(&loc.offset.to_le_bytes());
    record[KEY + 8..KEY + 12].copy_from_slice(&loc.path_len.to_le_bytes());
    record[KEY + 12..KEY + 16].copy_from_slice(&loc.len.to_le_bytes());
    record[KEY + 16..KEY + 20].copy_from_slice(&loc.crc.to_le_bytes());
    let own = zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]);
    record[INDEX_RECORD - 4..].copy_from_slice(&own.to_le_bytes());

    if merge {
        write_all_at(&files.data, write_buf, loc.offset)?;
    } else {
        write_all_at(&files.data, write_buf, loc.offset)?;
        write_all_at(&files.data, bytes, loc.offset + head_len as u64)?;
    }
    let record_len = loc.record_len();
    batch.records.extend_from_slice(&record);
    batch.pending.push((entry.key, loc));
    if write_buf.capacity() > SCRATCH_RETAIN_CAP {
        *write_buf = Vec::new();
    }
    files.data_end += record_len;
    Ok(WriteOutcome::Stored)
}

impl IndexBatch {
    fn publish(&mut self, store: &Store, files: &mut Files) -> std::io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        // Every referenced data record has already been written. Do not
        // publish to readers, or advance the index cursor, on a write error.
        write_all_at(&files.index, &self.records, files.index_end)?;
        files.index_end += self.records.len() as u64;
        self.records.clear();
        let count = self.pending.len() as u64;
        let mut bytes = 0u64;
        let entries = {
            let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
            index.try_reserve(self.pending.len()).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
            for (key, loc) in self.pending.drain(..) {
                bytes += u64::from(loc.len);
                index.insert(key, loc);
            }
            index.len()
        };
        STORED.fetch_add(count, Relaxed);
        STORED_BYTES.fetch_add(bytes, Relaxed);
        ENTRIES.store(entries as u64, Relaxed);
        DATA_END.store(files.data_end, Relaxed);
        Ok(())
    }
}

#[cfg(test)]
fn append_entry(
    store: &Store,
    files: &mut Files,
    entry: &Entry,
    write_buf: &mut Vec<u8>,
) -> std::io::Result<WriteOutcome> {
    let mut batch = IndexBatch::default();
    let result = stage_entry(store, files, entry, write_buf, &mut batch)?;
    batch.publish(store, files)?;
    Ok(result)
}

/// Appends one plain-zlib entry to the active rotated segment, opening a new
/// segment and evicting the least recently used closed segment(s) when the
/// plain-zlib budget is reached (`XIAOHU_DSTORAGE_ZLIB_LRU=1`).
fn append_zlib_entry(
    store: &Store,
    files: &mut Files,
    dir: &Path,
    entry: &Entry,
    write_buf: &mut Vec<u8>,
) -> std::io::Result<WriteOutcome> {
    files.zlib.retry_unlink(dir);
    if store.index.read().unwrap_or_else(|e| e.into_inner()).contains_key(&entry.key) {
        return Ok(WriteOutcome::Duplicate);
    }
    let bytes = &entry.bytes;
    let (Ok(path_len), Ok(len)) = (u32::try_from(entry.path.len()), u32::try_from(bytes.len())) else {
        return Ok(WriteOutcome::Oversized);
    };
    let record_len = RECORD_HEAD as u64 + u64::from(path_len) + u64::from(len);
    if record_len > files.zlib.cap {
        return Ok(WriteOutcome::OverCap);
    }
    // With less room than a segment may hold, the active one is closed when it
    // has all of it: only a closed one can be given up for new entries.
    let segment_bytes = store.segment_bytes.min(files.zlib.cap);
    let fits_active = files
        .zlib
        .segments
        .last()
        .is_some_and(|seg| seg.data_end.saturating_add(record_len) <= HEADER + segment_bytes);
    if !fits_active {
        // Closing the current active segment makes all existing segments
        // eligible for LRU eviction before opening the next generation.
        while files.zlib.used.saturating_add(record_len) > files.zlib.cap {
            let closed = files.zlib.segments.len();
            if !files.zlib.retire_lru(store, dir, closed) {
                return Ok(WriteOutcome::OverCap);
            }
        }
        let id = files.zlib.next_id;
        files.zlib.next_id = files.zlib.next_id.saturating_add(1);
        let seg = open_zlib_segment(dir, id, &files.header, true)?;
        seg.reader.touch(store);
        files.zlib.segments.push(seg);
        ZLIB_SEGMENTS_OPENED.fetch_add(1, Relaxed);
    } else {
        while files.zlib.used.saturating_add(record_len) > files.zlib.cap {
            let closed = files.zlib.segments.len().saturating_sub(1);
            if !files.zlib.retire_lru(store, dir, closed) {
                return Ok(WriteOutcome::OverCap);
            }
        }
    }

    let back = stand_back_in_play();
    let seg = files.zlib.segments.last_mut().expect("active zlib segment");
    let loc = Loc {
        segment: Some(Arc::clone(&seg.reader)),
        offset: seg.data_end,
        path_len,
        len,
        crc: zlib_rs::crc32::crc32(0, bytes),
    };
    let head_len = RECORD_HEAD + entry.path.len();
    let merge = bytes.len() <= WRITE_MERGE_MAX;
    write_buf.clear();
    write_buf.try_reserve(if merge { head_len + bytes.len() } else { head_len })
        .map_err(|_| std::io::ErrorKind::OutOfMemory)?;
    seg.keys.try_reserve(1).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
    write_buf.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
    write_buf.extend_from_slice(&loc.path_len.to_le_bytes());
    write_buf.extend_from_slice(&entry.key.0);
    write_buf.extend_from_slice(entry.path.as_bytes());
    if merge {
        write_buf.extend_from_slice(bytes);
    }
    let mut record = [0u8; INDEX_RECORD];
    record[..KEY].copy_from_slice(&entry.key.0);
    record[KEY..KEY + 8].copy_from_slice(&loc.offset.to_le_bytes());
    record[KEY + 8..KEY + 12].copy_from_slice(&loc.path_len.to_le_bytes());
    record[KEY + 12..KEY + 16].copy_from_slice(&loc.len.to_le_bytes());
    record[KEY + 16..KEY + 20].copy_from_slice(&loc.crc.to_le_bytes());
    let own = zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]);
    record[INDEX_RECORD - 4..].copy_from_slice(&own.to_le_bytes());

    if merge {
        write_all_at(&seg.data, write_buf, loc.offset)?;
    } else {
        write_all_at(&seg.data, write_buf, loc.offset)?;
        write_all_at(&seg.data, bytes, loc.offset + head_len as u64)?;
    }
    write_all_at(&seg.index, &record, seg.index_end)?;
    if write_buf.capacity() > SCRATCH_RETAIN_CAP {
        *write_buf = Vec::new();
    }
    seg.data_end += record_len;
    seg.index_end += INDEX_RECORD as u64;
    seg.keys.push(entry.key);
    seg.reader.touch(store);
    files.zlib.used = files.zlib.used.saturating_add(record_len);
    drop(back);

    let entries = {
        let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
        index.try_reserve(1).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
        index.insert(entry.key, loc);
        index.len()
    };
    ZLIB_STORED.fetch_add(1, Relaxed);
    ZLIB_STORED_BYTES.fetch_add(u64::from(len), Relaxed);
    ENTRIES.store(entries as u64, Relaxed);
    files.zlib.publish();
    Ok(WriteOutcome::Stored)
}

/// Ensures the drive has [`KEEP_FREE`] room for a plain-zlib record of `len`
/// bytes, retiring closed LRU zlib segments and re-checking free space until
/// room is actually available or no closed segments remain.
fn ensure_zlib_room(
    zlib_room: &mut Room,
    bcpack_room: &mut Room,
    mut used: u64,
    len: u64,
    mut free: impl FnMut() -> Option<u64>,
    mut retire_one: impl FnMut() -> Option<u64>,
) -> bool {
    loop {
        if zlib_room.allows(used, len, &mut free) {
            return true;
        }
        let Some(next_used) = retire_one() else {
            return false;
        };
        used = next_used;
        // Reclaiming a segment changes disk free space and lowers `files.zlib.used`,
        // so force a fresh sample on both rooms and re-check before writing.
        *zlib_room = Room::new();
        *bcpack_room = Room::new();
    }
}

/// The writer: appends each queued entry not already stored, data record
/// first, then its index record, then makes it visible. Stops cleanly after
/// any write error so late-enqueued entries do not overwrite or spam logs.
fn write(store: &Store, mut files: Files) {
    let mut write_buf = Vec::new();
    let mut batch = IndexBatch::default();
    let mut entries = Vec::new();
    let mut bcpack_room = Room::new();
    let mut zlib_room = Room::new();
    let dir = store.data.parent().map(Path::to_path_buf).unwrap_or_default();
    loop {
        {
            let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if !WRITING.load(Acquire) {
                    return;
                }
                match queue.pop_front() {
                    Some(entry) => {
                        entries.push(entry);
                        break;
                    }
                    None => queue = store.wake.wait(queue).unwrap_or_else(|e| e.into_inner()),
                }
            }
            for _ in 1..WRITE_INDEX_BATCH {
                let Some(entry) = queue.pop_front() else { break };
                entries.push(entry);
            }
        }
        for kept in &entries {
            let entry = &kept.entry;
            let plain_zlib = store.zlib_lru && entry.key.plain_zlib();
            let len = (RECORD_HEAD + entry.path.len() + entry.bytes.len()) as u64;
            if plain_zlib {
                // Reclaim closed LRU zlib segments and re-check until free space
                // is above KEEP_FREE or no closed segments remain.
                let zlib_look_before = zlib_room.look_at;
                let allowed = ensure_zlib_room(
                    &mut zlib_room,
                    &mut bcpack_room,
                    files.zlib.used,
                    len,
                    || crate::modules::storage::disk_free(&dir),
                    || {
                        let closed = files.zlib.segments.len().saturating_sub(1);
                        files.zlib.retire_lru(store, &dir, closed).then_some(files.zlib.used)
                    },
                );
                if zlib_room.look_at != zlib_look_before {
                    bcpack_room = Room::new();
                }
                if !allowed {
                    OVER_CAP.fetch_add(1, Relaxed);
                    continue;
                }
            } else {
                let bcpack_look_before = bcpack_room.look_at;
                let allowed = bcpack_room.allows(files.data_end, len, || crate::modules::storage::disk_free(&dir));
                if bcpack_room.look_at != bcpack_look_before {
                    zlib_room = Room::new();
                }
                if !allowed {
                    if !FULL.swap(true, Relaxed) {
                        tracing::warn!(
                            dir = %dir.display(),
                            gb = files.data_end >> 30,
                            keep_free_gb = KEEP_FREE >> 30,
                            "dstorage store: its drive is nearly full; nothing more is stored"
                        );
                    }
                    OVER_CAP.fetch_add(1, Relaxed);
                    continue;
                }
            }
            let zlib_used_before = files.zlib.used;
            match stage_entry(store, &mut files, entry, &mut write_buf, &mut batch) {
                Ok(WriteOutcome::Stored) => {
                    if plain_zlib && files.zlib.used < zlib_used_before {
                        // Cap-driven LRU retirement inside `append_zlib_entry` lowered
                        // `files.zlib.used`; reset `zlib_room` so its `look_at` tracks it.
                        zlib_room = Room::new();
                    }
                }
                Ok(WriteOutcome::Duplicate) => {
                    DUPLICATES.fetch_add(1, Relaxed);
                }
                Ok(WriteOutcome::OverCap) => {
                    if !plain_zlib && !FULL.swap(true, Relaxed) {
                        tracing::debug!(
                            cap_gb = store.cap >> 30,
                            "dstorage store: full (XIAOHU_DSTORAGE_CACHE_GB); nothing more is stored"
                        );
                    }
                    OVER_CAP.fetch_add(1, Relaxed);
                }
                Ok(WriteOutcome::Oversized) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Err(error) => {
                    tracing::warn!(%error, "dstorage store: a write failed; nothing more is stored in this run");
                    return;
                }
            }
        }
        if let Err(error) = batch.publish(store, &mut files) {
            tracing::warn!(%error, "dstorage store: an index write failed; nothing more is stored in this run");
            return;
        }
        entries.clear();
    }
}

/// A file the title opened, as the store tells it apart: its path as the
/// title gave it (lower case), its size and its modification time.
pub(crate) struct FileId {
    path: Arc<str>,
    path_hash: u64,
    size: u64,
    time: u64,
}

impl FileId {
    /// The title's path as it opened the file (lower case).
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// The file's size in bytes.
    pub(crate) fn size(&self) -> u64 {
        self.size
    }

    pub(crate) fn of(path: &str, file: &std::fs::File) -> Option<FileId> {
        let meta = file.metadata().ok()?;
        let path: Arc<str> = path.to_lowercase().into();
        Some(FileId {
            path_hash: fnv(path.as_bytes()),
            path,
            size: meta.file_size(),
            time: meta.last_write_time(),
        })
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// What decides a request's decoded bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; KEY]);

impl Hash for Key {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        for chunk in self.0.chunks_exact(8) {
            state.write_u64(u64::from_le_bytes(chunk.try_into().unwrap_or_default()));
        }
    }
}

impl Key {
    fn of(file: &FileId, request: &Request) -> Key {
        let mut key = [0u8; KEY];
        let decoding = request.options & (ZLIB | BCPACK);
        let intermediate = if decoding & ZLIB != 0 { request.intermediate_size } else { 0 };
        let words = [file.path_hash, file.size, file.time, request.offset];
        for (i, w) in words.iter().enumerate() {
            key[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        let small = [request.source_size, intermediate, request.destination_size, decoding as u32];
        for (i, w) in small.iter().enumerate() {
            key[32 + i * 4..36 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        Key(key)
    }

    #[inline]
    fn plain_zlib(&self) -> bool {
        let decoding = u32::from_le_bytes(self.0[44..48].try_into().unwrap_or_default());
        (decoding & ZLIB as u32 != 0) && (decoding & BCPACK as u32 == 0)
    }
}

/// A request the store could serve or keep.
pub(crate) struct Wanted<'a> {
    key: Key,
    file: &'a FileId,
}

#[inline]
fn request_admitted(request: &Request, zlib_lru: bool) -> bool {
    if request.options & BCPACK != 0 {
        return true;
    }
    zlib_lru && (request.options & ZLIB != 0) && request.destination_size >= ZLIB_STORE_MIN_BYTES
}

/// The store's interest in a request: any BCPack request (with or without
/// zlib) from a known file, plus plain-zlib requests `>= 16 KiB` when
/// `XIAOHU_DSTORAGE_ZLIB_LRU=1` is enabled.
pub(crate) fn wanted<'a>(request: &Request, file: Option<&'a FileId>) -> Option<Wanted<'a>> {
    if !request_admitted(request, xiaohu_gpu::dstorage_zlib_lru()) {
        return None;
    }
    match STATE.load(Acquire) {
        LOADING | READY => {}
        _ => return None,
    }
    if request.options & MEMORY_SOURCE != 0 {
        MEMORY.fetch_add(1, Relaxed);
        return None;
    }
    let Some(file) = file else {
        UNKNOWN_FILE.fetch_add(1, Relaxed);
        return None;
    };
    Some(Wanted {
        key: Key::of(file, request),
        file,
    })
}

/// Whether the store answers `request` of `file`: then nothing of it is read
/// from the title's file. The caller holds the scheduler's lock, so an index
/// that is being written to is not waited for: the answer is yes, and the
/// request goes alone as it always did.
pub(super) fn holds(request: &Request, file: Option<&FileId>) -> bool {
    if STATE.load(Acquire) != READY {
        return false;
    }
    let (Some(store), Some(file)) = (STORE.get(), file) else { return false };
    holds_in(store, request, file)
}

fn holds_in(store: &Store, request: &Request, file: &FileId) -> bool {
    store.index.try_read().map_or(true, |index| index.contains_key(&Key::of(file, request)))
}

/// Per-thread reader handle and reusable scratch buffer for cache hits.
struct Reader {
    open: Option<(PathBuf, std::fs::File)>,
    scratch: Vec<u8>,
}

impl Reader {
    const fn new() -> Self {
        Self {
            open: None,
            scratch: Vec::new(),
        }
    }

    fn file_for(&mut self, path: &Path) -> Option<&std::fs::File> {
        let matches = self.open.as_ref().is_some_and(|(p, _)| p == path);
        if !matches {
            self.open = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(path)
                .ok()
                .map(|file| (path.to_path_buf(), file));
        }
        self.open.as_ref().map(|(_, file)| file)
    }

    fn return_scratch(&mut self, buf: Vec<u8>) {
        if buf.capacity() <= SCRATCH_RETAIN_CAP && buf.capacity() > self.scratch.capacity() {
            self.scratch = buf;
        }
    }
}

thread_local! {
    static READER: RefCell<Reader> = const { RefCell::new(Reader::new()) };
}

/// Lets an idle worker trim its cache buffer without losing the open file.
pub(super) fn with_reader_scratch(f: impl FnOnce(&mut Vec<u8>)) {
    READER.with_borrow_mut(|reader| f(&mut reader.scratch));
}

/// A stored result read back: the thread-local scratch buffer returned on
/// drop, and the slice of decoded bytes inside it.
pub(crate) struct Stored {
    record: Vec<u8>,
    start: usize,
    end: usize,
}

impl Stored {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.record[self.start..self.end]
    }
}

impl Drop for Stored {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.record);
        if buf.capacity() <= SCRATCH_RETAIN_CAP && !buf.is_empty() {
            let _ = READER.try_with(|cell| {
                if let Ok(mut reader) = cell.try_borrow_mut() {
                    reader.return_scratch(buf);
                }
            });
        }
    }
}

pub(super) fn grow_zeroed(buf: &mut Vec<u8>, need: usize) -> std::io::Result<()> {
    if buf.len() < need {
        buf.try_reserve_exact(need - buf.len()).map_err(|_| std::io::ErrorKind::OutOfMemory)?;
        buf.resize(need, 0);
    }
    Ok(())
}

fn copy_for_cache(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).ok()?;
    copy.extend_from_slice(bytes);
    Some(copy)
}

/// A missing handle or scratch buffer is temporary. Only a bad record
/// is dropped from the index.
#[derive(Debug)]
enum Unread {
    NoReader,
    Bad,
}

/// A pending write owns its key and byte budget until the writer finishes
/// or the request is abandoned, including while copying the decoded bytes.
pub(crate) struct Kept {
    entry: Entry,
    pending: Arc<Mutex<Pending>>,
    reserved: u64,
}

impl Kept {
    /// Hand the decoded bytes to the writer after the destination succeeds.
    pub(crate) fn put(self) {
        let Some(store) = STORE.get() else { return };
        let _ = enqueue_entry(store, &WRITING, self);
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.keys.remove(&self.entry.key);
        pending.bytes -= self.reserved;
    }
}

impl Wanted<'_> {
    /// The stored result, checked, if there is one.
    pub(crate) fn get(&self) -> Option<Stored> {
        if STATE.load(Acquire) != READY {
            UNREADY.fetch_add(1, Relaxed);
            return None;
        }
        let store = STORE.get()?;
        self.get_from(store)
    }

    fn get_from(&self, store: &Store) -> Option<Stored> {
        let plain_zlib = self.key.plain_zlib();
        let Some(loc) = store.index.read().unwrap_or_else(|e| e.into_inner()).get(&self.key).cloned() else {
            if plain_zlib {
                ZLIB_MISSES.fetch_add(1, Relaxed);
            } else {
                MISSES.fetch_add(1, Relaxed);
            }
            return None;
        };
        match self.read(store, &loc) {
            Ok(stored) => {
                if let Some(seg) = &loc.segment {
                    seg.touch(store);
                    ZLIB_HITS.fetch_add(1, Relaxed);
                    ZLIB_HIT_BYTES.fetch_add(u64::from(loc.len), Relaxed);
                } else {
                    HITS.fetch_add(1, Relaxed);
                    HIT_BYTES.fetch_add(u64::from(loc.len), Relaxed);
                }
                Some(stored)
            }
            Err(Unread::NoReader) => {
                UNREADY.fetch_add(1, Relaxed);
                None
            }
            Err(Unread::Bad) => {
                BAD.fetch_add(1, Relaxed);
                let mut index = store.index.write().unwrap_or_else(|e| e.into_inner());
                if index.get(&self.key) == Some(&loc) {
                    index.remove(&self.key);
                }
                None
            }
        }
    }

    /// Reads and checks the record at `loc`, through this thread's own
    /// handle on `data.bin` (BCPack) or the pinned share-delete segment reader
    /// (rotated plain-zlib) and reusable scratch buffer.
    fn read(&self, store: &Store, loc: &Loc) -> Result<Stored, Unread> {
        let need = loc.record_len() as usize;
        let (mut record, read) = READER.with(|cell| {
            let mut reader = cell.borrow_mut();
            let mut record = std::mem::take(&mut reader.scratch);
            if grow_zeroed(&mut record, need).is_err() {
                reader.return_scratch(record);
                return (Vec::new(), None);
            }
            if let Some(seg) = &loc.segment {
                let ok = read_all_at(seg.reader(), &mut record[..need], loc.offset).is_ok();
                (record, Some(ok))
            } else {
                let Some(file) = reader.file_for(&store.data) else {
                    reader.return_scratch(record);
                    return (Vec::new(), None);
                };
                let ok = read_all_at(file, &mut record[..need], loc.offset).is_ok();
                (record, Some(ok))
            }
        });
        let Some(read) = read else {
            return Err(Unread::NoReader);
        };
        let start = RECORD_HEAD + loc.path_len as usize;
        let slice = &record[..need];
        let ok = read
            && slice[..4] == RECORD_MAGIC.to_le_bytes()
            && slice[4..8] == loc.path_len.to_le_bytes()
            && slice[8..RECORD_HEAD] == self.key.0
            && slice[RECORD_HEAD..start] == *self.file.path.as_bytes()
            && zlib_rs::crc32::crc32(0, &slice[start..]) == loc.crc;
        if ok {
            Ok(Stored { record, start, end: need })
        } else {
            READER.with(|cell| cell.borrow_mut().return_scratch(std::mem::take(&mut record)));
            Err(Unread::Bad)
        }
    }

    /// A copy of `bytes` for the writer, if its queue has room for them.
    pub(crate) fn keep(&self, bytes: &[u8]) -> Option<Kept> {
        if !WRITING.load(Acquire) || STATE.load(Acquire) == FAILED {
            return None;
        }
        if !self.key.plain_zlib() && FULL.load(Relaxed) {
            OVER_CAP.fetch_add(1, Relaxed);
            return None;
        }
        self.keep_in(STORE.get()?, bytes, copy_for_cache)
    }

    fn keep_in(&self, store: &Store, bytes: &[u8], copy: impl FnOnce(&[u8]) -> Option<Vec<u8>>) -> Option<Kept> {
        let n = bytes.len() as u64;
        let mut pending = store.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.keys.len() >= queue_keys() || n > queue_bytes().saturating_sub(pending.bytes) {
            DROPPED.fetch_add(1, Relaxed);
            return None;
        }
        pending.keys.try_reserve(1).ok()?;
        if !pending.keys.insert(self.key) {
            DUPLICATES.fetch_add(1, Relaxed);
            return None;
        }
        pending.bytes += n;
        drop(pending);

        // Arm Drop before allocating. No pending lock across the
        // index lookup, payload copy or enqueue.
        let mut kept = Kept {
            entry: Entry { key: self.key, path: self.file.path.clone(), bytes: Vec::new() },
            pending: Arc::clone(&store.pending),
            reserved: n,
        };
        // A write may have finished between the miss and this reservation.
        // The writer still checks for records loaded during startup.
        if store.index.read().unwrap_or_else(|e| e.into_inner()).contains_key(&self.key) {
            DUPLICATES.fetch_add(1, Relaxed);
            return None;
        }
        kept.entry.bytes = copy(bytes)?;
        Some(kept)
    }

    /// The check's result: the stored bytes against a decode of the same
    /// request (`None`: the decode failed). The first mismatches are said.
    pub(crate) fn checked(&self, request: &Request, stored: &[u8], decoded: Option<&[u8]>) {
        CHECKED.fetch_add(1, Relaxed);
        if decoded == Some(stored) {
            return;
        }
        let n = DIFFERENT.fetch_add(1, Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            let first = decoded.map(|d| d.iter().zip(stored).position(|(a, b)| a != b));
            tracing::warn!(
                mismatches = n,
                path = &*self.file.path,
                offset = request.offset,
                source_size = request.source_size,
                destination_size = request.destination_size,
                options = format_args!("{:#x}", request.options),
                stored = stored.len(),
                decoded = ?decoded.map(<[u8]>::len),
                first_difference = ?first,
                "dstorage store: a stored result differs from its decode"
            );
        }
    }
}

/// The store's line of the diagnostics report.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let take = |a: &AtomicU64| a.swap(0, Relaxed);
    let state = match STATE.load(Acquire) {
        OFF => "off",
        LOADING => "being read",
        READY if FULL.load(Relaxed) => "full",
        READY if !WRITING.load(Acquire) => "on, not writing",
        READY => "on",
        _ => "failed",
    };
    let mb = |b: u64| b as f64 / 1e6;
    tracing::debug!(
        "dstorage store ({state}): BCPack requests served {} ({:.1} MB), not found {}, bad entries {}, \
         not looked up: memory source {}, store not read yet {}, file not known {}; stored {} ({:.1} MB), \
         pending or already stored {}, not stored: writer's queue full {}, over the cap {}; in the store {} entries, \
         {:.2} GB; checked {}, different {}",
        take(&HITS),
        mb(take(&HIT_BYTES)),
        take(&MISSES),
        take(&BAD),
        take(&MEMORY),
        take(&UNREADY),
        take(&UNKNOWN_FILE),
        take(&STORED),
        mb(take(&STORED_BYTES)),
        take(&DUPLICATES),
        take(&DROPPED),
        take(&OVER_CAP),
        ENTRIES.load(Relaxed),
        DATA_END.load(Relaxed) as f64 / 1e9,
        take(&CHECKED),
        take(&DIFFERENT),
    );
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_bytes_scales_with_host_ram() {
        const GIB: u64 = 1 << 30;
        assert_eq!(queue_bytes_for_ram(16 * GIB), 64 << 20);
        assert_eq!(queue_bytes_for_ram(19 * GIB), 64 << 20);
        assert_eq!(queue_bytes_for_ram(20 * GIB), 128 << 20);
        assert_eq!(queue_bytes_for_ram(32 * GIB), 128 << 20);
        assert_eq!(queue_bytes_for_ram(43 * GIB), 128 << 20);
        assert_eq!(queue_bytes_for_ram(44 * GIB), 256 << 20);
        assert_eq!(queue_bytes_for_ram(64 * GIB), 256 << 20);
        assert_eq!(queue_bytes_for_ram(0), 256 << 20);
    }

    const GB: u64 = 1 << 30;

    #[test]
    fn the_store_leaves_its_drive_keep_free() {
        // 12 GB free with 3 GB stored: 2 GB more may go, the rest stays free.
        let mut room = Room::new();
        assert!(room.allows(3 * GB, GB, || Some(12 * GB)));
        assert!(room.allows(3 * GB + (64 << 20), 128 << 20, || unreachable!("looked again too soon")));
        let mut room = Room::new();
        assert!(!room.allows(3 * GB, 2 * GB + 1, || Some(12 * GB)));
        // Already short of KEEP_FREE: nothing more.
        let mut room = Room::new();
        assert!(!room.allows(0, 1, || Some(KEEP_FREE - 1)));
    }

    #[test]
    fn free_space_is_looked_at_again_after_look_every() {
        let mut room = Room::new();
        let mut looks = 0;
        let mut free = |gb: u64| {
            looks += 1;
            Some(gb * GB)
        };
        assert!(room.allows(0, 1 << 20, || free(100)));
        // Within LOOK_EVERY of the last look: the limit then still holds.
        assert!(room.allows(LOOK_EVERY - (1 << 20), 1 << 20, || free(0)));
        // Past it: the drive has filled up from elsewhere since.
        assert!(!room.allows(LOOK_EVERY, 1 << 20, || free(KEEP_FREE / GB)));
        assert_eq!(looks, 2);
    }

    #[test]
    fn a_drive_whose_free_space_is_unknown_takes_nothing_more() {
        let mut room = Room::new();
        assert!(!room.allows(5 * GB, 1, || None));
    }

    #[test]
    fn zlib_and_bcpack_rooms_stay_separate_and_recheck_after_retire() {
        // Separate room accounting: 6 GiB of plain-zlib usage must not inflate
        // BCPack's room limit/look_at and blind it to a low-disk drive.
        let mut bcpack_room = Room::new();
        let mut zlib_room = Room::new();
        assert!(ensure_zlib_room(
            &mut zlib_room,
            &mut bcpack_room,
            6 * GB,
            1 << 20,
            || Some(12 * GB),
            || unreachable!("plenty of free space"),
        ));
        assert!(
            !bcpack_room.allows(1 * GB, 1 << 20, || Some(KEEP_FREE - 1)),
            "BCPack room must sample disk_free independently and enforce KEEP_FREE"
        );

        // Retiring segments must re-check room.allows before allowing a write:
        // Case 1: 128 MiB short of KEEP_FREE; retiring one 256 MiB segment is enough.
        let mut zlib_room = Room::new();
        let mut bcpack_room = Room::new();
        let mut used = 1 * GB;
        let free_bytes = std::cell::Cell::new(KEEP_FREE - (128 << 20));
        let mut closed_segments = 2usize;
        let mut retired = 0usize;
        assert!(ensure_zlib_room(
            &mut zlib_room,
            &mut bcpack_room,
            used,
            1 << 20,
            || Some(free_bytes.get()),
            || {
                if closed_segments == 0 {
                    return None;
                }
                closed_segments -= 1;
                retired += 1;
                used -= 256 << 20;
                free_bytes.set(free_bytes.get() + (256 << 20));
                Some(used)
            },
        ));
        assert_eq!(retired, 1);

        // Case 2: 1 GiB short of KEEP_FREE with only 512 MiB of closed segments;
        // retiring both still leaves disk under KEEP_FREE, so write must be refused.
        let mut zlib_room = Room::new();
        let mut bcpack_room = Room::new();
        let mut used = 768 << 20;
        let free_bytes = std::cell::Cell::new(KEEP_FREE - GB);
        let mut closed_segments = 2usize;
        let mut retired = 0usize;
        assert!(!ensure_zlib_room(
            &mut zlib_room,
            &mut bcpack_room,
            used,
            1 << 20,
            || Some(free_bytes.get()),
            || {
                if closed_segments == 0 {
                    return None;
                }
                closed_segments -= 1;
                retired += 1;
                used -= 256 << 20;
                free_bytes.set(free_bytes.get() + (256 << 20));
                Some(used)
            },
        ));
        assert_eq!(retired, 2);
    }
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Relaxed);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "xiaohu-dstorage-store-{label}-{}-{stamp}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = READER.try_with(|cell| {
                if let Ok(mut reader) = cell.try_borrow_mut()
                    && reader.open.as_ref().is_some_and(|(p, _)| p.starts_with(&self.0))
                {
                    reader.open = None;
                }
            });
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fake_file(path: &str) -> FileId {
        let lower: Arc<str> = path.to_lowercase().into();
        FileId {
            path_hash: fnv(lower.as_bytes()),
            path: lower,
            size: 123_456,
            time: 789_012,
        }
    }

    fn fake_key(file: &FileId, offset: u64, len: u32) -> Key {
        Key::of(file, &fake_request(offset, len))
    }

    fn fake_request(offset: u64, len: u32) -> Request {
        Request {
            options: BCPACK,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: len,
            source: std::ptr::null(),
            offset,
            source_size: len / 2,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    #[test]
    fn the_store_says_what_it_answers_and_never_waits_to_say_it() {
        let dir = TempDir::new("holds");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let (file, other) = (fake_file("test.rpf"), fake_file("other.rpf"));
        let entry = make_entry(&file, 0x1000, vec![7; 32]);
        append_entry(&store, &mut files, &entry, &mut Vec::new()).expect("write");
        assert!(holds_in(&store, &fake_request(0x1000, 32), &file));
        assert!(!holds_in(&store, &fake_request(0x2000, 32), &file));
        assert!(!holds_in(&store, &fake_request(0x1000, 32), &other));
        let _writing = store.index.write().unwrap();
        assert!(holds_in(&store, &fake_request(0x2000, 32), &file), "not joined rather than waited for");
    }

    #[test]
    fn only_a_drive_that_seeks_changes_what_the_store_does_and_only_when_asked() {
        use OnSeekingDrive::*;
        for asked in [None, Some("1"), Some("read"), Some("0")] {
            assert_eq!(on_seeking_drive(asked, Some(false)), ServesAndKeeps);
            assert_eq!(on_seeking_drive(asked, None), ServesAndKeeps);
        }
        let on_a_disk = |asked| on_seeking_drive(asked, Some(true));
        assert_eq!([None, Some(""), Some("1"), Some("on")].map(on_a_disk), [ServesAndKeeps; 4]);
        assert_eq!(on_a_disk(Some(" Read ")), Serves);
        assert_eq!(["0", "off", "FALSE", "no"].map(|v| on_a_disk(Some(v))), [Off; 4]);
    }

    #[test]
    fn the_drives_switch_is_read_in_quotes_and_by_its_old_name() {
        let asked = |new: Option<&str>, old: Option<&str>| asked_of([new, old].map(|v| v.map(str::to_owned)));
        assert_eq!(asked(None, None), None);
        assert_eq!(asked(Some("read"), Some("0")).as_deref(), Some("read"));
        assert_eq!(asked(Some(" \"0\" "), None).as_deref(), Some("0"));
        assert_eq!(asked(Some(""), Some("0")).as_deref(), Some("0"));
        assert_eq!(asked(Some("\"\""), Some("\"read\"")).as_deref(), Some("read"));
    }

    /// The names and the lengths of the files in `dir`.
    fn listing(dir: &Path) -> Vec<(String, u64)> {
        let mut found: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.metadata().unwrap().len()))
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_store_told_to_leave_a_seeking_drive_alone_touches_nothing_there() {
        let dir = TempDir::new("hdd-off");
        let (state, writing) = (AtomicU8::new(LOADING), AtomicBool::new(true));
        let store = Store::new(&dir.0, 64 << 20);
        assert!(start(&store, &dir.0, OnSeekingDrive::Off, &state, &writing).unwrap().is_none());
        assert_eq!((state.load(Acquire), writing.load(Acquire)), (FAILED, false));
        assert!(listing(&dir.0).is_empty(), "no file made");

        // One with entries: they are not read into memory.
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("test.rpf");
        append_entry(&store, &mut files, &make_entry(&file, 0x1000, vec![7; 32]), &mut Vec::new()).expect("write");
        drop(files);
        let before = listing(&dir.0);
        let store = Store::new(&dir.0, 64 << 20);
        let (state, writing) = (AtomicU8::new(LOADING), AtomicBool::new(true));
        assert!(start(&store, &dir.0, OnSeekingDrive::Off, &state, &writing).unwrap().is_none());
        assert!(store.index.read().unwrap().is_empty());
        assert_eq!(listing(&dir.0), before);
    }

    #[test]
    fn a_store_that_only_serves_a_seeking_drive_reads_it_and_changes_nothing() {
        let dir = TempDir::new("hdd-read");
        let serve = |store: &Store| {
            let (state, writing) = (AtomicU8::new(LOADING), AtomicBool::new(true));
            let files = start(store, &dir.0, OnSeekingDrive::Serves, &state, &writing);
            (files.map(|files| files.is_some()), state.load(Acquire), writing.load(Acquire))
        };
        let (came, _, writes) = serve(&Store::new(&dir.0, 64 << 20));
        assert!(came.is_err() && !writes && listing(&dir.0).is_empty(), "nothing there: nothing made");

        let kept = Store::new(&dir.0, 64 << 20);
        let mut files = load(&kept, &dir.0).expect("load new store");
        let file = fake_file("test.rpf");
        let entry = make_entry(&file, 0x1000, vec![7; 32]);
        append_entry(&kept, &mut files, &entry, &mut Vec::new()).expect("write");
        // A run that was killed while it wrote.
        write_all_at(&files.index, &[0xAB; 13], files.index_end).expect("torn index");
        write_all_at(&files.data, &[0xCD; 77], files.data_end).expect("unindexed data");
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);
        let before = listing(&dir.0);
        let store = Store::new(&dir.0, 64 << 20);
        let (came, state, writes) = serve(&store);
        assert_eq!((came.unwrap(), state, writes), (false, READY, false));
        assert_eq!(listing(&dir.0), before, "not cut either");
        let wanted = Wanted { key: entry.key, file: &file };
        assert_eq!(wanted.get_from(&store).expect("served").bytes(), &entry.bytes);

        // Made by another decoder: not served, and left for a run that keeps results.
        READER.with(|c| c.borrow_mut().open = None);
        let data = OpenOptions::new().write(true).open(dir.0.join("data.bin")).unwrap();
        write_all_at(&data, &[0xEE; 4], 20).unwrap();
        drop(data);
        assert!(serve(&Store::new(&dir.0, 64 << 20)).0.is_err());
        assert_eq!(listing(&dir.0), before);
    }

    fn make_entry(file: &FileId, offset: u64, payload: Vec<u8>) -> Entry {
        let key = fake_key(file, offset, payload.len() as u32);
        Entry {
            key,
            path: file.path.clone(),
            bytes: payload,
        }
    }

    #[test]
    fn cap_parsing_saturates_without_overflow() {
        assert_eq!(parse_cap_bytes(None), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("0")), 0);
        assert_eq!(parse_cap_bytes(Some(" 64 ")), 64 << 30);
        assert_eq!(parse_cap_bytes(Some("not-a-number")), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("18446744073709551615")), u64::MAX);
    }

    #[test]
    fn a_header_read_error_does_not_authorize_a_rebuild() {
        let dir = TempDir::new("header-read");
        let store = Store::new(&dir.0, 16 << 20);
        let files = load(&store, &dir.0).unwrap();
        let header = files.header;
        drop(files);
        let data = std::fs::File::open(&store.data).unwrap();
        let path = dir.0.join("index.bin");
        let index = OpenOptions::new().write(true).open(&path).unwrap();
        assert!(headers_match(&data, &index, &header).is_err());
        drop(index);
        assert_eq!(std::fs::read(&store.data).unwrap(), header);
        assert_eq!(std::fs::read(&path).unwrap(), header);
        std::fs::write(&path, [0; HEADER as usize]).unwrap();
        drop(data);
        drop(load(&store, &dir.0).unwrap());
        assert_eq!(std::fs::read(path).unwrap(), header);
    }

    #[test]
    fn reopening_a_torn_index_batch_keeps_only_complete_records() {
        let dir = TempDir::new("index-batch-torn");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("test.rpf");
        let a = make_entry(&file, 0x1000, vec![1; 16]);
        let b = make_entry(&file, 0x2000, vec![2; 32]);
        let mut scratch = Vec::new();
        let mut batch = IndexBatch::default();
        for entry in [&a, &b] {
            assert!(matches!(
                stage_entry(&store, &mut files, entry, &mut scratch, &mut batch)
                    .expect("write data records"),
                WriteOutcome::Stored
            ));
        }
        let first_data_end = batch.pending[0].1.record_len() + batch.pending[0].1.offset;
        let first_index_end = files.index_end + INDEX_RECORD as u64;
        write_all_at(&files.index, &batch.records[..INDEX_RECORD + 1], files.index_end)
            .expect("leave a complete index record plus a torn suffix");
        assert!(store.index.read().unwrap().is_empty());
        drop(files);

        let reopened = Store::new(&dir.0, 64 << 20);
        let files = load(&reopened, &dir.0).expect("reload valid index prefix");
        assert_eq!(files.index_end, first_index_end);
        assert_eq!(files.data_end, first_data_end);
        let first = Wanted { key: a.key, file: &file };
        let second = Wanted { key: b.key, file: &file };
        assert_eq!(first.get_from(&reopened).expect("first remains readable").bytes(), &a.bytes);
        assert!(second.get_from(&reopened).is_none());
    }

    #[test]
    fn index_batch_is_invisible_until_published_and_reloads_both_entries() {
        let dir = TempDir::new("index-batch");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("test.rpf");
        let a = make_entry(&file, 0x1000, vec![1; 16]);
        let b = make_entry(&file, 0x2000, vec![2; WRITE_MERGE_MAX + 1]);
        let mut scratch = Vec::new();
        let mut batch = IndexBatch::default();
        let start = files.index_end;

        assert!(matches!(stage_entry(&store, &mut files, &a, &mut scratch, &mut batch).unwrap(), WriteOutcome::Stored));
        assert!(matches!(stage_entry(&store, &mut files, &a, &mut scratch, &mut batch).unwrap(), WriteOutcome::Duplicate));
        assert!(matches!(stage_entry(&store, &mut files, &b, &mut scratch, &mut batch).unwrap(), WriteOutcome::Stored));
        assert_eq!(files.index_end, start);
        assert!(store.index.read().unwrap().is_empty());

        batch.publish(&store, &mut files).expect("publish both entries");
        assert_eq!(files.index_end, start + 2 * INDEX_RECORD as u64);
        assert_eq!(store.index.read().unwrap().len(), 2);
        drop(files);
        let reopened = Store::new(&dir.0, 64 << 20);
        let _files = load(&reopened, &dir.0).expect("reload index");
        assert_eq!(reopened.index.read().unwrap().len(), 2);
        for entry in [&a, &b] {
            let wanted = Wanted { key: entry.key, file: &file };
            assert_eq!(wanted.get_from(&reopened).expect("reloaded bytes").bytes(), &entry.bytes);
        }
    }

    #[test]
    fn roundtrip_write_reload_and_read_small_and_large_entries() {
        let dir = TempDir::new("roundtrip");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("G:\\data\\textures.rpf");

        let small: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(31) & 0xff) as u8).collect();
        let large: Vec<u8> = (0..(WRITE_MERGE_MAX + 8192))
            .map(|i| ((i * 17 + 3) & 0xff) as u8)
            .collect();

        let e_small = make_entry(&file, 0x1000, small.clone());
        let e_large = make_entry(&file, 0x2000, large.clone());
        let mut write_buf = Vec::new();
        assert!(matches!(
            append_entry(&store, &mut files, &e_small, &mut write_buf).expect("write small"),
            WriteOutcome::Stored
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e_small, &mut write_buf).expect("dup small"),
            WriteOutcome::Duplicate
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e_large, &mut write_buf).expect("write large"),
            WriteOutcome::Stored
        ));

        let w_small = Wanted { key: e_small.key, file: &file };
        let w_large = Wanted { key: e_large.key, file: &file };
        assert_eq!(w_small.get_from(&store).expect("hit small").bytes(), small.as_slice());
        assert_eq!(w_large.get_from(&store).expect("hit large").bytes(), large.as_slice());

        // Append torn trailing bytes to both files and verify reload truncates cleanly.
        write_all_at(&files.index, &[0xAB; 13], files.index_end).expect("torn index");
        write_all_at(&files.data, &[0xCD; 77], files.data_end).expect("unindexed data");
        let expected_index_end = files.index_end;
        let expected_data_end = files.data_end;
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let reloaded = Store::new(&dir.0, 64 << 20);
        let reloaded_files = load(&reloaded, &dir.0).expect("reload store");
        assert_eq!(reloaded_files.index_end, expected_index_end);
        assert_eq!(reloaded_files.data_end, expected_data_end);
        assert_eq!(w_small.get_from(&reloaded).expect("reloaded small").bytes(), small.as_slice());
        assert_eq!(w_large.get_from(&reloaded).expect("reloaded large").bytes(), large.as_slice());
    }

    #[test]
    fn reader_scratch_buffer_reused_and_outlier_not_retained() {
        let dir = TempDir::new("scratch");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\mips.rpf");

        let normal = vec![0x5Au8; 256 << 10];
        let outlier = vec![0xA5u8; SCRATCH_RETAIN_CAP + 4096];
        let e_normal = make_entry(&file, 0x100, normal.clone());
        let e_outlier = make_entry(&file, 0x200, outlier.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &e_normal, &mut write_buf).expect("write normal");
        append_entry(&store, &mut files, &e_outlier, &mut write_buf).expect("write outlier");

        READER.with(|c| c.borrow_mut().scratch.clear());
        READER.with(|c| c.borrow_mut().scratch.shrink_to_fit());

        let w_normal = Wanted { key: e_normal.key, file: &file };
        let first_ptr = {
            let s = w_normal.get_from(&store).expect("first read");
            assert_eq!(s.bytes(), normal.as_slice());
            s.record.as_ptr() as usize
        };
        let second_ptr = {
            let s = w_normal.get_from(&store).expect("second read");
            assert_eq!(s.bytes(), normal.as_slice());
            s.record.as_ptr() as usize
        };
        assert_eq!(first_ptr, second_ptr, "steady-state cache hits must reuse the scratch buffer");

        let w_outlier = Wanted { key: e_outlier.key, file: &file };
        {
            let s = w_outlier.get_from(&store).expect("outlier read");
            assert_eq!(s.bytes(), outlier.as_slice());
            assert!(s.record.capacity() > SCRATCH_RETAIN_CAP);
        }
        let retained_cap = READER.with(|c| c.borrow().scratch.capacity());
        assert!(
            retained_cap <= SCRATCH_RETAIN_CAP,
            "oversized buffer ({retained_cap}) must not be retained in TLS"
        );
    }

    #[test]
    fn reader_recovers_after_transient_open_failure() {
        let dir = TempDir::new("recover");
        let store = Store::new(&dir.0, 16 << 20);
        let file = fake_file("G:\\data\\transient.rpf");
        let payload = vec![0x33u8; 4096];
        let entry = make_entry(&file, 0x400, payload.clone());
        let wanted = Wanted { key: entry.key, file: &file };

        // Before `data.bin` exists, `read` returns `NoReader` without permanently
        // poisoning the thread-local reader handle.
        let dummy_loc = Loc {
            segment: None,
            offset: HEADER,
            path_len: file.path.len() as u32,
            len: payload.len() as u32,
            crc: zlib_rs::crc32::crc32(0, &payload),
        };
        assert!(matches!(wanted.read(&store, &dummy_loc), Err(Unread::NoReader)));

        // Once the store is created, the same thread immediately succeeds.
        let mut files = load(&store, &dir.0).expect("load store");
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("write entry");
        let stored = wanted.get_from(&store).expect("reader must recover and hit");
        assert_eq!(stored.bytes(), payload.as_slice());
    }

    #[test]
    fn corrupt_record_evicted_without_affecting_other_keys() {
        let dir = TempDir::new("corrupt");
        let store = Store::new(&dir.0, 16 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\crc.rpf");

        let a = vec![0x11u8; 1024];
        let b = vec![0x22u8; 1024];
        let e_a = make_entry(&file, 0x10, a);
        let e_b = make_entry(&file, 0x20, b.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &e_a, &mut write_buf).expect("write a");
        append_entry(&store, &mut files, &e_b, &mut write_buf).expect("write b");

        // Flip one byte inside `a`'s payload.
        let loc_a = store.index.read().unwrap()[&e_a.key].clone();
        let payload_at = loc_a.offset + (RECORD_HEAD + loc_a.path_len as usize) as u64;
        write_all_at(&files.data, &[0xFF], payload_at).expect("corrupt a");

        let w_a = Wanted { key: e_a.key, file: &file };
        let w_b = Wanted { key: e_b.key, file: &file };
        assert!(w_a.get_from(&store).is_none());
        assert!(!store.index.read().unwrap().contains_key(&e_a.key));
        assert_eq!(w_b.get_from(&store).expect("b intact").bytes(), b.as_slice());
    }

    #[test]
    fn record_len_sums_in_u64_so_corrupt_lengths_cannot_wrap_the_bounds_check() {
        // A corrupt index record with valid own-CRC but u32::MAX lengths.
        let loc = Loc {
            segment: None,
            offset: HEADER,
            path_len: u32::MAX,
            len: u32::MAX,
            crc: 0,
        };
        // The pre-fix sum in usize wrapped on 32-bit (56 + u32::MAX + u32::MAX
        // is 54 mod 2^32), making `offset + record_len()` fit inside a small
        // data file.
        assert_eq!(loc.record_len(), RECORD_HEAD as u64 + 2 * u64::from(u32::MAX));
        assert!(loc.offset.saturating_add(loc.record_len()) > 1024);

        // End to end: load() must reject the record regardless of pointer width.
        let dir = TempDir::new("record-len-u64");
        let store = Store::new(&dir.0, 16 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\wrap.rpf");
        let payload = vec![0x7Eu8; 256];
        let entry = make_entry(&file, 0x100, payload.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("write entry");
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        // Rewrite the single index record with the corrupt lengths, keeping a
        // valid own-CRC over record[..INDEX_RECORD - 4].
        let mut record = vec![0u8; INDEX_RECORD];
        read_all_at(&OpenOptions::new().read(true).open(dir.0.join("index.bin")).expect("open index"), &mut record, HEADER).expect("read record");
        record[KEY + 8..KEY + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        record[KEY + 12..KEY + 16].copy_from_slice(&u32::MAX.to_le_bytes());
        let own = zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]);
        record[INDEX_RECORD - 4..].copy_from_slice(&own.to_le_bytes());
        write_all_at(&OpenOptions::new().write(true).open(dir.0.join("index.bin")).expect("open index"), &record, HEADER).expect("write record");

        let reloaded = Store::new(&dir.0, 16 << 20);
        let files = load(&reloaded, &dir.0).expect("reload store");
        // The corrupt record is rejected: the index holds no entry at all.
        assert!(reloaded.index.read().unwrap().is_empty());
        // The only record was rejected, so the data was cut back to the
        // header: a wrapped `data_end` would have left bytes past it.
        assert_eq!(files.data_end, HEADER);
    }

    #[test]
    fn streaming_index_load_spans_multiple_chunks() {
        let dir = TempDir::new("chunks");
        let count = INDEX_CHUNK_RECORDS + 37;
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\many.rpf");
        let mut write_buf = Vec::new();
        let mut keys = Vec::with_capacity(count);
        for i in 0..count {
            let payload = vec![(i & 0xff) as u8; 64];
            let entry = make_entry(&file, (i as u64) * 64, payload);
            keys.push(entry.key);
            append_entry(&store, &mut files, &entry, &mut write_buf).expect("write");
        }
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let reloaded = Store::new(&dir.0, 64 << 20);
        let _files = load(&reloaded, &dir.0).expect("reload store");
        assert_eq!(reloaded.index.read().unwrap().len(), count);
        for &idx in &[0, INDEX_CHUNK_RECORDS - 1, INDEX_CHUNK_RECORDS, count - 1] {
            let w = Wanted { key: keys[idx], file: &file };
            let got = w.get_from(&reloaded).expect("entry present");
            assert_eq!(got.bytes(), vec![(idx & 0xff) as u8; 64].as_slice());
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_read_and_write_throughput() {
        use std::time::Instant;

        let dir = TempDir::new("bench");
        let store = Store::new(&dir.0, 256 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\bench.rpf");

        // 1. Read benchmark: 512 KiB entry, 1,000 hits (512 MiB total).
        let payload_len = 512 << 10;
        let payload: Vec<u8> = (0..payload_len).map(|i| ((i * 73 + 11) & 0xff) as u8).collect();
        let entry = make_entry(&file, 0x1000, payload);
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("seed");
        let loc = store.index.read().unwrap()[&entry.key].clone();
        let wanted = Wanted { key: entry.key, file: &file };
        let iters = 1000usize;

        // Baseline read (old implementation: fresh `vec![0u8; need]` every hit).
        let reader_file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&store.data)
            .expect("open data");
        let start = RECORD_HEAD + loc.path_len as usize;
        let need = loc.record_len() as usize;
        let t0 = Instant::now();
        let mut sink = 0u64;
        for _ in 0..iters {
            let mut record = vec![0u8; need];
            read_all_at(&reader_file, &mut record, loc.offset).unwrap();
            assert_eq!(zlib_rs::crc32::crc32(0, &record[start..]), loc.crc);
            sink = sink.wrapping_add(u64::from(record[start]));
        }
        let old_read = t0.elapsed();

        // Optimized read (reused thread-local scratch buffer).
        let _ = wanted.get_from(&store).expect("warmup");
        let t1 = Instant::now();
        for _ in 0..iters {
            let s = wanted.get_from(&store).expect("hit");
            sink = sink.wrapping_add(u64::from(s.bytes()[0]));
        }
        let new_read = t1.elapsed();

        // 1b. Concurrent read benchmark: 8 worker threads x 250 hits x 512 KiB (1000 MiB total).
        let threads = 8usize;
        let per_thread = 250usize;
        let t_mt_old = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let f = OpenOptions::new()
                        .read(true)
                        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                        .open(&store.data)
                        .expect("open data");
                    let mut local = 0u64;
                    for _ in 0..per_thread {
                        let mut record = vec![0u8; need];
                        read_all_at(&f, &mut record, loc.offset).unwrap();
                        assert_eq!(zlib_rs::crc32::crc32(0, &record[start..]), loc.crc);
                        local = local.wrapping_add(u64::from(record[start]));
                    }
                    std::hint::black_box(local);
                });
            }
        });
        let old_mt_read = t_mt_old.elapsed();

        let t_mt_new = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let w = Wanted { key: entry.key, file: &file };
                    let mut local = 0u64;
                    for _ in 0..per_thread {
                        let st = w.get_from(&store).expect("hit");
                        local = local.wrapping_add(u64::from(st.bytes()[0]));
                    }
                    std::hint::black_box(local);
                });
            }
        });
        let new_mt_read = t_mt_new.elapsed();

        // 2. Fair write benchmark (including index insert in both): 500 x 64 KiB + 1000 x 4 KiB.
        let run_write_bench = |label: &str, count: usize, bytes_len: usize| {
            let chunk = vec![0x42u8; bytes_len];
            let dir_old = TempDir::new(&format!("bench-old-{label}"));
            let store_old = Store::new(&dir_old.0, 256 << 20);
            let mut files_old = load(&store_old, &dir_old.0).expect("load old");
            let mut old_index: HashMap<u64, Loc> = HashMap::new();
            let t2 = Instant::now();
            for i in 0..count {
                let key = fake_key(&file, (i as u64 + 1) * 0x10000, chunk.len() as u32);
                let h = fnv(&key.0);
                let loc = Loc {
                    segment: None,
                    offset: files_old.data_end,
                    path_len: file.path.len() as u32,
                    len: chunk.len() as u32,
                    crc: zlib_rs::crc32::crc32(0, &chunk),
                };
                let mut head = Vec::with_capacity(RECORD_HEAD + file.path.len());
                head.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
                head.extend_from_slice(&loc.path_len.to_le_bytes());
                head.extend_from_slice(&key.0);
                head.extend_from_slice(file.path.as_bytes());
                let mut rec = Vec::with_capacity(INDEX_RECORD);
                rec.extend_from_slice(&key.0);
                rec.extend_from_slice(&loc.offset.to_le_bytes());
                for w in [loc.path_len, loc.len, loc.crc] {
                    rec.extend_from_slice(&w.to_le_bytes());
                }
                rec.extend_from_slice(&zlib_rs::crc32::crc32(0, &rec).to_le_bytes());
                write_all_at(&files_old.data, &head, loc.offset).unwrap();
                write_all_at(&files_old.data, &chunk, loc.offset + head.len() as u64).unwrap();
                write_all_at(&files_old.index, &rec, files_old.index_end).unwrap();
                files_old.data_end += loc.record_len();
                files_old.index_end += INDEX_RECORD as u64;
                old_index.insert(h, loc);
            }
            let old_write = t2.elapsed();

            let dir_new = TempDir::new(&format!("bench-new-{label}"));
            let store_new = Store::new(&dir_new.0, 256 << 20);
            let mut files_new = load(&store_new, &dir_new.0).expect("load new");
            let entries_new: Vec<Entry> = (0..count)
                .map(|i| make_entry(&file, (i as u64 + 1) * 0x10000, chunk.clone()))
                .collect();
            let mut wbuf = Vec::new();
            let t3 = Instant::now();
            for e in &entries_new {
                append_entry(&store_new, &mut files_new, e, &mut wbuf).unwrap();
            }
            let new_write = t3.elapsed();
            let mb = (count * bytes_len) as f64 / (1024.0 * 1024.0);
            eprintln!(
                "write {label} ({mb:.1} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x",
                old_write.as_secs_f64() * 1e3,
                mb / old_write.as_secs_f64(),
                new_write.as_secs_f64() * 1e3,
                mb / new_write.as_secs_f64(),
                old_write.as_secs_f64() / new_write.as_secs_f64(),
            );
        };

        let read_mb = (iters * payload_len) as f64 / (1024.0 * 1024.0);
        let mt_read_mb = (threads * per_thread * payload_len) as f64 / (1024.0 * 1024.0);
        eprintln!(
            "sink={sink}\n\
             read 1T ({read_mb:.0} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x\n\
             read 8T ({mt_read_mb:.0} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x",
            old_read.as_secs_f64() * 1e3,
            read_mb / old_read.as_secs_f64(),
            new_read.as_secs_f64() * 1e3,
            read_mb / new_read.as_secs_f64(),
            old_read.as_secs_f64() / new_read.as_secs_f64(),
            old_mt_read.as_secs_f64() * 1e3,
            mt_read_mb / old_mt_read.as_secs_f64(),
            new_mt_read.as_secs_f64() * 1e3,
            mt_read_mb / new_mt_read.as_secs_f64(),
            old_mt_read.as_secs_f64() / new_mt_read.as_secs_f64(),
        );
        run_write_bench("4K", 1000, 4 << 10);
        run_write_bench("64K", 500, 64 << 10);
    }

    fn pending_entry(store: &Store, file: &FileId, offset: u64, bytes: &[u8]) -> Kept {
        let wanted = Wanted { key: fake_key(file, offset, bytes.len() as u32), file };
        wanted.keep_in(store, bytes, copy_for_cache).expect("new pending write")
    }

    fn assert_drained(store: &Store) {
        let pending = store.pending.lock().unwrap();
        assert!(pending.keys.is_empty());
        assert_eq!(pending.bytes, 0);
    }

    #[test]
    fn writer_is_woken_only_when_backlog_becomes_nonempty() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let wakes = std::cell::Cell::new(0);
        let enqueue = |offset| {
            let entry = pending_entry(&store, &file, offset, b"bytes");
            enqueue_entry_with_wake(&store, &writing, entry, || {
                assert!(store.queue.try_lock().is_ok(), "notification outside queue lock");
                wakes.set(wakes.get() + 1);
            })
        };
        assert!(enqueue(0));
        assert_eq!(wakes.get(), 1);
        assert!(enqueue(1));
        assert_eq!(wakes.get(), 1);
        let first = store.queue.lock().unwrap().pop_front().unwrap();
        drop(first);
        assert!(enqueue(2));
        assert_eq!(wakes.get(), 1);
        let consumed = std::mem::take(&mut *store.queue.lock().unwrap());
        drop(consumed);
        assert!(enqueue(3));
        assert_eq!(wakes.get(), 2);
        stop_writing_with(&store, &writing);
        assert!(!enqueue(4));
        assert_eq!(wakes.get(), 2);
        assert!(store.queue.lock().unwrap().is_empty());
        assert_drained(&store);
    }

    #[test]
    fn first_entry_wakes_an_actual_waiting_writer() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let (ready, waiting) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let consumer = scope.spawn(|| {
                let queue = store.queue.lock().unwrap();
                assert!(queue.is_empty());
                ready.send(()).unwrap();
                let (mut queue, time) = store
                    .wake
                    .wait_timeout_while(queue, std::time::Duration::from_secs(10), |q| q.is_empty())
                    .unwrap();
                assert!(!time.timed_out(), "writer did not observe the notification");
                let got = queue.pop_front().expect("empty-to-nonempty notification");
                drop(queue);
                drop(got);
            });
            waiting.recv().unwrap();
            assert!(enqueue_entry(&store, &writing, pending_entry(&store, &file, 0, b"one")));
            consumer.join().unwrap();
        });
        assert_drained(&store);
    }

    #[test]
    fn pending_write_copies_once_until_the_writer_drops_it() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let bytes = vec![0x5a; 512 << 10];
        let wanted = Wanted { key: fake_key(&file, 0, bytes.len() as u32), file: &file };
        let mut copied = 0;
        let mut keep = || wanted.keep_in(&store, &bytes, |src| {
            copied += src.len();
            copy_for_cache(src)
        });
        let first = keep().expect("first decode");
        assert!(keep().is_none(), "copy already reserved");
        assert!(enqueue_entry(&store, &writing, first));
        assert!(keep().is_none(), "already queued");
        assert_eq!(store.queue.lock().unwrap().len(), 1);
        let in_flight = store.queue.lock().unwrap().pop_front().expect("queued write");
        assert!(keep().is_none(), "writer still owns it");
        assert_eq!(copied, bytes.len());
        assert_eq!(in_flight.entry.bytes, bytes);
        assert_eq!(store.pending.lock().unwrap().bytes, bytes.len() as u64);
        let other = pending_entry(&store, &file, 1, &bytes);
        drop(in_flight);
        assert!(wanted.keep_in(&store, &bytes, copy_for_cache).is_some());
        drop(other);
        assert_drained(&store);
    }

    #[test]
    fn pending_write_racing_producers_enqueue_once_and_writer_unwind_drains_the_queue() {
        let store = Store::new(Path::new(""), 64 << 20);
        let writing = AtomicBool::new(true);
        let file = fake_file("stream");
        let wanted = Wanted { key: fake_key(&file, 0, 4), file: &file };
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    if let Some(kept) = wanted.keep_in(&store, b"data", copy_for_cache) {
                        assert!(enqueue_entry(&store, &writing, kept));
                    }
                });
            }
        });
        assert_eq!(store.queue.lock().unwrap().len(), 1);
        assert_eq!(store.pending.lock().unwrap().bytes, 4);
        let result = std::panic::catch_unwind(|| {
            let _writer = WriterGuard { store: &store, writing: &writing };
            panic!("injected writer failure");
        });
        assert!(result.is_err());
        assert!(!writing.load(Acquire));
        assert!(store.queue.lock().unwrap().is_empty());
        assert_drained(&store);
    }

    #[test]
    fn failed_cache_allocations_preserve_scratch_and_release_pending_bytes() {
        let mut scratch = vec![42];
        assert_eq!(grow_zeroed(&mut scratch, usize::MAX).unwrap_err().kind(), std::io::ErrorKind::OutOfMemory);
        assert_eq!(scratch, [42]);
        let store = Store::new(Path::new(""), 64 << 20);
        let file = fake_file("stream");
        let bytes = b"decoded";
        let wanted = Wanted { key: fake_key(&file, 0, bytes.len() as u32), file: &file };
        assert!(wanted.keep_in(&store, bytes, |_| None).is_none());
        assert_drained(&store);
        let retry = wanted.keep_in(&store, bytes, copy_for_cache).unwrap();
        assert_eq!(retry.entry.bytes.as_slice(), bytes);
    }

    #[test]
    fn pending_write_releases_key_and_bytes_on_unwind_and_write_error() {
        let dir = TempDir::new("pending");
        let store = Store::new(&dir.0, 64 << 20);
        let file = fake_file("stream");
        let bytes = b"decoded";
        let wanted = Wanted { key: fake_key(&file, 0, bytes.len() as u32), file: &file };
        let result = std::panic::catch_unwind(|| {
            wanted.keep_in(&store, bytes, |_| panic!("injected copy failure"))
        });
        assert!(result.is_err());
        assert_drained(&store);

        let mut files = load(&store, &dir.0).expect("load store");
        let mut buf = Vec::new();
        let read_only = std::fs::File::open(&store.data).expect("read-only handle");
        let writable = std::mem::replace(&mut files.data, read_only);
        let failed = pending_entry(&store, &file, 0, bytes);
        assert!(append_entry(&store, &mut files, &failed.entry, &mut buf).is_err());
        drop(failed);
        assert_drained(&store);
        files.data = writable;
        let retry = pending_entry(&store, &file, 0, bytes);
        assert!(matches!(
            append_entry(&store, &mut files, &retry.entry, &mut buf).expect("retry write"),
            WriteOutcome::Stored
        ));
        drop(retry);
        assert!(wanted.keep_in(&store, bytes, |_| panic!("already published")).is_none());
        assert_drained(&store);
        assert_eq!(wanted.get_from(&store).expect("retry readable").bytes(), bytes);
    }

    #[test]
    fn pending_write_checks_byte_budget_before_copying() {
        let store = Store::new(Path::new(""), 64 << 20);
        let file = fake_file("stream");
        let limit = queue_bytes();
        // Model the occupied part of the queue without allocating the full cap.
        store.pending.lock().unwrap().bytes = limit - 4;
        let fits = pending_entry(&store, &file, 0, b"data");
        assert_eq!(store.pending.lock().unwrap().bytes, limit);
        let next = Wanted { key: fake_key(&file, 4, 1), file: &file };
        assert!(next.keep_in(&store, b"x", |_| panic!("byte limit")).is_none());
        drop(fits);
        assert!(next.keep_in(&store, b"x", copy_for_cache).is_some());
        let pending = store.pending.lock().unwrap();
        assert!(pending.keys.is_empty());
        assert_eq!(pending.bytes, limit - 4);
    }

    #[test]
    fn pending_write_bounds_empty_results_and_reuses_freed_slots() {
        let store = Store::new(Path::new(""), 64 << 20);
        let file = fake_file("stream");
        let mut held: Vec<_> = (0..queue_keys())
            .map(|i| pending_entry(&store, &file, i as u64, &[]))
            .collect();
        let wanted = Wanted { key: fake_key(&file, u64::MAX, 0), file: &file };
        assert!(wanted.keep_in(&store, &[], |_| panic!("key limit")).is_none());
        drop(held.pop());
        assert!(wanted.keep_in(&store, &[], copy_for_cache).is_some());
        drop(held);
        assert_drained(&store);
    }

    #[test]
    fn failed_open_drains_queued_entries_and_rejects_late_puts() {
        let dir = TempDir::new("failed-open");
        let store = Store::new(&dir.0, 64 << 20);
        let state = AtomicU8::new(LOADING);
        let writing = AtomicBool::new(true);
        let file = fake_file("G:\\data\\stream.rpf");

        for i in 0..3u64 {
            let entry = pending_entry(&store, &file, i * 0x1000, &[0xAB; 4096]);
            assert!(enqueue_entry(&store, &writing, entry));
        }
        assert_eq!(store.queue.lock().unwrap().len(), 3);

        fail_open_with(&store, &state, &writing);
        assert_eq!(state.load(Acquire), FAILED);
        assert!(!writing.load(Acquire));
        assert!(store.queue.lock().unwrap().is_empty());

        // A worker that already passed `keep()` before open failed must not
        // leave an orphaned entry behind in `store.queue`.
        let late = pending_entry(&store, &file, 0x9000, &[0xCD; 8192]);
        assert!(!enqueue_entry(&store, &writing, late));
        assert!(store.queue.lock().unwrap().is_empty());
        assert_drained(&store);
    }

    #[test]
    fn concurrent_enqueue_and_fail_open_never_leaves_orphaned_entries() {
        let dir = TempDir::new("failed-open-race");
        let store = Store::new(&dir.0, 64 << 20);
        let state = AtomicU8::new(LOADING);
        let writing = AtomicBool::new(true);
        let file = fake_file("G:\\data\\race.rpf");

        std::thread::scope(|s| {
            for t in 0..4u64 {
                let store = &store;
                let writing = &writing;
                let file = &file;
                s.spawn(move || {
                    for i in 0..64u64 {
                        let entry = pending_entry(store, file, (t << 16) + i, &[t as u8; 512]);
                        let _ = enqueue_entry(store, writing, entry);
                    }
                });
            }
            s.spawn(|| {
                std::thread::yield_now();
                fail_open_with(&store, &state, &writing);
            });
        });

        assert_eq!(state.load(Acquire), FAILED);
        assert!(!writing.load(Acquire));
        assert!(store.queue.lock().unwrap().is_empty());
        assert_drained(&store);
    }

    fn fake_zlib_key(file: &FileId, offset: u64, len: u32) -> Key {
        let req = Request {
            options: ZLIB,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: len,
            source: std::ptr::null(),
            offset,
            source_size: len / 2,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        Key::of(file, &req)
    }

    fn make_zlib_entry(file: &FileId, offset: u64, payload: Vec<u8>) -> Entry {
        let key = fake_zlib_key(file, offset, payload.len() as u32);
        assert!(key.plain_zlib());
        Entry {
            key,
            path: file.path.clone(),
            bytes: payload,
        }
    }

    #[test]
    fn plain_zlib_admission_requires_opt_in_and_minimum_size() {
        let req = |options: u64, dest: u32| Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: dest,
            source: std::ptr::null(),
            offset: 0,
            source_size: dest / 2,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        // BCPack is always admitted regardless of zlib_lru switch.
        assert!(request_admitted(&req(BCPACK, 64), false));
        assert!(request_admitted(&req(BCPACK | ZLIB, 64), false));
        // Plain zlib is rejected when switch is OFF.
        assert!(!request_admitted(&req(ZLIB, ZLIB_STORE_MIN_BYTES * 4), false));
        // Plain zlib is admitted when switch is ON and destination >= 16 KiB.
        assert!(!request_admitted(&req(ZLIB, ZLIB_STORE_MIN_BYTES - 1), true));
        assert!(request_admitted(&req(ZLIB, ZLIB_STORE_MIN_BYTES), true));
        assert!(!request_admitted(&req(0, ZLIB_STORE_MIN_BYTES * 2), true));
    }

    #[test]
    fn default_zlib_cap_bounds_growth_and_preserves_cache_when_free_unknown() {
        let max_cap = DEFAULT_ZLIB_CAP_MB << 20;
        // Unknown free space keeps existing used bytes without allowing growth.
        assert_eq!(default_zlib_cap(512 << 20, None), 512 << 20);
        assert_eq!(default_zlib_cap(max_cap + (1 << 30), None), max_cap);
        // Tight disk under KEEP_FREE retains half of existing used.
        assert_eq!(default_zlib_cap(4 << 30, Some(KEEP_FREE - 1)), 2 << 30);
        // Plenty of free space caps at DEFAULT_ZLIB_CAP_MB (8192 MiB).
        assert_eq!(default_zlib_cap(0, Some(100 * GB)), max_cap);
        assert_eq!(parse_zlib_cap_bytes(None), None);
        assert_eq!(parse_zlib_cap_bytes(Some(" 1024 ")), Some(1024 << 20));
    }

    #[test]
    fn zlib_lru_rotates_least_recently_used_segment_and_preserves_hot_and_bcpack_entries() {
        let dir = TempDir::new("zlib-lru-rotate");
        let file = fake_file("G:\\data\\route.rpf");
        let payload_len = 2048usize;
        let rec_len = (RECORD_HEAD + file.path.len() + payload_len) as u64;
        // Segment holds 1 record; cap holds 2 segments so writing a 3rd evicts LRU.
        let store = Store::with_zlib(&dir.0, 64 << 20, true, Some(rec_len * 2), rec_len);
        let mut files = load(&store, &dir.0).expect("load store");
        let mut write_buf = Vec::new();

        // Store a BCPack entry alongside zlib segments; it must never be evicted by zlib LRU.
        let bc_payload = vec![0xBCu8; 512];
        let bc_entry = make_entry(&file, 0x10, bc_payload.clone());
        assert!(matches!(
            append_entry(&store, &mut files, &bc_entry, &mut write_buf).expect("bcpack write"),
            WriteOutcome::Stored
        ));

        let p0 = vec![0x10u8; payload_len];
        let p1 = vec![0x20u8; payload_len];
        let p2 = vec![0x30u8; payload_len];
        let e0 = make_zlib_entry(&file, 0x1000, p0.clone());
        let e1 = make_zlib_entry(&file, 0x2000, p1.clone());
        let e2 = make_zlib_entry(&file, 0x3000, p2.clone());

        assert!(matches!(
            append_entry(&store, &mut files, &e0, &mut write_buf).expect("seg 0"),
            WriteOutcome::Stored
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e1, &mut write_buf).expect("seg 1"),
            WriteOutcome::Stored
        ));
        assert_eq!(files.zlib.segments.len(), 2);

        // Touch seg 0 via a read hit so seg 1 becomes the least recently used segment!
        let w0 = Wanted { key: e0.key, file: &file };
        let w1 = Wanted { key: e1.key, file: &file };
        let w2 = Wanted { key: e2.key, file: &file };
        assert_eq!(w0.get_from(&store).expect("hit e0").bytes(), p0.as_slice());

        // Writing e2 opens seg 2 and must evict seg 1 (LRU), keeping seg 0 (hot) and BCPack.
        assert!(matches!(
            append_entry(&store, &mut files, &e2, &mut write_buf).expect("seg 2"),
            WriteOutcome::Stored
        ));
        assert_eq!(files.zlib.segments.len(), 2);
        assert_eq!(w0.get_from(&store).expect("hot seg 0 survives").bytes(), p0.as_slice());
        assert!(w1.get_from(&store).is_none(), "cold seg 1 must be evicted");
        assert_eq!(w2.get_from(&store).expect("new seg 2 readable").bytes(), p2.as_slice());

        let w_bc = Wanted { key: bc_entry.key, file: &file };
        assert_eq!(w_bc.get_from(&store).expect("bcpack intact").bytes(), bc_payload.as_slice());
    }

    #[test]
    fn zlib_store_smaller_than_a_segment_goes_on_storing() {
        let dir = TempDir::new("zlib-small-cap");
        let file = fake_file("G:\\data\\small.rpf");
        let payload_len = 2048usize;
        let rec_len = (RECORD_HEAD + file.path.len() + payload_len) as u64;
        let store = Store::with_zlib(&dir.0, 64 << 20, true, Some(rec_len * 2), rec_len * 8);
        let mut files = load(&store, &dir.0).expect("load store");
        let mut write_buf = Vec::new();
        for i in 1..=5u64 {
            let entry = make_zlib_entry(&file, i * 0x1000, vec![i as u8; payload_len]);
            assert!(
                matches!(append_entry(&store, &mut files, &entry, &mut write_buf).expect("write"), WriteOutcome::Stored),
                "entry {i}"
            );
            let wanted = Wanted { key: entry.key, file: &file };
            assert_eq!(wanted.get_from(&store).expect("the newest is served").bytes(), entry.bytes.as_slice());
            assert!(files.zlib.used <= files.zlib.cap);
        }
    }

    #[test]
    fn zlib_pinned_reader_reads_valid_bytes_after_segment_eviction_and_unlink() {
        let dir = TempDir::new("zlib-pinned");
        let file = fake_file("G:\\data\\pinned.rpf");
        let payload_len = 4096usize;
        let rec_len = (RECORD_HEAD + file.path.len() + payload_len) as u64;
        let store = Store::with_zlib(&dir.0, 64 << 20, true, Some(rec_len), rec_len);
        let mut files = load(&store, &dir.0).expect("load store");
        let mut write_buf = Vec::new();

        let p0: Vec<u8> = (0..payload_len).map(|i| ((i * 13 + 7) & 0xff) as u8).collect();
        let e0 = make_zlib_entry(&file, 0x1000, p0.clone());
        assert!(matches!(
            append_entry(&store, &mut files, &e0, &mut write_buf).expect("write e0"),
            WriteOutcome::Stored
        ));
        let pinned_loc = store.index.read().unwrap()[&e0.key].clone();
        assert!(pinned_loc.segment.is_some());

        // Evict seg 0 by writing e1 (cap == 1 segment); seg 0 files are unlinked immediately.
        let p1 = vec![0x99u8; payload_len];
        let e1 = make_zlib_entry(&file, 0x2000, p1.clone());
        assert!(matches!(
            append_entry(&store, &mut files, &e1, &mut write_buf).expect("write e1"),
            WriteOutcome::Stored
        ));
        assert!(!store.index.read().unwrap().contains_key(&e0.key));

        // The reader that pinned `pinned_loc` before eviction still completes cleanly.
        let w0 = Wanted { key: e0.key, file: &file };
        let got = w0.read(&store, &pinned_loc).expect("pinned share-delete read succeeds");
        assert_eq!(got.bytes(), p0.as_slice());
    }

    #[test]
    fn zlib_segments_reload_across_restart_recover_torn_tails_remove_orphans_and_trim_over_cap() {
        let dir = TempDir::new("zlib-restart");
        let file = fake_file("G:\\data\\reload.rpf");
        let payload_len = 2048usize;
        let rec_len = (RECORD_HEAD + file.path.len() + payload_len) as u64;
        let store = Store::with_zlib(&dir.0, 64 << 20, true, Some(rec_len * 3), rec_len);
        let mut files = load(&store, &dir.0).expect("load store");
        let mut write_buf = Vec::new();

        let entries: Vec<Entry> = (0..3u64)
            .map(|i| make_zlib_entry(&file, (i + 1) * 0x1000, vec![(0x40 + i) as u8; payload_len]))
            .collect();
        for e in &entries {
            assert!(matches!(
                append_entry(&store, &mut files, e, &mut write_buf).expect("write"),
                WriteOutcome::Stored
            ));
        }
        // Inject torn trailing bytes into segment 2 and an orphan `.dat` for id 99.
        let seg2 = files.zlib.segments.last().unwrap();
        write_all_at(&seg2.data, &[0xDE; 55], seg2.data_end).expect("torn data");
        write_all_at(&seg2.index, &[0xAD; 11], seg2.index_end).expect("torn index");
        let (orphan_dat, _) = segment_paths(&dir.0, 99);
        std::fs::write(&orphan_dat, b"orphan").expect("write orphan");
        drop(files);

        // Reload with a smaller cap (2 segments): oldest segment 0 must be trimmed,
        // orphan 99 removed, torn tail on segment 2 repaired, segments 1 & 2 readable.
        let reloaded = Store::with_zlib(&dir.0, 64 << 20, true, Some(rec_len * 2), rec_len);
        let reloaded_files = load(&reloaded, &dir.0).expect("reload store");
        assert!(!orphan_dat.exists(), "orphan segment file must be cleaned up");
        assert_eq!(reloaded_files.zlib.segments.len(), 2);
        assert!(reloaded_files.zlib.next_id >= 100, "next_id must stay past orphan id");

        let w0 = Wanted { key: entries[0].key, file: &file };
        let w1 = Wanted { key: entries[1].key, file: &file };
        let w2 = Wanted { key: entries[2].key, file: &file };
        assert!(w0.get_from(&reloaded).is_none(), "oldest generation trimmed to new cap");
        assert_eq!(w1.get_from(&reloaded).expect("seg 1 intact").bytes(), entries[1].bytes.as_slice());
        assert_eq!(w2.get_from(&reloaded).expect("seg 2 repaired").bytes(), entries[2].bytes.as_slice());
    }
}
