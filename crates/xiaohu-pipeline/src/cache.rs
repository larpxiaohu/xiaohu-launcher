use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use anyhow::{Context, Result};

use crate::Converter;

/// Marks an entry framed with an integrity trailer:
/// `[payload][blake3(payload): 32 bytes][INTEGRITY_TRAILER_MAGIC]`.
const INTEGRITY_TRAILER_MAGIC: &[u8; 8] = b"XHUCHK1\0";
const INTEGRITY_HASH_LEN: usize = 32;
const INTEGRITY_TRAILER_LEN: usize = INTEGRITY_HASH_LEN + INTEGRITY_TRAILER_MAGIC.len();

/// What an on-disk entry's integrity trailer says about its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Integrity {
    /// The trailer matched; it has been cut off and the payload remains.
    Verified,
    /// No trailer: an entry from a build that synced each file before
    /// publishing it. The bytes are the payload as they are.
    Legacy,
    /// A trailer whose hash does not match the payload: a torn or damaged write.
    Corrupt,
}

/// Checks and strips the integrity trailer in place, without copying the payload.
fn verify_trailer(bytes: &mut Vec<u8>) -> Integrity {
    let len = bytes.len();
    if len < INTEGRITY_TRAILER_LEN || !bytes.ends_with(INTEGRITY_TRAILER_MAGIC) {
        return Integrity::Legacy;
    }
    let payload_len = len - INTEGRITY_TRAILER_LEN;
    let stored = &bytes[payload_len..payload_len + INTEGRITY_HASH_LEN];
    if blake3::hash(&bytes[..payload_len]).as_bytes()[..] != *stored {
        return Integrity::Corrupt;
    }
    bytes.truncate(payload_len);
    Integrity::Verified
}

fn integrity_trailer(payload: &[u8]) -> [u8; INTEGRITY_TRAILER_LEN] {
    let mut trailer = [0u8; INTEGRITY_TRAILER_LEN];
    trailer[..INTEGRITY_HASH_LEN].copy_from_slice(blake3::hash(payload).as_bytes());
    trailer[INTEGRITY_HASH_LEN..].copy_from_slice(INTEGRITY_TRAILER_MAGIC);
    trailer
}

/// Result of reading a framed cache entry from disk.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadResult {
    /// Entry was found and passed integrity verification (or is a legacy untagged file).
    Hit(Vec<u8>),
    /// Entry was not found on disk.
    Missing,
    /// Entry failed its integrity trailer check (likely torn or damaged write).
    Corrupt,
}

#[derive(Debug, Default)]
struct CacheStats {
    dropped_writes: AtomicU64,
    warned_drop: AtomicBool,
    corrupt_reads: AtomicU64,
    warned_corrupt: AtomicBool,
}

/// Identifies one conversion result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey(blake3::Hash);

impl CacheKey {
    pub fn new(converter: &dyn Converter, input: &[u8]) -> Self {
        Self::from_parts(converter.id(), converter.version(), &[input])
    }

    /// Streams `parts` directly into the content hash without concatenating them
    /// into a temporary buffer; produces the exact same key as [`Self::new`] on
    /// the concatenated bytes.
    pub fn from_parts(id: &str, version: u32, parts: &[&[u8]]) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(id.as_bytes());
        h.update(&[0]);
        h.update(&version.to_le_bytes());
        for part in parts {
            h.update(part);
        }
        CacheKey(h.finalize())
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        blake3::Hash::from_hex(hex).ok().map(Self)
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex().to_string()
    }
}

const GENERATION_SLOTS: usize = 32;

/// Per-root write generation counters shared by all handles targeting the same
/// canonical cache directory.
#[derive(Debug)]
struct Generations([AtomicU64; GENERATION_SLOTS]);

impl Generations {
    fn new() -> Self {
        Self([const { AtomicU64::new(0) }; GENERATION_SLOTS])
    }
}

type GenerationMap = HashMap<PathBuf, Weak<Generations>>;

fn generations_registry() -> &'static Mutex<GenerationMap> {
    static GENERATIONS: OnceLock<Mutex<GenerationMap>> = OnceLock::new();
    GENERATIONS.get_or_init(Mutex::default)
}

fn generations_for(root: &Path) -> Arc<Generations> {
    let key = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut registry = generations_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    registry.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = registry.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    let gens = Arc::new(Generations::new());
    registry.insert(key, Arc::downgrade(&gens));
    gens
}

fn generation_slot(path: &Path) -> usize {
    let name = path.file_name().unwrap_or_default().as_encoded_bytes();
    let first = name.first().copied().unwrap_or_default();
    let second = name.get(1).copied().unwrap_or_default();
    // Spread hex ASCII filenames across all 32 slots (masking one byte hits only 16).
    let nibble = |b: u8| match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        other => other,
    };
    usize::from(nibble(first).wrapping_shl(1) ^ nibble(second)) & (GENERATION_SLOTS - 1)
}

/// Content-addressed store under the user's cache directory.
#[derive(Debug, Clone)]
pub struct Cache {
    root: PathBuf,
    shards_ready: std::sync::Arc<OnceLock<()>>,
    stats: Arc<CacheStats>,
    generations: Arc<Generations>,
}

impl Cache {
    /// Opens (creating) a cache at `root`. Refuses locations inside the repo.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        xiaohu_core::ensure_outside_repo(&root)?;
        std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        let generations = generations_for(&root);
        Ok(Cache {
            root,
            shards_ready: std::sync::Arc::new(OnceLock::new()),
            stats: Arc::default(),
            generations,
        })
    }

    /// Per-bucket write generation shared across all handles to this canonical
    /// cache root. Acquire-loads pair with Release increments on publish so
    /// callers can skip a redundant disk re-read on miss when unchanged.
    pub fn write_generation(&self, key: &CacheKey) -> u64 {
        let path = self.path_for(key);
        self.generations.0[generation_slot(&path)].load(Ordering::Acquire)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path_for(&self, key: &CacheKey) -> PathBuf {
        let hex = key.to_hex();
        self.root.join(&hex[..2]).join(&hex[2..])
    }

    /// Converted entries this cache never saved to disk. Each one is converted
    /// again on the next start.
    pub fn dropped_writes(&self) -> u64 {
        self.stats.dropped_writes.load(Ordering::Relaxed)
    }

    /// Disk entries whose integrity trailer did not match their contents.
    /// Each one was converted again and its file replaced.
    pub fn corrupt_reads(&self) -> u64 {
        self.stats.corrupt_reads.load(Ordering::Relaxed)
    }

    /// Records a converted entry that was not persisted, warning once on the first drop.
    pub fn note_dropped_write(&self, reason: &str, bytes: usize) {
        let dropped = self.stats.dropped_writes.fetch_add(1, Ordering::Relaxed) + 1;
        if !self.stats.warned_drop.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "cache: an entry of {bytes} bytes was not saved ({reason}); {dropped} dropped \
                 so far (expected 0), dropped entries are converted again on the next start \
                 (said once)"
            );
        }
    }

    /// Records a disk entry whose integrity trailer failed verification, warning once.
    pub fn note_corrupt_read(&self, key: &CacheKey) {
        let corrupt = self.stats.corrupt_reads.fetch_add(1, Ordering::Relaxed) + 1;
        if !self.stats.warned_corrupt.swap(true, Ordering::Relaxed) {
            let path = self.path_for(key);
            let name = path.strip_prefix(&self.root).unwrap_or(&path);
            tracing::warn!(
                entry = %name.display(),
                "cache: an entry on disk failed its integrity check, likely a write cut short by a \
                 crash or power loss; {corrupt} so far (expected 0), it is converted again and \
                 replaced (said once)"
            );
        }
    }

    /// Pre-creates `00`..`ff` shard directories once so writers never call
    /// `create_dir_all` on every cache miss.
    pub fn ensure_shard_dirs(&self) {
        self.shards_ready.get_or_init(|| {
            let _ = std::fs::create_dir_all(&self.root);
            for b in 0u8..=255 {
                let sub = self.root.join(format!("{b:02x}"));
                if !sub.is_dir() {
                    let _ = std::fs::create_dir_all(&sub);
                }
            }
        });
    }

    /// Reads the cached bytes for `key` directly in a single filesystem call,
    /// verifying and stripping the integrity trailer when present (legacy
    /// untagged files are accepted as-is).
    pub fn read_bytes_checked(&self, key: &CacheKey) -> ReadResult {
        match std::fs::read(self.path_for(key)) {
            Ok(mut bytes) => match verify_trailer(&mut bytes) {
                Integrity::Verified | Integrity::Legacy => ReadResult::Hit(bytes),
                Integrity::Corrupt => ReadResult::Corrupt,
            },
            Err(_) => ReadResult::Missing,
        }
    }

    /// Reads the cached bytes for `key` directly in a single filesystem call
    /// (without a separate `is_file()` stat beforehand). Returns `None` on
    /// missing or corrupt entries (recording the corruption once per call).
    pub fn read_bytes(&self, key: &CacheKey) -> Option<Vec<u8>> {
        match self.read_bytes_checked(key) {
            ReadResult::Hit(bytes) => Some(bytes),
            ReadResult::Corrupt => {
                self.note_corrupt_read(key);
                None
            }
            ReadResult::Missing => None,
        }
    }

    /// Atomically writes `output` framed with a 40-byte BLAKE3 integrity
    /// trailer (`[payload][blake3(payload): 32][XHUCHK1\0: 8]`) without
    /// per-file `sync_all()`. Readers via [`Self::read_bytes`] /
    /// [`Self::read_bytes_checked`] verify and strip the trailer while
    /// remaining backward-compatible with legacy untagged entries.
    pub fn write_bytes(&self, key: &CacheKey, output: &[u8]) -> Result<()> {
        self.write_entry(key, output, true, false)
    }

    /// Atomically writes `output` framed with an integrity trailer, replacing
    /// any existing destination entry (used when healing a corrupt entry).
    pub fn write_bytes_replace(&self, key: &CacheKey, output: &[u8]) -> Result<()> {
        self.write_entry(key, output, true, true)
    }

    fn write_entry(&self, key: &CacheKey, output: &[u8], framed: bool, replace: bool) -> Result<()> {
        self.ensure_shard_dirs();
        let path = self.path_for(key);
        let dir = path.parent().expect("hashed path has a parent");
        let mut created_dir = false;
        let (tmp, mut file) = loop {
            let candidate = tempfile_in(dir);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => break (candidate, file),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !created_dir => {
                    let _ = std::fs::create_dir_all(dir);
                    created_dir = true;
                }
                Err(e) => return Err(e.into()),
            }
        };
        let written = if framed {
            // No per-file `sync_all`: a process crash still leaves written
            // pages in the OS cache; on OS crash or power loss after rename,
            // partially flushed data with intact trailer magic is caught by
            // the BLAKE3 hash while fully zeroed pages lose the magic and
            // rely on the caller's decoder rejecting invalid payloads.
            let trailer = integrity_trailer(output);
            file.write_all(output).and_then(|()| file.write_all(&trailer))
        } else {
            // Raw path (`get_or_convert`) hands the caller a file path without
            // trailer verification, so it keeps the per-file sync.
            file.write_all(output).and_then(|()| file.sync_all())
        };
        drop(file);
        if written.is_ok() && (replace || is_empty_file(&path)) {
            let _ = std::fs::remove_file(&path);
        }
        let published = written.and_then(|()| match std::fs::rename(&tmp, &path) {
            Ok(()) => Ok(()),
            Err(_) if !replace && is_usable(&path) => {
                let _ = std::fs::remove_file(&tmp);
                Ok(())
            }
            Err(e) => Err(e),
        });
        if published.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        published?;
        // Release: pairs with Acquire load in `write_generation`, publishing
        // the completed disk write to any handle for this canonical root.
        self.generations.0[generation_slot(&path)].fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Removes a corrupt or unreadable entry for `key`, ignoring errors.
    pub fn remove(&self, key: &CacheKey) {
        let _ = std::fs::remove_file(self.path_for(key));
    }

    /// Returns the cached output for `input`, converting it first if needed.
    ///
    /// Hands the caller a file path rather than verified bytes, so it keeps
    /// the raw untrailed format and per-file `sync_all()`. Each key domain
    /// should use either `read_bytes`/`write_bytes` (framed) or
    /// `get_or_convert` (raw), not mix both on the same key.
    pub fn get_or_convert(&self, converter: &dyn Converter, input: &[u8]) -> Result<PathBuf> {
        let looking = xiaohu_tracy::zone!("cache: look up");
        let key = CacheKey::new(converter, input);
        let path = self.path_for(&key);
        let found = is_usable(&path);
        drop(looking);
        if found {
            tracing::trace!(converter = converter.id(), key = %key.to_hex(), "cache: hit");
            return Ok(path);
        }
        // Skip the registry on hits; coalesce only concurrent misses for this path.
        let flight = Flight::new(&path);
        let _guard = flight.lock().lock().unwrap_or_else(|e| e.into_inner());
        if is_usable(&path) {
            return Ok(path.clone());
        }
        // A zero-length entry can only be torn: converter output is renamed
        // into place after a full write, and is never empty. Drop it so the
        // rename below publishes fresh output instead of the empty file
        // serving as a hit forever.
        if is_empty_file(&path) {
            let _ = std::fs::remove_file(&path);
        }
        let output = converter
            .convert(input)
            .with_context(|| format!("converter {} v{}", converter.id(), converter.version()))?;
        let _zone = xiaohu_tracy::zone!("cache: write");
        self.write_entry(&key, &output, false, false)?;
        Ok(path.clone())
    }
}

/// Whether `path` holds usable cache output: an existing non-empty file.
/// A zero-length file is torn output (entries are published by renaming a
/// fully written temp file, and converter output is never empty), so it
/// must not satisfy a hit.
fn is_usable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn is_empty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0)
}

type FlightMap = HashMap<PathBuf, Arc<Mutex<()>>>;

fn flights() -> &'static Mutex<FlightMap> {
    static FLIGHTS: OnceLock<Mutex<FlightMap>> = OnceLock::new();
    FLIGHTS.get_or_init(Mutex::default)
}

struct Flight<'a> {
    path: &'a Path,
    lock: Option<Arc<Mutex<()>>>,
}

impl<'a> Flight<'a> {
    fn new(path: &'a Path) -> Self {
        let mut active = flights().lock().unwrap_or_else(|e| e.into_inner());
        let lock = match active.get(path) {
            Some(lock) => Arc::clone(lock),
            None => Arc::clone(active.entry(path.to_path_buf()).or_default()),
        };
        Self {
            path,
            lock: Some(lock),
        }
    }

    fn lock(&self) -> &Mutex<()> {
        self.lock.as_deref().expect("live flight")
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut active = flights().lock().unwrap_or_else(|e| e.into_inner());
        // Release our Arc under the registry lock, otherwise two departing callers
        // could both see a remaining caller and neither remove the entry.
        drop(self.lock.take());
        if active
            .get(self.path)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            active.remove(self.path);
        }
    }
}

static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn tempfile_in(dir: &Path) -> PathBuf {
    use std::sync::atomic::Ordering;
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".tmp-{}-{n}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Barrier, Condvar};
    use std::time::Duration;

    struct TestDir(Cache);

    impl TestDir {
        fn new() -> Self {
            let root = tempfile_in(&std::env::temp_dir());
            std::fs::create_dir(&root).unwrap();
            let generations = generations_for(&root);
            Self(Cache {
                root,
                shards_ready: Arc::new(OnceLock::new()),
                stats: Arc::default(),
                generations,
            })
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0.root);
        }
    }

    struct TestConverter<F>(F);

    impl<F: Fn(&[u8]) -> Result<Vec<u8>> + Send + Sync> Converter for TestConverter<F> {
        fn id(&self) -> &'static str {
            "test.cache"
        }
        fn version(&self) -> u32 {
            1
        }
        fn convert(&self, input: &[u8]) -> Result<Vec<u8>> {
            (self.0)(input)
        }
    }

    #[test]
    fn one_cold_conversion_for_concurrent_requests() {
        const WORKERS: usize = 16;
        let dir = TestDir::new();
        let cache = &dir.0;
        let start = Barrier::new(WORKERS);
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(50));
            Ok(input.iter().rev().copied().collect())
        });
        std::thread::scope(|scope| {
            for _ in 0..WORKERS {
                let (start, converter) = (&start, &converter);
                scope.spawn(move || {
                    start.wait();
                    let path = cache.get_or_convert(converter, b"test").unwrap();
                    assert_eq!(std::fs::read(path).unwrap(), b"tset");
                });
            }
        });
        let warm = cache.get_or_convert(&converter, b"test").unwrap();
        assert_eq!(std::fs::read(&warm).unwrap(), b"tset");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(!flights().lock().unwrap().contains_key(&warm));
    }

    #[test]
    fn different_keys_can_convert_in_parallel() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let entered = (Mutex::new(0usize), Condvar::new());
        let converter = TestConverter(|input: &[u8]| {
            let (count, ready) = &entered;
            let mut count = count.lock().unwrap();
            *count += 1;
            ready.notify_all();
            let (_count, deadline) = ready
                .wait_timeout_while(count, Duration::from_secs(3), |n| *n < 2)
                .unwrap();
            assert!(!deadline.timed_out(), "independent keys were serialized");
            Ok(input.to_vec())
        });
        std::thread::scope(|scope| {
            for input in [b"one", b"two"] {
                let converter = &converter;
                scope.spawn(move || {
                    let path = cache.get_or_convert(converter, input).unwrap();
                    assert_eq!(std::fs::read(path).unwrap(), input);
                });
            }
        });
    }

    struct KeyHelper;

    impl Converter for KeyHelper {
        fn id(&self) -> &'static str {
            "test.cache"
        }
        fn version(&self) -> u32 {
            1
        }
        fn convert(&self, _input: &[u8]) -> Result<Vec<u8>> {
            unreachable!("KeyHelper only computes cache keys")
        }
    }

    #[test]
    fn concurrent_publisher_final_file_is_accepted() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let published = b"published-by-concurrent-process".to_vec();
        let published_for_closure = published.clone();
        // Stands in for a concurrent process that published the same key and
        // still holds the file open without sharing, so our rename cannot
        // replace it and fails even though the destination exists.
        let holder: Arc<Mutex<Option<std::fs::File>>> = Arc::new(Mutex::new(None));
        #[cfg(windows)]
        let holder_for_closure = Arc::clone(&holder);
        let converter = TestConverter(move |input: &[u8]| {
            let key = CacheKey::new(&KeyHelper, input);
            let dest = cache.path_for(&key);
            std::fs::create_dir_all(dest.parent().expect("hashed path has a parent")).unwrap();
            std::fs::write(&dest, &published_for_closure).unwrap();
            // Compile-time gate: `std::os::windows` does not exist on other
            // targets, so a runtime `cfg!(windows)` would not compile there.
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .share_mode(0)
                    .open(&dest)
                    .unwrap();
                *holder_for_closure.lock().unwrap() = Some(file);
            }
            Ok(published_for_closure.clone())
        });
        let path = cache.get_or_convert(&converter, b"race").unwrap();
        drop(holder.lock().unwrap().take());
        assert_eq!(std::fs::read(&path).unwrap(), published);
    }

    #[test]
    fn stale_tmp_file_does_not_poison_conversion() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let converter = TestConverter(|input: &[u8]| Ok(input.to_vec()));
        let key = CacheKey::new(&converter, b"stale-tmp");
        let path = cache.path_for(&key);
        let out_dir = path.parent().unwrap();
        std::fs::create_dir_all(out_dir).unwrap();
        // Occupy the next batch of temp names this process would generate so
        // the write path is guaranteed to hit a stale `.tmp-*` file.
        let base = TMP_COUNTER.load(Ordering::Relaxed);
        for i in base..base + 64 {
            let stale = out_dir.join(format!(".tmp-{}-{i}", std::process::id()));
            std::fs::write(&stale, b"junk").unwrap();
        }
        let published = cache
            .get_or_convert(&converter, b"stale-tmp")
            .expect("stale .tmp file must not fail the conversion");
        assert_eq!(std::fs::read(&published).unwrap(), b"stale-tmp");
    }

    #[test]
    fn failed_conversion_can_be_retried() {
        let dir = TestDir::new();
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            anyhow::ensure!(calls.fetch_add(1, Ordering::Relaxed) != 0, "first attempt");
            Ok(input.to_vec())
        });
        assert!(dir.0.get_or_convert(&converter, b"retry").is_err());
        let path = dir.0.get_or_convert(&converter, b"retry").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"retry");
        assert!(!flights().lock().unwrap().contains_key(&path));
    }

    #[test]
    fn zero_length_entry_is_reconverted() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(input.iter().rev().copied().collect())
        });
        let key = CacheKey::new(&converter, b"torn");
        let path = cache.path_for(&key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"").unwrap();
        let published = cache.get_or_convert(&converter, b"torn").unwrap();
        assert_eq!(std::fs::read(&published).unwrap(), b"nrot");
        assert_eq!(
            calls.load(Ordering::Relaxed),
            1,
            "empty entry must reconvert"
        );
        // The repaired entry now hits without reconverting again.
        let warm = cache.get_or_convert(&converter, b"torn").unwrap();
        assert_eq!(std::fs::read(&warm).unwrap(), b"nrot");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    fn framed(payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(payload.len() + INTEGRITY_TRAILER_LEN);
        out.extend_from_slice(payload);
        out.extend_from_slice(&integrity_trailer(payload));
        out
    }

    #[test]
    fn verify_trailer_classifies_by_magic_and_hash() {
        let mut ok = framed(b"xyz");
        assert_eq!(verify_trailer(&mut ok), Integrity::Verified);
        assert_eq!(ok, b"xyz");
        let mut empty = framed(b"");
        assert_eq!(empty.len(), INTEGRITY_TRAILER_LEN);
        assert_eq!(verify_trailer(&mut empty), Integrity::Verified);
        assert!(empty.is_empty());
        let mut short = INTEGRITY_TRAILER_MAGIC.to_vec();
        assert_eq!(verify_trailer(&mut short), Integrity::Legacy);
        assert_eq!(short, INTEGRITY_TRAILER_MAGIC);
        let mut torn = framed(b"xyz");
        torn[0] = b'X';
        assert_eq!(verify_trailer(&mut torn), Integrity::Corrupt);
        assert_eq!(torn.len(), 3 + INTEGRITY_TRAILER_LEN);
    }

    #[test]
    fn write_bytes_frames_and_detects_corrupt_entries_and_accepts_legacy() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let key = CacheKey::new(&KeyHelper, b"framed-entry");
        cache.write_bytes(&key, b"payload-data").unwrap();
        let raw = std::fs::read(cache.path_for(&key)).unwrap();
        assert_eq!(raw, framed(b"payload-data"));
        assert_eq!(cache.read_bytes(&key).as_deref(), Some(b"payload-data".as_slice()));
        assert_eq!(cache.corrupt_reads(), 0);

        // Corrupt a payload byte and verify detection + counting + replacement.
        let mut damaged = raw.clone();
        damaged[2] ^= 0x01;
        std::fs::write(cache.path_for(&key), &damaged).unwrap();
        assert_eq!(cache.read_bytes_checked(&key), ReadResult::Corrupt);
        assert_eq!(cache.read_bytes(&key), None);
        assert_eq!(cache.corrupt_reads(), 1);
        cache.write_bytes_replace(&key, b"healed-data").unwrap();
        assert_eq!(cache.read_bytes(&key).as_deref(), Some(b"healed-data".as_slice()));

        // Legacy untagged entry (both > 40 bytes and < 40 bytes) is accepted as-is.
        for legacy in [
            b"a legacy entry well over forty bytes long, no trailer".as_slice(),
            b"short".as_slice(),
        ] {
            let lkey = CacheKey::new(&KeyHelper, legacy);
            let path = cache.path_for(&lkey);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, legacy).unwrap();
            assert_eq!(cache.read_bytes(&lkey).as_deref(), Some(legacy));
            assert_eq!(std::fs::read(&path).unwrap(), legacy);
        }
    }

    #[test]
    fn get_or_convert_keeps_raw_format() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let converter = TestConverter(|input: &[u8]| Ok(input.to_vec()));
        let path = cache.get_or_convert(&converter, b"raw").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"raw");
    }

    #[test]
    fn generation_slot_spreads_hex_prefixes_across_all_slots() {
        let mut counts = [0usize; GENERATION_SLOTS];
        for b in 0u8..=u8::MAX {
            let name = format!("{b:02x}");
            counts[generation_slot(Path::new(&name))] += 1;
        }
        assert!(counts.iter().all(|&c| c == 256 / GENERATION_SLOTS), "counts: {counts:?}");
    }

    #[test]
    fn write_generation_is_shared_across_handles_to_the_same_root() {
        let dir = TestDir::new();
        let root = dir.0.root().to_path_buf();
        let handle_a = Cache {
            root: root.clone(),
            shards_ready: Arc::new(OnceLock::new()),
            stats: Arc::default(),
            generations: generations_for(&root),
        };
        let handle_b = Cache {
            root: root.clone(),
            shards_ready: Arc::new(OnceLock::new()),
            stats: Arc::default(),
            generations: generations_for(&root),
        };
        let key = CacheKey::new(&KeyHelper, b"cross-handle-publication");
        let before = handle_a.write_generation(&key);
        handle_b.write_bytes(&key, b"published").unwrap();
        let after = handle_a.write_generation(&key);
        assert_ne!(before, after, "write through handle B must advance handle A's generation");
    }
}
