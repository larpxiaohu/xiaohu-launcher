//! Every pipeline the title creates, kept on disk as the title described
//! it with the containers of its shaders, so that the next start can make
//! the host pipeline of each before the title creates it (`make::listed`).
//!
//! The title creates its whole set while it loads, the same in every run:
//! some 60,000 in its first seconds, before its menu (54,474 vertex and
//! pixel pipelines, its 2,682 compute, 2,829 with a mesh stage), and some
//! 23,500 after the start is pressed, about 23 s before its world's first
//! frame (21,984 of them with a mesh stage: the world's materials); tens
//! more in minutes of play. It never says which of
//! them a place in the world draws with: its own are precompiled, so it
//! creates every permutation and binds what it needs. Compiled anew the
//! second batch takes minutes (3.5 of them on 32 threads) and
//! the title gives it 23 seconds; with this list they are compiled while
//! the menu shows.
//!
//! A record is one creation: its shaders by stage and container hash, then
//! the subobjects of its stream that the graphics state reads
//! (`GraphicsState::read`), as the title passed them, with an input
//! layout's elements and names written out in place of its pointers. A
//! record replayed goes through the same reading as the title's call, so
//! the list outlives a change to how those subobjects are read, and a
//! change to the translator. A subobject type the reading newly takes is
//! not in the records written before: the runs after such a change list
//! those creations again, and the files are then to be deleted for a run
//! to write anew.
//!
//! Three files beside the pipelines' blobs. [`FILE`]: [`TAG`], then each record
//! behind its length. [`SHADERS_FILE`]: the containers the records name.
//! [`QUADS_FILE`]: the keys of the pipelines a draw asked a quad mask
//! variant of, which the title says only at the draw ([`note_quad`]). A
//! run appends what the files lack; creations are told apart by the key a
//! title pipeline has across runs (`make::key_of`: the title's bytes can
//! differ in their padding). The creating thread only puts its record
//! aside ([`note`]); the files are read and written by whoever saves
//! ([`save`]: the blobs' writer, and the end). A run's first save reuses the
//! keys scanned at startup when available, else reads the files whole and
//! works out every record's key on the saving thread. A file's reading ends
//! at the first record that does not read (one a kill cut short), and the
//! next append writes over it.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use super::Shader;
use super::host::GraphicsState;
use super::make::Described;

const FILE: &str = "created-pipelines.bin";
const TAG: &[u8; 8] = b"VICPSOS1";
/// The containers of the listed creations' shaders, each behind its length.
const SHADERS_FILE: &str = "created-shaders.bin";
const SHADERS_TAG: &[u8; 8] = b"VICPSHD1";
/// The keys of the pipelines a draw asked a quad mask variant of, a line each.
const QUADS_FILE: &str = "quad-pipelines.txt";
/// The keys of the graphics pipelines a draw actually used, a line each.
const DRAWN_FILE: &str = "drawn-pipelines.txt";
/// The keys of the compute pipelines a dispatch actually used, a line each
/// ([`note_dispatched`]; `XIAOHU_KEEP_COMPUTE=dispatched`, `make::keep_compute`).
const DISPATCHED_FILE: &str = "dispatched-pipelines.txt";
/// The keys of the earliest non-quad mesh pipelines drawn in a session, in
/// first-draw order (`XIAOHU_MESH_WARM_EARLY`).
const EARLY_MESH_FILE: &str = "early-mesh-pipelines.txt";

/// The stages a record names, by their number in it.
pub(super) const STAGES: [&str; 8] = ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];

/// The input layout's subobject type: the one whose data is pointers.
const INPUT_LAYOUT: u32 = 12;

/// One creation, taken down while the title's description is read.
pub(crate) struct Record {
    /// Per shader: its stage's number, then its container hash.
    shaders: Vec<u8>,
    count: u8,
    /// The subobjects of a stream, each as its type, its length and its
    /// data; `None` for a description that is no stream.
    state: Option<Vec<u8>>,
}

impl Record {
    pub(crate) fn new(stream: bool) -> Record {
        // Room for a usual creation (some 600 bytes), so that it grows no more.
        Record { shaders: Vec::new(), count: 0, state: stream.then(|| Vec::with_capacity(1024)) }
    }

    pub(crate) fn shader(&mut self, s: &Shader) {
        let (Some(stage), Ok(hash)) = (STAGES.iter().position(|&n| n == s.stage), u64::from_str_radix(&s.hash, 16))
        else {
            return;
        };
        self.shaders.push(stage as u8);
        self.shaders.extend_from_slice(&hash.to_le_bytes());
        self.count += 1;
    }

    /// Takes down a subobject the graphics state read.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`, `size` bytes long.
    pub(crate) unsafe fn subobject(&mut self, kind: u32, at: *const u8, size: usize) {
        let Some(state) = &mut self.state else { return };
        // The data goes in behind its type and a length written when it is known.
        let start = state.len();
        state.extend_from_slice(&kind.to_le_bytes());
        state.extend_from_slice(&[0; 4]);
        let data = &mut *state;
        if kind == INPUT_LAYOUT {
            // SAFETY: an input layout's description lies at +8; its
            // elements and their names are the title's, alive for the call.
            unsafe {
                let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                if layout.pInputElementDescs.is_null() {
                    state.truncate(start);
                    return;
                }
                let elements = std::slice::from_raw_parts(layout.pInputElementDescs, layout.NumElements as usize);
                data.extend_from_slice(&layout.NumElements.to_le_bytes());
                for e in elements {
                    let name = CStr::from_ptr(e.SemanticName.0.cast()).to_bytes();
                    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
                    data.extend_from_slice(name);
                    for field in [
                        e.SemanticIndex,
                        e.Format.0 as u32,
                        e.InputSlot,
                        e.AlignedByteOffset,
                        e.InputSlotClass.0 as u32,
                        e.InstanceDataStepRate,
                    ] {
                        data.extend_from_slice(&field.to_le_bytes());
                    }
                }
            }
        } else {
            // SAFETY: the caller's subobject; its data begins at +4.
            data.extend_from_slice(unsafe { std::slice::from_raw_parts(at.add(4), size.saturating_sub(4)) });
        }
        let len = (state.len() - start - 8) as u32;
        state[start + 4..start + 8].copy_from_slice(&len.to_le_bytes());
    }

    fn body(&self) -> Vec<u8> {
        let mut body = vec![self.count];
        body.extend_from_slice(&self.shaders);
        body.push(u8::from(self.state.is_some()));
        body.extend_from_slice(self.state.as_deref().unwrap_or_default());
        body
    }
}

/// Parses a 32-hex pipeline key into 16 compact bytes.
pub(super) fn parse_hex16(s: &str) -> Option<[u8; 16]> {
    let b = s.as_bytes();
    if b.len() != 32 {
        return None;
    }
    let hex = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = (hex(b[2 * i])? << 4) | hex(b[2 * i + 1])?;
    }
    Some(out)
}

fn parse_shader_hash(s: &str) -> Option<u64> {
    (s.len() == 16).then(|| u64::from_str_radix(s, 16).ok()).flatten()
}

fn merge_sets<T: Eq + std::hash::Hash>(target: &mut HashSet<T>, mut incoming: HashSet<T>) {
    if incoming.len() > target.len() {
        std::mem::swap(target, &mut incoming);
    }
    target.extend(incoming);
}

/// A catalog file as it was read, to tell later whether it still holds the
/// exact same bytes without re-parsing its records: missing, or its length
/// and BLAKE3 content hash. Using a content digest instead of filesystem
/// metadata avoids timestamp-resolution and delayed-write-time holes (such as
/// FAT's 2 s granularity or same-length in-place overwrites with an unchanged
/// mtime).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FileFingerprint {
    Missing,
    Present { len: u64, hash: blake3::Hash },
    /// [`SHADERS_FILE`], by the hashes its containers have anyway: a hash
    /// over them, in the file's order ([`containers_hash`]).
    Containers { len: u64, hash: blake3::Hash },
}

/// One hash over those of the containers of a store, in its order. With the
/// store's length it says every byte: a container's length goes before it.
fn containers_hash<'a>(of: impl Iterator<Item = &'a blake3::Hash>) -> blake3::Hash {
    let mut all = blake3::Hasher::new();
    for hash in of {
        all.update(hash.as_bytes());
    }
    all.finalize()
}

/// `XIAOHU_CATALOG_QUICK_CHECK=1`: a warm start hashes the containers' store
/// once, not twice, and a save reads through only the catalog it appends to.
fn quick_check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool_default_off(
        &ON,
        "XIAOHU_CATALOG_QUICK_CHECK",
        "hash the stored shader containers once at a start and check only the catalog a save appends to",
    )
}

impl FileFingerprint {
    fn from_bytes(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            Self::Missing
        } else {
            Self::Present {
                len: bytes.len() as u64,
                hash: blake3::hash(bytes),
            }
        }
    }

    /// Whether the file at `path` still matches `self` and ends at `whole`
    /// (no torn trailing bytes). Checks length before streaming the digest so
    /// grown, truncated, missing, or torn files reject without hashing.
    fn matches_at(self, path: &Path, whole: u64) -> bool {
        match self {
            Self::Missing => {
                whole == 0
                    && matches!(
                        std::fs::File::open(path),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound
                    )
            }
            Self::Present { len, hash } => {
                if len != whole {
                    return false;
                }
                let Ok(file) = std::fs::File::open(path) else {
                    return false;
                };
                if file.metadata().map_or(true, |m| m.len() != len) {
                    return false;
                }
                let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
                let mut hasher = blake3::Hasher::new();
                let mut buf = [0u8; 64 * 1024];
                let mut read_total = 0u64;
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            read_total += n as u64;
                            hasher.update(&buf[..n]);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => return false,
                    }
                }
                read_total == len && hasher.finalize() == hash
            }
            Self::Containers { len, hash } => {
                len == whole && Self::containers_at(path, len).is_ok_and(|at| at == Some(hash))
            }
        }
    }

    /// [`containers_hash`] of the store at `path`, one container in memory at
    /// a time; `None` where it is no whole store of `len` bytes.
    fn containers_at(path: &Path, len: u64) -> std::io::Result<Option<blake3::Hash>> {
        let file = std::fs::File::open(path)?;
        if file.metadata()?.len() != len {
            return Ok(None);
        }
        let mut file = std::io::BufReader::with_capacity(64 * 1024, file);
        let mut tag = [0; SHADERS_TAG.len()];
        file.read_exact(&mut tag)?;
        if tag != *SHADERS_TAG {
            return Ok(None);
        }
        let mut left = len - tag.len() as u64;
        let mut hashes = Vec::new();
        let mut container = Vec::new();
        while left > 0 {
            let mut size = [0; 4];
            file.read_exact(&mut size)?;
            let size = u32::from_le_bytes(size);
            let Some(rest) = left.checked_sub(4 + u64::from(size)) else {
                return Ok(None);
            };
            left = rest;
            container.resize(size as usize, 0);
            file.read_exact(&mut container)?;
            hashes.push(blake3::hash(&container));
        }
        Ok(Some(containers_hash(hashes.iter())))
    }
}

/// Consolidated deduplicated tracking table for this run's creations and on-disk
/// keys (avoiding redundant duplicate `String` sets between `NOTED` and `DISK`).
///
/// Once `seeded_*` is true, `keys`/`shaders`/`quads` hold the exact union of
/// on-disk entries and pending `fresh*` items (plus any in-flight `save()`
/// batch), so `note()` skips already-recorded creations in O(1) without
/// allocating record bodies or cloning shader containers.
#[derive(Default)]
struct Noted {
    keys: HashSet<[u8; 16]>,
    fresh: Vec<([u8; 16], Vec<u8>)>,
    seeded_pipelines: bool,
    seeded_whole: u64,
    seeded_pipeline_count: usize,
    seeded_pipelines_fp: Option<FileFingerprint>,

    shaders: HashSet<u64>,
    fresh_shaders: Vec<(u64, Vec<u8>)>,
    seeded_shaders: bool,
    seeded_shaders_whole: u64,
    seeded_shaders_fp: Option<FileFingerprint>,

    quads: HashSet<[u8; 16]>,
    fresh_quads: Vec<String>,
    seeded_quads: bool,

    drawn: HashSet<[u8; 16]>,
    fresh_drawn: Vec<String>,
    seeded_drawn: bool,

    dispatched: HashSet<String>,
    fresh_dispatched: Vec<String>,
}

static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

/// The title created the pipeline with `key`, described by `record`, of
/// `shaders`: put aside for the next save, with the containers of its
/// shaders, if this run has not seen the key. Nothing is kept without a
/// cache folder.
pub(crate) fn note(key: &str, record: &Record, shaders: &[Arc<Shader>]) {
    if super::blobs::dir().is_none() {
        return;
    }
    let Some(key16) = parse_hex16(key) else {
        return;
    };
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    note_in(noted.get_or_insert_with(Noted::default), key16, record, shaders);
}

fn note_in(noted: &mut Noted, key16: [u8; 16], record: &Record, shaders: &[Arc<Shader>]) {
    let new = noted.keys.insert(key16);
    if new {
        noted.fresh.push((key16, record.body()));
    }
    // A listed creation whose container the store lacks (the store was damaged
    // or removed) could be made ahead by no later start: it is stored again.
    // Only once the store has been read: before, every container would be.
    if new || noted.seeded_shaders {
        for s in shaders {
            if let Some(sh) = parse_shader_hash(&s.hash)
                && noted.shaders.insert(sh)
            {
                noted.fresh_shaders.push((sh, s.container.to_vec()));
            }
        }
    }
}

/// A draw asked for the quad mask variant of the pipeline with `key`.
pub(crate) fn note_quad(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let Some(key16) = parse_hex16(key) else {
        return;
    };
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.quads.insert(key16) {
        noted.fresh_quads.push(key.to_owned());
    }
}

/// A draw asked for the graphics pipeline with `key` (called at most once per
/// pipeline per run from `make::ready`).
pub(crate) fn note_drawn(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let Some(key16) = parse_hex16(key) else {
        return;
    };
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.drawn.insert(key16) {
        noted.fresh_drawn.push(key.to_owned());
    }
}

/// A dispatch asked for the compute pipeline with `key` (called at most once
/// per pipeline per run from `make::ready`).
pub(crate) fn note_dispatched(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.dispatched.insert(key.to_owned()) {
        noted.fresh_dispatched.push(key.to_owned());
    }
}

/// Whether anything waits for a save.
pub(crate) fn waiting() -> bool {
    let base = NOTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|n| {
            !n.fresh.is_empty()
                || !n.fresh_shaders.is_empty()
                || !n.fresh_quads.is_empty()
                || !n.fresh_drawn.is_empty()
                || !n.fresh_dispatched.is_empty()
        });
    base || early_mesh_waiting()
}

/// File offsets and on-disk pipeline count for [`save`] (held across disk
/// appends so only one save runs at a time). Key sets live solely in [`NOTED`].
struct Disk {
    whole: u64,
    pipeline_count: usize,
    shaders_whole: u64,
    /// Whether each catalog was found to be as this run read it (or was read
    /// again), which goes before its first append.
    pipelines_checked: bool,
    shaders_checked: bool,
    drawn: HashSet<String>,
    drawn_whole: u64,
    dispatched: HashSet<String>,
    dispatched_loaded: bool,
}

static DISK: Mutex<Option<Disk>> = Mutex::new(None);

impl Disk {
    fn append_drawn(&mut self, path: &Path, pending: &mut Vec<String>) -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        // A failed write can leave whole keys before a torn one. Re-index on the
        // first nonempty file or a changed length. Normal saves reuse the index.
        if file.metadata()?.len() != self.drawn_whole {
            let bytes = std::fs::read(path)?;
            let (keys, whole) = drawn_index(&bytes);
            let mut end = whole as u64;
            if whole != bytes.len() {
                // Windows append handles cannot truncate. Refuse to trim a file
                // that changed while we were reading it.
                let repair = std::fs::OpenOptions::new().write(true).open(path)?;
                if repair.metadata()?.len() != bytes.len() as u64 {
                    return Err(std::io::Error::other(
                        "drawn pipeline history changed during recovery",
                    ));
                }
                repair.set_len(end)?;
            } else if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                file.write_all(b"\n")?;
                end += 1;
            }
            self.drawn = keys;
            self.drawn_whole = end;
        }
        pending.retain(|key| !self.drawn.contains(key));
        let batch: String = pending.iter().map(|key| format!("{key}\n")).collect();
        file.write_all(batch.as_bytes())?;
        self.drawn_whole += batch.len() as u64;
        Ok(())
    }

    fn save_dispatched(&mut self, path: &Path, pending: &[String]) -> std::io::Result<()> {
        let already_loaded = self.dispatched_loaded;
        if !already_loaded {
            let existing = match std::fs::read(path) {
                Ok(bytes) => dispatched_index(&bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashSet::new(),
                Err(e) => return Err(e),
            };
            self.dispatched = existing;
            self.dispatched_loaded = true;
        }
        if !pending
            .iter()
            .any(|key| is_valid_dispatched_key(key) && !self.dispatched.contains(key))
        {
            return Ok(());
        }
        let mut merged = if already_loaded {
            let on_disk = match std::fs::read(path) {
                Ok(bytes) => dispatched_index(&bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashSet::new(),
                Err(e) => return Err(e),
            };
            let mut combined = on_disk;
            combined.extend(self.dispatched.iter().cloned());
            combined
        } else {
            self.dispatched.clone()
        };
        for key in pending {
            if is_valid_dispatched_key(key) {
                merged.insert(key.clone());
            }
        }
        let mut sorted: Vec<&str> = merged.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        let mut payload = String::with_capacity(sorted.len().saturating_mul(33));
        for key in sorted {
            payload.push_str(key);
            payload.push('\n');
        }
        write_dispatched_atomic(path, payload.as_bytes())?;
        self.dispatched = merged;
        Ok(())
    }
}

fn seed_pipelines_in(
    noted_lock: &Mutex<Option<Noted>>,
    disk_keys: HashSet<[u8; 16]>,
    whole: u64,
    fp: FileFingerprint,
    force: bool,
) {
    let mut guard = noted_lock.lock().unwrap_or_else(|e| e.into_inner());
    let noted = guard.get_or_insert_with(Noted::default);
    if noted.seeded_pipelines && !force {
        return;
    }
    let on_disk_count = disk_keys.len();
    noted.fresh.retain(|(k, _)| !disk_keys.contains(k));
    if force {
        noted.keys = disk_keys;
        for (k, _) in &noted.fresh {
            noted.keys.insert(*k);
        }
    } else {
        merge_sets(&mut noted.keys, disk_keys);
    }
    noted.seeded_pipelines = true;
    noted.seeded_whole = whole;
    noted.seeded_pipeline_count = on_disk_count;
    noted.seeded_pipelines_fp = Some(fp);
}

fn seed_shaders_in(
    noted_lock: &Mutex<Option<Noted>>,
    disk_shaders: HashSet<u64>,
    shaders_whole: u64,
    fp: FileFingerprint,
    force: bool,
) {
    let mut guard = noted_lock.lock().unwrap_or_else(|e| e.into_inner());
    let noted = guard.get_or_insert_with(Noted::default);
    if noted.seeded_shaders && !force {
        return;
    }
    noted.fresh_shaders.retain(|(h, _)| !disk_shaders.contains(h));
    if force {
        noted.shaders = disk_shaders;
        for (h, _) in &noted.fresh_shaders {
            noted.shaders.insert(*h);
        }
    } else {
        merge_sets(&mut noted.shaders, disk_shaders);
    }
    noted.seeded_shaders = true;
    noted.seeded_shaders_whole = shaders_whole;
    noted.seeded_shaders_fp = Some(fp);
}

fn seed_quads_in(noted_lock: &Mutex<Option<Noted>>, quad_keys: &HashSet<String>) {
    let mut disk_quads: HashSet<[u8; 16]> = HashSet::with_capacity(quad_keys.len());
    for k in quad_keys {
        if let Some(k16) = parse_hex16(k) {
            disk_quads.insert(k16);
        }
    }
    let mut guard = noted_lock.lock().unwrap_or_else(|e| e.into_inner());
    let noted = guard.get_or_insert_with(Noted::default);
    if noted.seeded_quads {
        return;
    }
    noted
        .fresh_quads
        .retain(|k| parse_hex16(k).is_some_and(|k16| !disk_quads.contains(&k16)));
    merge_sets(&mut noted.quads, disk_quads);
    noted.seeded_quads = true;
}

fn seed_drawn_in(noted_lock: &Mutex<Option<Noted>>, drawn_keys: &HashSet<String>) {
    let mut disk_drawn: HashSet<[u8; 16]> = HashSet::with_capacity(drawn_keys.len());
    for k in drawn_keys {
        if let Some(k16) = parse_hex16(k) {
            disk_drawn.insert(k16);
        }
    }
    let mut guard = noted_lock.lock().unwrap_or_else(|e| e.into_inner());
    let noted = guard.get_or_insert_with(Noted::default);
    if noted.seeded_drawn {
        return;
    }
    noted
        .fresh_drawn
        .retain(|k| parse_hex16(k).is_some_and(|k16| !disk_drawn.contains(&k16)));
    merge_sets(&mut noted.drawn, disk_drawn);
    noted.seeded_drawn = true;
}

/// Hands the pipeline keys, valid byte length, and raw bytes scanned at startup
/// directly into [`NOTED`] so `note()` skips already-stored creations
/// immediately and the first `save()` avoids re-parsing `created-pipelines.bin`
/// unless the file changed on disk meanwhile.
pub(crate) fn cache_scanned_pipeline_keys(keys: HashSet<[u8; 16]>, whole: u64, raw: &[u8]) {
    seed_pipelines_in(&NOTED, keys, whole, FileFingerprint::from_bytes(raw), false);
}

/// Hands the quad-mask keys read at startup into [`NOTED`] so `save()` never
/// keeps a duplicate quad-key set in [`DISK`].
pub(crate) fn cache_scanned_quads(quad_keys: &HashSet<String>) {
    seed_quads_in(&NOTED, quad_keys);
}

/// Hands the previously-drawn graphics pipeline keys read at startup into
/// [`NOTED`] so `save()` never re-reads `drawn-pipelines.txt`.
pub(crate) fn cache_scanned_drawn(drawn_keys: &HashSet<String>) {
    seed_drawn_in(&NOTED, drawn_keys);
}

/// Writes `bodies`, each behind its length, at `whole` of the file at
/// `path` (behind `tag` in a new file); the file's length then.
fn append<K>(path: &Path, whole: u64, tag: &[u8; 8], bodies: &[(K, Vec<u8>)]) -> std::io::Result<u64> {
    let total = usize::from(whole == 0) * tag.len()
        + bodies.iter().map(|(_, b)| 4 + b.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total);
    if whole == 0 {
        out.extend_from_slice(tag);
    }
    for (_, body) in bodies {
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    }
    let mut file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    // Truncate a torn tail, but not a file that already ends at `whole`:
    // the start may still read a clean catalog through a mapping
    // (`super::catalog`), and Windows refuses to truncate a mapped file
    // (setting the same length is otherwise a no-op). A clean file is only
    // extended, which a mapping allows.
    if file.metadata()?.len() != whole {
        file.set_len(whole)?;
    }
    file.seek(SeekFrom::End(0))?;
    file.write_all(&out)?;
    file.sync_data()?;
    Ok(whole + out.len() as u64)
}

/// Appends what was put aside and the files lack: the containers first,
/// so that the list names no shader the store has not. How many creations
/// it wrote and how many the list holds then; `None` with no cache folder
/// or nothing put aside. What a failed write leaves unwritten is put aside
/// again.
pub(crate) fn save() -> Option<std::io::Result<(usize, usize)>> {
    let dir = super::blobs::dir()?;
    // Held over the writes: one save at a time. Lock order is always `DISK -> NOTED`.
    let mut disk_guard = DISK.lock().unwrap_or_else(|e| e.into_inner());
    let res = save_to(&dir, &mut disk_guard, &NOTED);
    if early_mesh_waiting() {
        if let Err(e) = save_early_mesh_in(&dir) {
            return Some(Err(e));
        }
        if res.is_none() {
            return Some(Ok((0, disk_guard.as_ref().map_or(0, |d| d.pipeline_count))));
        }
    }
    res
}

fn save_to(
    dir: &Path,
    disk_guard: &mut Option<Disk>,
    noted_lock: &Mutex<Option<Noted>>,
) -> Option<std::io::Result<(usize, usize)>> {
    save_in(dir, disk_guard, noted_lock, quick_check())
}

/// [`save_to`]. With `quick` each catalog is checked at the first save that
/// has something to append to it, else both at the first save.
fn save_in(
    dir: &Path,
    disk_guard: &mut Option<Disk>,
    noted_lock: &Mutex<Option<Noted>>,
    quick: bool,
) -> Option<std::io::Result<(usize, usize)>> {
    let (mut pipelines_checked, mut shaders_checked) =
        disk_guard.as_ref().map_or((false, false), |d| (d.pipelines_checked, d.shaders_checked));
    let (
        has_work,
        mut need_pipelines,
        mut need_shaders,
        need_quads,
        need_drawn,
        pipelines_check,
        shaders_check,
        check_pipelines,
        check_shaders,
    ) = {
        let guard = noted_lock.lock().unwrap_or_else(|e| e.into_inner());
        let noted = guard.as_ref()?;
        let has_work = !noted.fresh.is_empty()
            || !noted.fresh_shaders.is_empty()
            || !noted.fresh_quads.is_empty()
            || !noted.fresh_drawn.is_empty()
            || !noted.fresh_dispatched.is_empty();
        (
            has_work,
            !noted.seeded_pipelines,
            !noted.seeded_shaders,
            !noted.seeded_quads,
            !noted.seeded_drawn,
            (noted.seeded_pipelines_fp, noted.seeded_whole),
            (noted.seeded_shaders_fp, noted.seeded_shaders_whole),
            !pipelines_checked && (!quick || !noted.fresh.is_empty()),
            !shaders_checked && (!quick || !noted.fresh_shaders.is_empty()),
        )
    };
    if !has_work {
        return None;
    }

    // Before the first append, verify that files seeded at startup still match what
    // was read (no external append, truncation, torn tail, or same-length
    // replacement); if either changed, re-read it so `append` never truncates
    // another instance's records or misses containers.
    let mut force_pipelines = false;
    let mut force_shaders = false;
    if check_pipelines && !need_pipelines {
        let still_matches = pipelines_check
            .0
            .is_some_and(|fp| fp.matches_at(&dir.join(FILE), pipelines_check.1));
        if !still_matches {
            need_pipelines = true;
            force_pipelines = true;
        }
    }
    if check_shaders && !need_shaders {
        let still_matches = shaders_check
            .0
            .is_some_and(|fp| fp.matches_at(&dir.join(SHADERS_FILE), shaders_check.1));
        if !still_matches {
            need_shaders = true;
            force_shaders = true;
        }
    }

    if need_pipelines {
        let raw = match std::fs::read(dir.join(FILE)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Some(Err(e)),
        };
        let fp = FileFingerprint::from_bytes(&raw);
        let mut disk_keys = HashSet::new();
        let mut states = GraphicsStates::default();
        let whole = visit_listed(&raw, |rec| {
            if let Some(k16) = parse_hex16(&rec.key_cached(&mut states)) {
                disk_keys.insert(k16);
            }
        });
        drop(states);
        drop(raw);
        seed_pipelines_in(noted_lock, disk_keys, whole, fp, force_pipelines);
    }
    if need_shaders {
        let raw = match std::fs::read(dir.join(SHADERS_FILE)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Some(Err(e)),
        };
        let fp = FileFingerprint::from_bytes(&raw);
        let mut disk_shaders = HashSet::new();
        let shaders_whole = visit_shaders(&raw, |hash, _| {
            if let Some(sh) = parse_shader_hash(&hash.to_hex()[..16]) {
                disk_shaders.insert(sh);
            }
        });
        seed_shaders_in(noted_lock, disk_shaders, shaders_whole, fp, force_shaders);
    }
    if need_quads {
        seed_quads_in(noted_lock, &read_key_file(dir, QUADS_FILE));
    }
    if need_drawn {
        seed_drawn_in(noted_lock, &read_key_file(dir, DRAWN_FILE));
    }
    pipelines_checked |= check_pipelines;
    shaders_checked |= check_shaders;

    let (
        new,
        new_shaders,
        new_quads,
        mut new_drawn,
        new_dispatched,
        seeded_whole,
        seeded_count,
        seeded_shaders_whole,
    ) = {
        let mut guard = noted_lock.lock().unwrap_or_else(|e| e.into_inner());
        let noted = guard.as_mut()?;
        // What was put aside since the look above, for a catalog not checked
        // yet, is left for the next save; no record goes before its containers.
        let hold_shaders = !shaders_checked && !noted.fresh_shaders.is_empty();
        let hold_pipelines = hold_shaders || !pipelines_checked;
        (
            if hold_pipelines { Vec::new() } else { std::mem::take(&mut noted.fresh) },
            if hold_shaders { Vec::new() } else { std::mem::take(&mut noted.fresh_shaders) },
            std::mem::take(&mut noted.fresh_quads),
            std::mem::take(&mut noted.fresh_drawn),
            std::mem::take(&mut noted.fresh_dispatched),
            noted.seeded_whole,
            noted.seeded_pipeline_count,
            noted.seeded_shaders_whole,
        )
    };
    let disk = disk_guard.get_or_insert_with(|| Disk {
        whole: seeded_whole,
        pipeline_count: seeded_count,
        shaders_whole: seeded_shaders_whole,
        pipelines_checked,
        shaders_checked,
        drawn: HashSet::new(),
        drawn_whole: 0,
        dispatched: HashSet::new(),
        dispatched_loaded: false,
    });
    // Checked just now, so nothing is appended yet: the lengths found there.
    if check_pipelines {
        disk.pipelines_checked = true;
        disk.whole = seeded_whole;
        disk.pipeline_count = seeded_count;
    }
    if check_shaders {
        disk.shaders_checked = true;
        disk.shaders_whole = seeded_shaders_whole;
    }
    if new.is_empty()
        && new_shaders.is_empty()
        && new_quads.is_empty()
        && new_drawn.is_empty()
        && new_dispatched.is_empty()
    {
        return None;
    }

    let put_back = |new_shaders: Vec<(u64, Vec<u8>)>,
                    new: Vec<([u8; 16], Vec<u8>)>,
                    new_quads: Vec<String>,
                    new_drawn: Vec<String>,
                    new_dispatched: Vec<String>| {
        if let Some(noted) = noted_lock.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            noted.fresh_shaders.extend(new_shaders);
            noted.fresh.extend(new);
            noted.fresh_quads.extend(new_quads);
            noted.fresh_drawn.extend(new_drawn);
            noted.fresh_dispatched.extend(new_dispatched);
        }
    };
    if !new_shaders.is_empty() {
        match append(&dir.join(SHADERS_FILE), disk.shaders_whole, SHADERS_TAG, &new_shaders) {
            Ok(whole) => disk.shaders_whole = whole,
            Err(e) => {
                put_back(new_shaders, new, new_quads, new_drawn, new_dispatched);
                return Some(Err(e));
            }
        }
    }
    if !new.is_empty() {
        match append(&dir.join(FILE), disk.whole, TAG, &new) {
            Ok(whole) => {
                disk.whole = whole;
                disk.pipeline_count += new.len();
            }
            Err(e) => {
                put_back(Vec::new(), new, new_quads, new_drawn, new_dispatched);
                return Some(Err(e));
            }
        }
    }
    let count = new.len();
    if !new_quads.is_empty() {
        if let Err(e) = append_quads(&dir.join(QUADS_FILE), &new_quads) {
            put_back(Vec::new(), Vec::new(), new_quads, new_drawn, new_dispatched);
            return Some(Err(e));
        }
    }
    if new_drawn.iter().any(|key| !disk.drawn.contains(key)) {
        if let Err(e) = disk.append_drawn(&dir.join(DRAWN_FILE), &mut new_drawn) {
            put_back(Vec::new(), Vec::new(), Vec::new(), new_drawn, new_dispatched);
            return Some(Err(e));
        }
        disk.drawn.extend(new_drawn);
    }
    if !new_dispatched.is_empty()
        && (!disk.dispatched_loaded
            || new_dispatched
                .iter()
                .any(|key| is_valid_dispatched_key(key) && !disk.dispatched.contains(key)))
        && let Err(e) = disk.save_dispatched(&dir.join(DISPATCHED_FILE), &new_dispatched)
    {
        put_back(Vec::new(), Vec::new(), Vec::new(), Vec::new(), new_dispatched);
        return Some(Err(e));
    }
    Some(Ok((count, disk.pipeline_count)))
}

fn append_quads(path: &Path, keys: &[String]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new().create(true).read(true).append(true).open(path)?;
    let mut batch = String::new();
    // Check the file on every append. A failed write since startup seeding
    // may have left the last key without its newline.
    if file.metadata()?.len() != 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            batch.push('\n');
        }
    }
    for key in keys {
        batch.push_str(key);
        batch.push('\n');
    }
    file.write_all(batch.as_bytes())
}

/// Fast linear scan collecting complete shader container `(file_offset, slice)`
/// pairs and the valid byte length up to the last whole record.
fn scan_shader_entries<'a>(bytes: &'a [u8]) -> (Vec<(u64, &'a [u8])>, u64) {
    if !bytes.starts_with(SHADERS_TAG) {
        return (Vec::new(), 0);
    }
    let mut at = Reader::new(bytes, SHADERS_TAG.len());
    let mut whole = SHADERS_TAG.len();
    let mut entries = Vec::new();
    while let Some((offset, container)) = at.u32().and_then(|len| {
        let (start, end) = at.take_range(len as usize)?;
        Some((start as u64, &bytes[start..end]))
    }) {
        whole += 4 + container.len();
        entries.push((offset, container));
    }
    (entries, whole as u64)
}

/// Hashes complete shader container entries in parallel across up to half the
/// logical cores (max 8) at BELOW_NORMAL priority, preserving record order.
fn hash_shader_entries<'a>(entries: &[(u64, &'a [u8])]) -> Vec<(blake3::Hash, u64, &'a [u8])> {
    if entries.is_empty() {
        return Vec::new();
    }
    let logical = xiaohu_core::sim_pc::logical_processors(1);
    let threads = (logical / 2).clamp(1, 8);
    if threads <= 1 || entries.len() < 32 {
        return entries
            .iter()
            .map(|&(off, c)| (blake3::hash(c), off, c))
            .collect();
    }
    let workers = threads.min(entries.len());
    let chunk_size = entries.len().div_ceil(workers);
    let mut out = Vec::with_capacity(entries.len());
    std::thread::scope(|scope| {
        let handles: Vec<_> = entries
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    // SAFETY: plain thread priority call on our own worker thread.
                    unsafe {
                        use windows::Win32::System::Threading::*;
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    }
                    chunk
                        .iter()
                        .map(|&(off, c)| (blake3::hash(c), off, c))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for h in handles {
            if let Ok(part) = h.join() {
                out.extend(part);
            }
        }
    });
    out
}

/// Visit only complete records, hashing each container once from its actual bytes
/// in parallel across available CPU threads.
fn visit_shaders<'a>(bytes: &'a [u8], mut visit: impl FnMut(blake3::Hash, &'a [u8])) -> u64 {
    let (entries, whole) = scan_shader_entries(bytes);
    for (hash, _, container) in hash_shader_entries(&entries) {
        visit(hash, container);
    }
    whole
}

pub(crate) fn container_bytes() -> Vec<u8> {
    super::blobs::dir().and_then(|dir| std::fs::read(dir.join(SHADERS_FILE)).ok()).unwrap_or_default()
}

pub(crate) fn has_saved_catalog() -> bool {
    super::blobs::dir()
        .and_then(|dir| std::fs::metadata(dir.join(FILE)).ok())
        .is_some_and(|m| m.len() > 0)
}

pub(crate) fn list_bytes() -> Vec<u8> {
    super::blobs::dir().and_then(|dir| std::fs::read(dir.join(FILE)).ok()).unwrap_or_default()
}

/// [`list_bytes`] for the start's listing (`make::listed`): mapped with
/// `XIAOHU_CATALOG_MMAP=1` (`super::catalog`), the same copy as before
/// otherwise. A mapping is of the whole file; the caller cuts it at the
/// valid length its scan finds ([`super::catalog::Catalog::cut`]).
pub(crate) fn list_catalog() -> super::catalog::Catalog {
    catalog_in(FILE, list_bytes, super::catalog::mmap_enabled(), |bytes| bytes.len() as u64)
}

/// [`container_bytes`] for the start's listing, as [`list_catalog`]; cut at
/// the last whole container at open. Mapped also where it is to stay so
/// (`super::catalog::containers_stay_mapped`).
pub(crate) fn container_catalog() -> super::catalog::Catalog {
    let mmap = super::catalog::mmap_enabled() || super::catalog::containers_stay_mapped();
    catalog_in(SHADERS_FILE, container_bytes, mmap, |bytes| scan_shader_entries(bytes).1)
}

fn catalog_in(
    file: &str,
    copy: fn() -> Vec<u8>,
    mmap: bool,
    valid_len: impl Fn(&[u8]) -> u64,
) -> super::catalog::Catalog {
    use super::catalog::Catalog;
    if !mmap {
        return Catalog::from_vec(copy());
    }
    let Some(dir) = super::blobs::dir() else {
        return Catalog::empty();
    };
    // As the copy: a file that cannot be read is an empty catalog.
    Catalog::open_with(&dir.join(file), true, valid_len).unwrap_or_else(|error| {
        tracing::warn!(%error, file, "pipelines: a catalog could not be mapped or read");
        Catalog::empty()
    })
}

/// First 8 bytes of a BLAKE3 digest as big-endian `u64`, matching the 16
/// lowercase hex digits of `Shader::hash` without heap allocation.
pub(crate) fn short_hash(full: blake3::Hash) -> u64 {
    let bytes = full.as_bytes();
    u64::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]])
}

/// Lowercase 16-digit hex representation of a `u64` hash on the stack.
pub(crate) fn hex_u64(v: u64) -> [u8; 16] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 16];
    for (i, byte) in v.to_be_bytes().into_iter().enumerate() {
        out[i * 2] = HEX[usize::from(byte >> 4)];
        out[i * 2 + 1] = HEX[usize::from(byte & 0x0f)];
    }
    out
}

/// Compact disk-offset index into `created-shaders.bin` (`short_hash ->
/// (full_blake3, file_offset, byte_len)`) so background Tier-2 trickle can
/// resolve uncached shaders lazily without keeping ~197 MB resident in RAM.
pub(crate) struct ShaderDiskIndex {
    entries: HashMap<u64, (blake3::Hash, u64, u32)>,
}

impl ShaderDiskIndex {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn resolve_lazy(
        &self,
        file: &mut Option<std::fs::File>,
        stage: &'static str,
        short: u64,
    ) -> Option<Arc<Shader>> {
        let &(full, offset, len) = self.entries.get(&short)?;
        if let Some(existing) = super::find_shader(full) {
            return Some(existing);
        }
        if file.is_none() {
            let path = super::blobs::dir()?.join(SHADERS_FILE);
            *file = Some(std::fs::File::open(path).ok()?);
        }
        let f = file.as_mut()?;
        f.seek(SeekFrom::Start(offset)).ok()?;
        let mut buf = vec![0u8; len as usize];
        f.read_exact(&mut buf).ok()?;
        if blake3::hash(&buf) != full {
            return None;
        }
        Some(super::shader_hashed(stage, &buf, full))
    }

    /// Like [`Self::resolve_lazy`], but resolves into a caller-scoped cache
    /// via [`super::shader_ephemeral`] so Tier-2 shader containers are never
    /// pinned in permanent `SHADERS`.
    pub(crate) fn resolve_ephemeral(
        &self,
        file: &mut Option<std::fs::File>,
        stage: &'static str,
        short: u64,
        local_cache: &mut HashMap<u64, Arc<Shader>>,
    ) -> Option<Arc<Shader>> {
        if let Some(existing) = local_cache.get(&short) {
            return Some(Arc::clone(existing));
        }
        let &(full, offset, len) = self.entries.get(&short)?;
        if let Some(existing) = super::find_shader(full) {
            local_cache.insert(short, Arc::clone(&existing));
            return Some(existing);
        }
        if file.is_none() {
            let path = super::blobs::dir()?.join(SHADERS_FILE);
            *file = Some(std::fs::File::open(path).ok()?);
        }
        let f = file.as_mut()?;
        f.seek(SeekFrom::Start(offset)).ok()?;
        let mut buf = vec![0u8; len as usize];
        f.read_exact(&mut buf).ok()?;
        if blake3::hash(&buf) != full {
            return None;
        }
        let shader = super::shader_ephemeral(stage, &buf, full);
        local_cache.insert(short, Arc::clone(&shader));
        Some(shader)
    }
}

/// Scans a `created-shaders.bin` byte buffer and returns deduplicated
/// `(full_blake3_hash, container_bytes)` entries sorted by hash.
pub(crate) fn unique_containers_from_bytes<'a>(bytes: &'a [u8]) -> Vec<(blake3::Hash, &'a [u8])> {
    let (raw_entries, _) = scan_shader_entries(bytes);
    let hashed = hash_shader_entries(&raw_entries);
    let mut out: Vec<(blake3::Hash, &'a [u8])> = hashed
        .into_iter()
        .map(|(full, _, container)| (full, container))
        .collect();
    out.sort_unstable_by_key(|(h, _)| *h.as_bytes());
    out.dedup_by_key(|(h, _)| *h.as_bytes());
    out
}

/// The listed thread owns this index. Many recipes name the same shader: a
/// repeat should neither hash its bytes again nor contend with live creations.
pub(crate) struct ListedShaders<'a>(HashMap<u64, (blake3::Hash, &'a [u8], Option<Arc<Shader>>, u64)>);

impl<'a> ListedShaders<'a> {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        let (raw_entries, _) = scan_shader_entries(bytes);
        let hashed = hash_shader_entries(&raw_entries);
        let mut entries = HashMap::with_capacity(hashed.len());
        for (full, offset, container) in hashed {
            entries.insert(short_hash(full), (full, container, None, offset));
        }
        Self(entries)
    }

    /// Scans `created-shaders.bin` once for startup prewarm (hashing containers
    /// in parallel) and seeds [`NOTED`] with the resulting hash set + valid
    /// byte length so `note()` and `save()` never re-read or duplicate it.
    pub(crate) fn new_and_cache_disk(bytes: &'a [u8]) -> Self {
        let (raw_entries, whole) = scan_shader_entries(bytes);
        let hashed = hash_shader_entries(&raw_entries);
        let mut entries = HashMap::with_capacity(hashed.len());
        let mut disk_shaders = HashSet::with_capacity(hashed.len());
        let fp = if quick_check() && !bytes.is_empty() {
            FileFingerprint::Containers {
                len: bytes.len() as u64,
                hash: containers_hash(hashed.iter().map(|(full, _, _)| full)),
            }
        } else {
            FileFingerprint::from_bytes(bytes)
        };
        for (full, offset, container) in hashed {
            let short = short_hash(full);
            disk_shaders.insert(short);
            entries.insert(short, (full, container, None, offset));
        }
        seed_shaders_in(&NOTED, disk_shaders, whole, fp, false);
        Self(entries)
    }

    pub(crate) fn contains(&self, short: u64) -> bool {
        self.0.contains_key(&short)
    }

    pub(crate) fn resolve(&mut self, stage: &'static str, short: u64) -> Option<Arc<Shader>> {
        let (full, bytes, held, _) = self.0.get_mut(&short)?;
        Some(held.get_or_insert_with(|| super::shader_hashed(stage, bytes, *full)).clone())
    }

    #[cfg(test)]
    fn resolve_hex(&mut self, stage: &'static str, short: &str) -> Option<Arc<Shader>> {
        let key = u64::from_str_radix(short, 16).ok()?;
        self.resolve(stage, key)
    }

    pub(crate) fn into_disk_index(self) -> ShaderDiskIndex {
        let mut entries = HashMap::with_capacity(self.0.len());
        for (sh, (full, slice, _, offset)) in self.0 {
            if let Ok(len) = u32::try_from(slice.len()) {
                entries.insert(sh, (full, offset, len));
            }
        }
        ShaderDiskIndex { entries }
    }
}

/// Deduplicates identical raw graphics-state subobject slices across the
/// pipeline catalog into shared `Arc<GraphicsState>` instances paired with
/// their startup-scoped `GraphicsState::key_str()` text. Both decoding and
/// formatting run once per distinct render state (~1.6k states across ~81k
/// graphics pipelines), `Pending` objects share the immutable state in memory,
/// and the temporary description strings are freed as soon as catalog loading
/// finishes.
#[derive(Default)]
pub(crate) struct GraphicsStates<'a>(HashMap<&'a [u8], (Arc<GraphicsState>, Described)>);

impl<'a> GraphicsStates<'a> {
    pub(crate) fn get(&mut self, raw: &'a [u8]) -> (Arc<GraphicsState>, &Described) {
        let (state, described) = self.0.entry(raw).or_insert_with(|| {
            let built = decode_graphics_state(raw);
            let desc = Described::new(built.key_str().to_owned());
            (Arc::new(built), desc)
        });
        (Arc::clone(state), described)
    }
}

/// Inline storage for a listed recipe's `(stage, short_hash)` pairs: avoids
/// heap allocation for all typical 1-4 stage pipelines while remaining
/// lossless for arbitrary stage counts.
#[derive(Clone)]
pub(crate) struct ShaderList {
    inline: [(&'static str, u64); 4],
    len: usize,
    overflow: Vec<(&'static str, u64)>,
}

impl ShaderList {
    pub(super) const fn new() -> Self {
        Self { inline: [("", 0); 4], len: 0, overflow: Vec::new() }
    }

    pub(super) fn push(&mut self, entry: (&'static str, u64)) {
        if self.overflow.is_empty() && self.len < self.inline.len() {
            self.inline[self.len] = entry;
            self.len += 1;
        } else {
            if self.overflow.is_empty() {
                self.overflow.extend_from_slice(&self.inline[..self.len]);
            }
            self.overflow.push(entry);
        }
    }

    pub(crate) fn as_slice(&self) -> &[(&'static str, u64)] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            self.overflow.as_slice()
        }
    }
}

/// The keys of the pipelines a draw of some run asked a quad mask variant
/// of.
pub(crate) fn quads() -> HashSet<String> {
    super::blobs::dir().map_or_else(HashSet::new, |dir| read_key_file(dir, QUADS_FILE))
}

/// The keys of the graphics pipelines draws of earlier runs asked for.
pub(crate) fn drawn() -> HashSet<String> {
    super::blobs::dir()
        .and_then(|dir| std::fs::read(dir.join(DRAWN_FILE)).ok())
        .map_or_else(HashSet::new, |bytes| drawn_index(&bytes).0)
}

/// The keys of the graphics pipelines draws of earlier runs asked for, in
/// chronological first-draw order (deduplicated, preserving first occurrence).
pub(crate) fn drawn_ordered() -> Vec<String> {
    super::blobs::dir()
        .and_then(|dir| std::fs::read(dir.join(DRAWN_FILE)).ok())
        .map_or_else(Vec::new, |bytes| drawn_ordered_from_bytes(&bytes))
}

#[derive(Default)]
struct EarlyMeshNoted {
    seen: HashSet<[u8; 16]>,
    fresh: Vec<String>,
}

static EARLY_MESH_NOTED: Mutex<Option<EarlyMeshNoted>> = Mutex::new(None);

fn early_mesh_waiting() -> bool {
    EARLY_MESH_NOTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|n| !n.fresh.is_empty())
}

/// Records one non-quad mesh pipeline key drawn early in the session (called
/// at most once per pipeline per run from `make::ready` when
/// `XIAOHU_MESH_WARM_EARLY` is active). Bounded to `MESH_WARM_EARLY_MAX_CAP`.
pub(crate) fn note_early_mesh(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let Some(key16) = parse_hex16(key) else {
        return;
    };
    let mut guard = EARLY_MESH_NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = guard.get_or_insert_with(EarlyMeshNoted::default);
    if noted.seen.len() >= crate::perf_flags::MESH_WARM_EARLY_MAX_CAP {
        return;
    }
    if noted.seen.insert(key16) {
        noted.fresh.push(key.to_owned());
    }
}

/// The keys of the earliest non-quad mesh pipelines drawn in earlier runs
/// (`early-mesh-pipelines.txt`), in chronological first-draw order.
pub(crate) fn early_mesh_ordered() -> Vec<String> {
    super::blobs::dir()
        .and_then(|dir| std::fs::read(dir.join(EARLY_MESH_FILE)).ok())
        .map_or_else(Vec::new, |bytes| drawn_ordered_from_bytes(&bytes))
}

fn save_early_mesh_in(dir: &Path) -> std::io::Result<usize> {
    let mut pending = {
        let mut guard = EARLY_MESH_NOTED.lock().unwrap_or_else(|e| e.into_inner());
        let Some(noted) = guard.as_mut() else {
            return Ok(0);
        };
        if noted.fresh.is_empty() {
            return Ok(0);
        }
        std::mem::take(&mut noted.fresh)
    };
    let path = dir.join(EARLY_MESH_FILE);
    let existing = std::fs::read(&path)
        .ok()
        .map_or_else(Vec::new, |bytes| drawn_ordered_from_bytes(&bytes));
    let mut on_disk: HashSet<[u8; 16]> = existing
        .iter()
        .filter_map(|k| parse_hex16(k))
        .collect();
    let room = crate::perf_flags::MESH_WARM_EARLY_MAX_CAP.saturating_sub(on_disk.len());
    if room == 0 {
        return Ok(0);
    }
    pending.retain(|k| parse_hex16(k).is_some_and(|k16| on_disk.insert(k16)));
    if pending.len() > room {
        pending.truncate(room);
    }
    if pending.is_empty() {
        return Ok(0);
    }
    if let Err(e) = append_quads(&path, &pending) {
        let mut guard = EARLY_MESH_NOTED.lock().unwrap_or_else(|e| e.into_inner());
        let noted = guard.get_or_insert_with(EarlyMeshNoted::default);
        pending.extend(std::mem::take(&mut noted.fresh));
        noted.fresh = pending;
        return Err(e);
    }
    Ok(pending.len())
}

const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

/// Strips at most one UTF-8 byte-order mark at offset zero so text editors that
/// prepend a BOM never hide the first pipeline history key.
#[inline]
fn strip_leading_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes)
}

fn drawn_ordered_from_bytes(bytes: &[u8]) -> Vec<String> {
    let start = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let tail = if start == 0 {
        strip_leading_utf8_bom(&bytes[start..])
    } else {
        &bytes[start..]
    };
    let partial = !tail.is_empty() && tail.len() < 32 && tail.iter().all(u8::is_ascii_hexdigit);
    let whole = if partial { start } else { bytes.len() };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (idx, raw_line) in bytes[..whole].split(|&b| b == b'\n').enumerate() {
        let line = if idx == 0 { strip_leading_utf8_bom(raw_line) } else { raw_line };
        let Ok(s) = std::str::from_utf8(line) else {
            continue;
        };
        let key = s.trim();
        if !key.is_empty() && seen.insert(key.to_owned()) {
            out.push(key.to_owned());
        }
    }
    out
}

/// Writes `bytes` to a temporary file beside `path`, synced and renamed over
/// it so `dispatched-pipelines.txt` is always whole on disk.
fn write_dispatched_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_file_name(format!("dispatched-pipelines.{}.{seq}.tmp", std::process::id()));
    let written = std::fs::File::create(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_data()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn is_valid_dispatched_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|c| c.is_ascii_hexdigit())
}

/// The keys of the compute pipelines dispatches of earlier runs asked for
/// (a torn last line, cut short by a stop, is left out).
pub(crate) fn dispatched() -> HashSet<String> {
    super::blobs::dir().map_or_else(HashSet::new, |dir| dispatched_in(&dir))
}

fn dispatched_in(dir: &Path) -> HashSet<String> {
    std::fs::read(dir.join(DISPATCHED_FILE))
        .map_or_else(|_| HashSet::new(), |bytes| dispatched_index(&bytes))
}

fn dispatched_index(bytes: &[u8]) -> HashSet<String> {
    let whole = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    bytes[..whole]
        .split(|&b| b == b'\n')
        .enumerate()
        .filter_map(|(idx, line)| {
            let line = if idx == 0 { strip_leading_utf8_bom(line) } else { line };
            std::str::from_utf8(line).ok()
        })
        .map(str::trim)
        .filter(|key| is_valid_dispatched_key(key))
        .map(str::to_owned)
        .collect()
}

/// make::key_of emits 32 hex digits. Only a short hex suffix is a torn key.
/// Preserve complete keys without LF and leave unfamiliar records intact.
fn drawn_index(bytes: &[u8]) -> (HashSet<String>, usize) {
    let start = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let tail = if start == 0 {
        strip_leading_utf8_bom(&bytes[start..])
    } else {
        &bytes[start..]
    };
    let partial = !tail.is_empty() && tail.len() < 32 && tail.iter().all(u8::is_ascii_hexdigit);
    let whole = if partial { start } else { bytes.len() };
    let keys = bytes[..whole]
        .split(|&b| b == b'\n')
        .enumerate()
        .filter_map(|(idx, line)| {
            let line = if idx == 0 { strip_leading_utf8_bom(line) } else { line };
            std::str::from_utf8(line).ok()
        })
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    (keys, whole)
}

fn read_key_file(dir: &Path, file: &str) -> HashSet<String> {
    let listed = std::fs::read_to_string(dir.join(file)).unwrap_or_default();
    listed
        .strip_prefix('\u{feff}')
        .unwrap_or(&listed)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// One creation read back from the file, borrowing its raw subobject bytes
/// zero-copy from the catalog buffer.
pub(crate) struct Listed<'a> {
    /// Stage and container hash (first 8 bytes of BLAKE3 as big-endian `u64`).
    shaders: ShaderList,
    /// A stream's validated raw subobject bytes; `None` if it was no stream.
    state: Option<&'a [u8]>,
    /// Byte offset and length of this record's body inside `created-pipelines.bin`
    /// so background Tier-2 trickle can re-read individual records lazily on demand.
    pub(crate) body_offset: u64,
    pub(crate) body_len: u32,
}

impl<'a> Listed<'a> {
    /// Builds a [`Listed`] from already-validated archive recipe parts so archive
    /// precompile reuses the exact same `GraphicsStates` decoding and key logic.
    pub(super) fn from_archive_parts(shaders: ShaderList, state: Option<&'a [u8]>) -> Self {
        Self {
            shaders,
            state,
            body_offset: 0,
            body_len: 0,
        }
    }

    /// Raw subobject bytes of the graphics state, if any.
    pub(super) fn state_bytes(&self) -> Option<&'a [u8]> {
        self.state
    }

    pub(crate) fn shaders(&self) -> &[(&'static str, u64)] {
        self.shaders.as_slice()
    }

    pub(crate) fn has_graphics(&self) -> bool {
        self.state.is_some()
    }

    /// The graphics state the title's call made of these subobjects,
    /// deduplicated across identical raw subobject slices via `cache`, paired
    /// with its preformatted `key_str()` text (`None` when there is no state).
    pub(crate) fn graphics_cached<'c>(
        &self,
        cache: &'c mut GraphicsStates<'a>,
    ) -> (Option<Arc<GraphicsState>>, Option<&'c Described>) {
        match self.state {
            Some(raw) => {
                let (state, described) = cache.get(raw);
                (Some(state), Some(described))
            }
            None => (None, None),
        }
    }

    /// The graphics state decoded directly without deduplication.
    pub(crate) fn graphics(&self) -> Option<Arc<GraphicsState>> {
        self.state.map(|raw| Arc::new(decode_graphics_state(raw)))
    }

    /// The key the title pipeline has across runs (`make::key_of`), reusing
    /// decoded graphics states and cached descriptions from `cache`.
    pub(crate) fn key_cached(&self, cache: &mut GraphicsStates<'a>) -> String {
        let (_, described) = self.graphics_cached(cache);
        self.key_with(described.ok_or(""))
    }

    #[cfg(test)]
    fn key(&self) -> String {
        let described = self.graphics().map(|g| g.key_str().to_owned());
        self.key_with(Err(described.as_deref().unwrap_or("")))
    }

    /// The key this pipeline had on this PC before keys named the title's own
    /// depth format (`GraphicsState::key_str`): the lists of what was drawn
    /// here may hold it still. `None` where it is the same key. `state` is
    /// this record's.
    pub(crate) fn earlier_key(&self, state: Option<&GraphicsState>) -> Option<String> {
        Some(self.key_with(Err(state?.earlier_key_str()?)))
    }

    /// The key with a state's cached description (`Ok`), or with a plain
    /// description text (`Err`): the same key for the same text.
    pub(crate) fn key_with(&self, described: Result<&Described, &str>) -> String {
        let shaders = self.shaders();
        let mut stack = [[0u8; 16]; 4];
        let mut heap = Vec::new();
        let hexes: &[[u8; 16]] = if shaders.len() <= stack.len() {
            for (slot, &(_, h)) in stack.iter_mut().zip(shaders) {
                *slot = hex_u64(h);
            }
            &stack[..shaders.len()]
        } else {
            heap.extend(shaders.iter().map(|&(_, h)| hex_u64(h)));
            &heap
        };
        let named = shaders.iter().zip(hexes).map(|(&(stage, _), buf)| {
            (stage, std::str::from_utf8(buf).expect("ASCII hex"))
        });
        match described {
            Ok(described) => described.key(named),
            Err(text) => super::make::key_of_described(named, text),
        }
    }
}

pub(super) fn decode_graphics_state(raw: &[u8]) -> GraphicsState {
    let mut graphics = GraphicsState::default();
    let mut at = Reader::new(raw, 0);
    while !at.is_empty() {
        let (Some(kind), Some(len)) = (at.u32(), at.u32()) else { break };
        let Some(data) = at.bytes(len as usize) else { break };
        if kind == INPUT_LAYOUT {
            let Some((names, fields)) = input_layout(data) else { continue };
            graphics.set_input_layout(names, fields);
        } else {
            // The type, then the data as the title had it at +4; the
            // room of the largest subobject, so a short record reads
            // zeros.
            let mut subobject = [0u8; 4 + 336];
            subobject[..4].copy_from_slice(&kind.to_le_bytes());
            let copy_len = data.len().min(336);
            subobject[4..4 + copy_len].copy_from_slice(&data[..copy_len]);
            // SAFETY: a whole subobject of any type the state reads.
            unsafe { graphics.read(kind, subobject.as_ptr()) };
        }
    }
    graphics
}

/// An input layout's semantic names and raw element fields from a record's data.
fn input_layout(data: &[u8]) -> Option<(Vec<CString>, Vec<[u32; 6]>)> {
    let mut at = Reader::new(data, 0);
    let count = at.u32()? as usize;
    // Each element takes at least 28 bytes (4-byte name length + six u32 fields);
    // bound the preallocation so a corrupt untrusted count cannot abort on OOM.
    let cap = count.min(at.remaining() / 28);
    let mut names = Vec::with_capacity(cap);
    let mut fields = Vec::with_capacity(cap);
    for _ in 0..count {
        let len = at.u32()? as usize;
        names.push(CString::new(at.bytes(len)?).ok()?);
        fields.push([at.u32()?, at.u32()?, at.u32()?, at.u32()?, at.u32()?, at.u32()?]);
    }
    Some((names, fields))
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8], pos: usize) -> Self {
        Self { buf, pos }
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn rest(&self) -> &'a [u8] {
        &self.buf[self.pos..]
    }

    fn take_range(&mut self, len: usize) -> Option<(usize, usize)> {
        let end = self.pos.checked_add(len)?;
        if end > self.buf.len() {
            return None;
        }
        let start = self.pos;
        self.pos = end;
        Some((start, end))
    }

    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (start, end) = self.take_range(len)?;
        Some(&self.buf[start..end])
    }

    fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.bytes(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)
    }
}

/// Validates that `raw` consists strictly of well-formed `(kind, len, data)`
/// graphics-state subobject records without trailing or truncated bytes.
pub(super) fn validate_state_bytes(raw: &[u8]) -> bool {
    let mut at = Reader::new(raw, 0);
    while !at.is_empty() {
        let (Some(_kind), Some(len)) = (at.u32(), at.u32()) else {
            return false;
        };
        if at.bytes(len as usize).is_none() {
            return false;
        }
    }
    true
}

/// One record's body at `raw[body_start..body_end]`, validated in place without
/// copying subobject payloads.
fn listed<'a>(raw: &'a [u8], body_start: usize, body_end: usize) -> Option<Listed<'a>> {
    let mut at = Reader::new(&raw[..body_end], body_start);
    let mut shaders = ShaderList::new();
    for _ in 0..at.u8()? {
        let stage = *STAGES.get(usize::from(at.u8()?))?;
        shaders.push((stage, at.u64()?));
    }
    let state = match at.u8()? {
        0 => None,
        _ => {
            let subobjects = at.rest();
            while !at.is_empty() {
                let _kind = at.u32()?;
                let len = at.u32()? as usize;
                let _ = at.bytes(len)?;
            }
            Some(subobjects)
        }
    };
    Some(Listed {
        shaders,
        state,
        body_offset: body_start as u64,
        body_len: u32::try_from(body_end - body_start).ok()?,
    })
}

/// Opens `created-pipelines.bin` for random-access lazy reads by the background
/// Tier-2 trickle thread.
pub(crate) fn open_pipelines_file() -> Option<std::fs::File> {
    let dir = super::blobs::dir()?;
    std::fs::File::open(dir.join(FILE)).ok()
}

/// Reads raw bytes of a single pipeline record body from `created-pipelines.bin`
/// at `(offset, len)` without holding the full file in RAM.
pub(crate) fn read_record_bytes_at(file: &mut std::fs::File, offset: u64, len: u32) -> Option<Vec<u8>> {
    if len == 0 || len > 16 * 1024 * 1024 {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0u8; len as usize];
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// Decodes a single recipe from its body bytes.
pub(crate) fn decode_body(body: &[u8]) -> Option<Listed<'_>> {
    listed(body, 0, body.len())
}

/// Visits each valid recipe in file order, returning the append boundary
/// (0 for a file of another tag, or none). Process one at a time so decoded
/// recipes never accumulate in RAM while pending pipelines are built.
pub(crate) fn visit_listed<'a>(bytes: &'a [u8], mut visit: impl FnMut(Listed<'a>)) -> u64 {
    if !bytes.starts_with(TAG) {
        return 0;
    }
    let mut at = Reader::new(bytes, TAG.len());
    let mut whole = TAG.len();
    while let Some((len, record)) = at
        .u32()
        .and_then(|len| Some((len, at.take_range(len as usize)?)))
        .and_then(|(len, (start, end))| listed(bytes, start, end).map(|l| (len, l)))
    {
        whole += 4 + len as usize;
        visit(record);
    }
    whole as u64
}

/// Scans `bytes` once (decoding one recipe at a time) to collect each valid
/// record's `(body_start, body_end)` range and the exact valid append boundary.
pub(crate) fn scan_record_ranges(bytes: &[u8]) -> (Vec<(usize, usize)>, u64) {
    let mut ranges = Vec::new();
    let whole = visit_listed(bytes, |rec| {
        let start = rec.body_offset as usize;
        let end = start + rec.body_len as usize;
        ranges.push((start, end));
    });
    (ranges, whole)
}

/// Decodes a single recipe from `bytes[start..end]`.
pub(crate) fn decode_record<'a>(bytes: &'a [u8], start: usize, end: usize) -> Option<Listed<'a>> {
    listed(bytes, start, end)
}

/// Counts valid framed records in `<pipelines_dir>/created-pipelines.bin` without
/// decoding their graphics state subobjects (fast offline cache probe).
pub(crate) fn count_listed_records(pipelines_dir: &Path) -> usize {
    let Ok(mut file) = std::fs::File::open(pipelines_dir.join(FILE)) else {
        return 0;
    };
    let Ok(file_len) = file.metadata().map(|m| m.len()) else {
        return 0;
    };
    let mut tag = [0u8; 8];
    if file.read_exact(&mut tag).is_err() || &tag != TAG {
        return 0;
    }
    let mut pos = TAG.len() as u64;
    let mut count = 0usize;
    let mut len_buf = [0u8; 4];
    while pos + 4 <= file_len {
        if file.read_exact(&mut len_buf).is_err() {
            break;
        }
        let len = u32::from_le_bytes(len_buf) as u64;
        pos += 4;
        if pos + len > file_len {
            break;
        }
        pos += len;
        if file.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        count += 1;
    }
    count
}

#[cfg(test)]
fn parse(bytes: &[u8]) -> (Vec<Listed<'_>>, u64) {
    let mut records = Vec::new();
    let whole = visit_listed(bytes, |record| records.push(record));
    (records, whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_shaders_share_live_creations_and_ignore_a_torn_last_record() {
        let data = b"synthetic listed shader";
        let mut file = SHADERS_TAG.to_vec();
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
        file.extend_from_slice(data);
        let whole = file.len();
        file.extend_from_slice(&12u32.to_le_bytes());
        file.push(9);
        let mut count = 0;
        assert_eq!(visit_shaders(&file, |_, _| count += 1), whole as u64);
        assert_eq!(count, 1);
        let live = super::super::shader("pixel", data);
        let mut stored = ListedShaders::new(&file);
        assert!(stored.resolve("pixel", short_hash(blake3::hash(b"absent"))).is_none());
        assert!(stored.resolve_hex("pixel", "not in the file").is_none());
        for _ in 0..2 {
            assert!(Arc::ptr_eq(&live, &stored.resolve_hex("pixel", &live.hash).unwrap()));
        }
    }

    #[test]
    fn parallel_visit_shaders_preserves_order_and_hashes() {
        let mut file = SHADERS_TAG.to_vec();
        let payloads: Vec<Vec<u8>> = (0..96u32)
            .map(|i| vec![(i & 0xff) as u8; 64 + (i as usize) * 17])
            .collect();
        for p in &payloads {
            file.extend_from_slice(&(p.len() as u32).to_le_bytes());
            file.extend_from_slice(p);
        }
        let whole = file.len() as u64;
        // Append a torn length+partial payload at the end.
        file.extend_from_slice(&500u32.to_le_bytes());
        file.extend_from_slice(&[0xaa; 7]);

        let mut seen = Vec::new();
        let scanned_whole = visit_shaders(&file, |hash, slice| {
            seen.push((hash, slice.to_vec()));
        });
        assert_eq!(scanned_whole, whole);
        assert_eq!(seen.len(), payloads.len());
        for (i, ((hash, slice), want)) in seen.iter().zip(&payloads).enumerate() {
            assert_eq!(slice, want, "payload mismatch at index {i}");
            assert_eq!(*hash, blake3::hash(want), "hash mismatch at index {i}");
        }
    }

    #[test]
    fn parse_zero_copy_subobjects_and_torn_tail() {
        let mut rec = Record::new(true);
        let shader = super::super::shader("vertex", b"synthetic vs container");
        rec.shader(&shader);
        // Subobject 9 (SampleMask): 4-byte kind + 4-byte mask.
        let mut sub_mask = [0u8; 8];
        sub_mask[0..4].copy_from_slice(&9u32.to_le_bytes());
        sub_mask[4..8].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        // SAFETY: valid 8-byte subobject for kind 9.
        unsafe { rec.subobject(9, sub_mask.as_ptr(), sub_mask.len()) };

        let body = rec.body();
        let mut file = TAG.to_vec();
        file.extend_from_slice(&(body.len() as u32).to_le_bytes());
        file.extend_from_slice(&body);
        let whole = file.len() as u64;
        // Append a torn second record.
        file.extend_from_slice(&64u32.to_le_bytes());
        file.extend_from_slice(&[1, 2, 3]);

        let (records, parsed_whole) = parse(&file);
        assert_eq!(parsed_whole, whole);
        assert_eq!(records.len(), 1);
        let expected_hash = u64::from_str_radix(&shader.hash, 16).unwrap();
        assert_eq!(records[0].shaders(), &[("vertex", expected_hash)]);
        let g = records[0].graphics().expect("stream record has graphics state");
        assert!(g.describe_str().contains("305419896")); // 0x1234_5678 in decimal

        // Verify lazy single-record read from `(body_offset, body_len)` roundtrips cleanly.
        let tmp = std::env::temp_dir().join(format!(
            "xiaohu-created-lazy-{}.bin",
            std::process::id()
        ));
        std::fs::write(&tmp, &file).expect("write temp pipelines bin");
        let mut f = std::fs::File::open(&tmp).expect("open temp pipelines bin");
        let lazy_bytes = read_record_bytes_at(&mut f, records[0].body_offset, records[0].body_len)
            .expect("lazy read single record bytes");
        let lazy = decode_body(&lazy_bytes).expect("decode lazy record");
        assert_eq!(lazy.shaders(), records[0].shaders());
        assert_eq!(lazy.key(), records[0].key());
        drop(f);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn shader_disk_index_resolves_lazy_without_holding_full_buffer() {
        let payload = b"lazy tier2 shader container payload 0123456789";
        let mut file = SHADERS_TAG.to_vec();
        file.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        file.extend_from_slice(payload);

        let stored = ListedShaders::new(&file);
        let full = blake3::hash(payload);
        let expected_hash = full.to_hex()[..16].to_owned();
        let expected_u64 = short_hash(full);
        assert!(stored.contains(expected_u64));
        let index = stored.into_disk_index();
        assert!(!index.is_empty());

        let tmp = std::env::temp_dir().join(format!(
            "xiaohu-shaders-lazy-{}.bin",
            std::process::id()
        ));
        std::fs::write(&tmp, &file).expect("write temp shaders bin");
        let mut handle = Some(std::fs::File::open(&tmp).expect("open temp shaders bin"));
        let resolved = index
            .resolve_lazy(&mut handle, "pixel", expected_u64)
            .expect("lazy resolve shader");
        assert_eq!(resolved.hash, expected_hash);
        assert_eq!(resolved.container_len(), payload.len());
        drop(handle);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn drawn_key_file_reads_trimmed_lines_and_deduplicates() {
        let scratch = DrawnTestDir::new();
        let dir = &scratch.0;
        let k1 = "0123456789abcdef0123456789abcdef";
        let k2 = "fedcba9876543210fedcba9876543210";
        std::fs::write(dir.join(DRAWN_FILE), format!(" {k1} \n\n{k2}\n{k1}\n")).unwrap();
        let read = read_key_file(dir, DRAWN_FILE);
        assert_eq!(read, HashSet::from([k1.to_owned(), k2.to_owned()]));
    }

    #[test]
    fn visiting_recipes_stops_at_the_start_of_a_bad_record() {
        let recipe = [0u8, 0];
        let mut file = TAG.to_vec();
        file.extend_from_slice(&2u32.to_le_bytes());
        file.extend_from_slice(&recipe);
        let whole = file.len() as u64;
        for body in [&[1u8, 255][..], &recipe] {
            file.extend_from_slice(&(body.len() as u32).to_le_bytes());
            file.extend_from_slice(body);
        }
        let mut visited = 0;
        assert_eq!(visit_listed(&file, |_| visited += 1), whole);
        assert_eq!(visited, 1);
        let (ranges, scan_whole) = scan_record_ranges(&file);
        assert_eq!(scan_whole, whole);
        assert_eq!(ranges.len(), 1);
        assert!(decode_record(&file, ranges[0].0, ranges[0].1).is_some());

        assert_eq!(visit_listed(b"wrong tag", |_| panic!("unexpected recipe")), 0);
    }

    struct DrawnTestDir(std::path::PathBuf);

    impl DrawnTestDir {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "xiaohu-drawn-recovery-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for DrawnTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_container_the_store_lost_is_stored_again() {
        let key = [7u8; 16];
        let (kept, lost) = (
            super::super::shader("vertex", b"synthetic container the store has"),
            super::super::shader("pixel", b"synthetic container the store lost"),
        );
        let shaders = [Arc::clone(&kept), Arc::clone(&lost)];
        let hash = |s: &Shader| parse_shader_hash(&s.hash).unwrap();
        let mut noted = Noted { keys: HashSet::from([key]), ..Noted::default() };

        // The store not read yet: nothing says one is lost.
        note_in(&mut noted, key, &Record::new(false), &shaders);
        assert!(noted.fresh.is_empty() && noted.fresh_shaders.is_empty());

        noted.shaders = HashSet::from([hash(&kept)]);
        noted.seeded_shaders = true;
        for _ in 0..2 {
            note_in(&mut noted, key, &Record::new(false), &shaders);
        }
        assert!(noted.fresh.is_empty(), "the creation itself is listed already");
        let again: Vec<u64> = noted.fresh_shaders.iter().map(|(h, _)| *h).collect();
        assert_eq!(again, [hash(&lost)]);
    }

    #[test]
    fn test_dirs_made_at_once_on_many_threads_are_all_different() {
        const THREADS: usize = 16;
        for _ in 0..50 {
            let start = std::sync::Barrier::new(THREADS);
            let paths: Vec<std::path::PathBuf> = std::thread::scope(|s| {
                let made: Vec<_> = (0..THREADS)
                    .map(|_| {
                        s.spawn(|| {
                            start.wait();
                            let dir = DrawnTestDir::new();
                            let path = dir.0.clone();
                            std::mem::forget(dir);
                            path
                        })
                    })
                    .collect();
                made.into_iter().map(|t| t.join().unwrap()).collect()
            });
            let mut unique = paths.clone();
            unique.sort();
            unique.dedup();
            for path in &unique {
                let _ = std::fs::remove_dir_all(path);
            }
            assert_eq!(unique.len(), paths.len(), "two test folders got one name");
        }
    }

    struct FailAfter {
        file: std::fs::File,
        remaining: usize,
    }

    impl Write for FailAfter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.remaining == 0 {
                return Err(std::io::Error::other("simulated partial write"));
            }
            let take = buf.len().min(self.remaining);
            let written = self.file.write(&buf[..take])?;
            self.remaining -= written;
            Ok(written)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.file.flush()
        }
    }

    fn save_draws(dir: &Path, disk: &mut Option<Disk>, keys: &[&str]) {
        let disk = disk.get_or_insert_with(|| Disk {
            whole: 0,
            pipeline_count: 0,
            shaders_whole: 0,
            pipelines_checked: true,
            shaders_checked: true,
            drawn: HashSet::new(),
            drawn_whole: 0,
            dispatched: HashSet::new(),
            dispatched_loaded: false,
        });
        let mut new_drawn: Vec<String> = keys.iter().map(|key| (*key).to_owned()).collect();
        if new_drawn.iter().any(|key| !disk.drawn.contains(key)) {
            disk.append_drawn(&dir.join(DRAWN_FILE), &mut new_drawn).unwrap();
            disk.drawn.extend(new_drawn);
        }
    }

    #[test]
    fn drawn_retry_keeps_complete_lines_and_replaces_only_the_fragment() {
        let scratch = DrawnTestDir::new();
        let dir = &scratch.0;
        let path = dir.join(DRAWN_FILE);
        let mut disk = None;
        let a = "a".repeat(32);
        let b = "b".repeat(32);
        let c = "c".repeat(32);
        let d = "d".repeat(32);
        save_draws(dir, &mut disk, &[&a]);

        // One whole line and a prefix made it to disk before the batch failed.
        let mut writer = FailAfter {
            file: std::fs::OpenOptions::new().append(true).open(&path).unwrap(),
            remaining: 33 + 13,
        };
        assert!(writer.write_all(format!("{b}\n{c}\n").as_bytes()).is_err());
        drop(writer);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 33 + 33 + 13);

        // A new draw can arrive before the failed batch is retried.
        save_draws(dir, &mut disk, &[&d, &b, &c]);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{a}\n{b}\n{d}\n{c}\n")
        );
    }

    #[test]
    fn drawn_restart_keeps_a_full_key_without_a_newline_but_drops_a_short_tail() {
        let scratch = DrawnTestDir::new();
        let dir = &scratch.0;
        let path = dir.join(DRAWN_FILE);
        let a = "a".repeat(32);
        let b = "b".repeat(32);
        let c = "c".repeat(32);
        for len in [0, 1, 13, 31, 32] {
            std::fs::write(&path, format!("{a}\r\n{}", &b[..len])).unwrap();
            save_draws(dir, &mut None, &[&c, &b]);
            let expected = if len == 32 {
                format!("{a}\r\n{b}\n{c}\n")
            } else {
                format!("{a}\r\n{c}\n{b}\n")
            };
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                expected,
                "tail of {len} bytes"
            );
        }
    }

    #[test]
    fn drawn_recovery_preserves_unfamiliar_unterminated_records() {
        let scratch = DrawnTestDir::new();
        let path = scratch.0.join(DRAWN_FILE);
        let key = "a".repeat(32);
        let next = "c".repeat(32);
        for tail in ["legacy-key", &"b".repeat(33), &format!(" {key} ")] {
            std::fs::write(&path, tail).unwrap();
            save_draws(&scratch.0, &mut None, &[&next]);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                format!("{tail}\n{next}\n")
            );
        }
    }

    #[test]
    fn short_hash_and_hex_u64_match_blake3_prefix() {
        for input in [b"".as_slice(), b"a", b"shader container bytes", &[0xff; 64]] {
            let full = blake3::hash(input);
            let h = short_hash(full);
            let buf = hex_u64(h);
            assert_eq!(std::str::from_utf8(&buf).unwrap(), &full.to_hex()[..16]);
        }
        assert_eq!(std::str::from_utf8(&hex_u64(0)).unwrap(), "0000000000000000");
        assert_eq!(std::str::from_utf8(&hex_u64(0x0001_0203_abcd_ef09)).unwrap(), "00010203abcdef09");
        assert_eq!(std::str::from_utf8(&hex_u64(u64::MAX)).unwrap(), "ffffffffffffffff");
    }

    #[test]
    fn shader_list_handles_inline_and_overflow_stages() {
        let mut list = ShaderList::new();
        assert!(list.as_slice().is_empty());
        let items = [
            ("vertex", 1),
            ("pixel", 2),
            ("domain", 3),
            ("hull", 4),
            ("geometry", 5),
            ("mesh", 6),
        ];
        for (idx, &item) in items.iter().enumerate() {
            list.push(item);
            assert_eq!(list.as_slice(), &items[..=idx]);
        }
    }

    #[test]
    fn corrupt_input_layout_element_count_does_not_abort() {
        // Untrusted input-layout record with count = u32::MAX and only 4 bytes of payload
        // must fail cleanly inside `input_layout` and yield a default graphics state.
        let mut body = vec![0u8, 1u8]; // 0 shaders, has graphics state
        body.extend_from_slice(&INPUT_LAYOUT.to_le_bytes());
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(&u32::MAX.to_le_bytes());
        let mut file = TAG.to_vec();
        file.extend_from_slice(&(body.len() as u32).to_le_bytes());
        file.extend_from_slice(&body);

        let mut seen = 0;
        let whole = visit_listed(&file, |record| {
            seen += 1;
            let state = record.graphics().expect("has graphics state");
            assert_eq!(state.describe(), GraphicsState::default().describe());
        });
        assert_eq!(seen, 1);
        assert_eq!(whole, file.len() as u64);
    }

    /// What a record holds of each subobject, byte by byte: the files of
    /// earlier runs are read by it.
    #[test]
    fn a_record_writes_type_length_and_data_of_each_subobject() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        let name = CString::new("UV").unwrap();
        let element = D3D12_INPUT_ELEMENT_DESC {
            SemanticName: windows::core::PCSTR(name.as_ptr().cast()),
            SemanticIndex: 1,
            Format: DXGI_FORMAT(2),
            InputSlot: 3,
            AlignedByteOffset: 4,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
            InstanceDataStepRate: 6,
        };
        let mut record = Record::new(true);
        let mut layout = [0u64; 3];
        let mut mask = [0u8; 8];
        mask[4..].copy_from_slice(&0x55aa_u32.to_le_bytes());
        // SAFETY: whole subobjects, the layout's elements alive over the calls.
        unsafe {
            record.subobject(9, mask.as_ptr(), 8);
            // No elements: nothing of it is taken down.
            record.subobject(INPUT_LAYOUT, layout.as_ptr().cast(), 24);
            layout.as_mut_ptr().add(1).cast::<D3D12_INPUT_LAYOUT_DESC>().write_unaligned(D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: &element,
                NumElements: 1,
            });
            record.subobject(INPUT_LAYOUT, layout.as_ptr().cast(), 24);
            record.subobject(9, mask.as_ptr(), 8);
        }
        let words = |words: &[u32]| words.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        let mask = words(&[9, 4, 0x55aa]);
        let state = [&mask[..], &words(&[INPUT_LAYOUT, 34, 1, 2]), b"UV", &words(&[1, 2, 3, 4, 1, 6]), &mask[..]].concat();
        assert_eq!(record.body(), [&[0u8, 1][..], &state].concat());
    }

    #[test]
    fn graphics_state_cache_shares_identical_states_and_matches_read_describe() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        use windows::core::PCSTR;

        let sem = CString::new("POSITION").unwrap();
        // Use console-only DXGI_FORMAT(118), which `pc_format` remaps to 45,
        // so removing `pc_format` from `set_input_layout` would fail this test.
        let elem = D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(sem.as_ptr().cast()),
            SemanticIndex: 0,
            Format: DXGI_FORMAT(118),
            InputSlot: 1,
            AlignedByteOffset: 12,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        };
        let layout = D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: &elem, NumElements: 1 };
        let mut layout_sub = [0u64; 3];
        layout_sub[0] = u64::from(INPUT_LAYOUT);
        let mut mask_sub = [0u8; 8];
        mask_sub[..4].copy_from_slice(&9u32.to_le_bytes());
        mask_sub[4..8].copy_from_slice(&0x55aa_u32.to_le_bytes());

        // Reference GraphicsState populated via GraphicsState::read (and mutating after describe).
        let mut expected = GraphicsState::default();
        let default_desc = expected.describe();
        unsafe {
            layout_sub.as_mut_ptr().cast::<u8>().add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().write_unaligned(layout);
            assert!(expected.read(INPUT_LAYOUT, layout_sub.as_ptr().cast()));
            assert!(expected.read(9, mask_sub.as_ptr()));
        }
        assert_ne!(expected.describe(), default_desc, "describe cache must invalidate on mutation");

        // Record two recipes with the same graphics state bytes and one with a different mask.
        let mut rec_a = Record::new(true);
        let mut rec_b = Record::new(true);
        let mut rec_c = Record::new(true);
        let s1 = super::super::shader("vertex", b"vs-a");
        let s2 = super::super::shader("pixel", b"ps-a");
        let s3 = super::super::shader("pixel", b"ps-b");
        rec_a.shader(&s1);
        rec_a.shader(&s2);
        rec_b.shader(&s1);
        rec_b.shader(&s3);
        rec_c.shader(&s1);
        rec_c.shader(&s2);
        let mut mask_sub_c = mask_sub;
        mask_sub_c[4..8].copy_from_slice(&0x1234_u32.to_le_bytes());
        unsafe {
            for rec in [&mut rec_a, &mut rec_b] {
                rec.subobject(INPUT_LAYOUT, layout_sub.as_ptr().cast(), 24);
                rec.subobject(9, mask_sub.as_ptr(), 8);
            }
            rec_c.subobject(INPUT_LAYOUT, layout_sub.as_ptr().cast(), 24);
            rec_c.subobject(9, mask_sub_c.as_ptr(), 8);
        }

        let mut file = TAG.to_vec();
        for body in [rec_a.body(), rec_b.body(), rec_c.body()] {
            file.extend_from_slice(&(body.len() as u32).to_le_bytes());
            file.extend_from_slice(&body);
        }
        let (recipes, whole) = parse(&file);
        assert_eq!(whole, file.len() as u64);
        assert_eq!(recipes.len(), 3);

        let mut cache = GraphicsStates::default();
        let g_a = recipes[0].graphics_cached(&mut cache).0.unwrap();
        let g_b = recipes[1].graphics_cached(&mut cache).0.unwrap();
        let g_c = recipes[2].graphics_cached(&mut cache).0.unwrap();
        assert!(Arc::ptr_eq(&g_a, &g_b), "identical state slices should share one Arc<GraphicsState>");
        assert!(!Arc::ptr_eq(&g_a, &g_c));
        assert_eq!(g_a.describe(), expected.describe());
        const GOLDEN_KEY: &str = "4c62d289523e020bb8d6062ef4017d4b";
        const GOLDEN_DESC: &str = concat!(
            "D3D12_BLEND_DESC { AlphaToCoverageEnable: BOOL(0), IndependentBlendEnable: BOOL(0), RenderTarget: [",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }] } ",
            "21930 ",
            "D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE(3), CullMode: D3D12_CULL_MODE(3), FrontCounterClockwise: BOOL(0), DepthBias: 0, DepthBiasClamp: 0.0, SlopeScaledDepthBias: 0.0, DepthClipEnable: BOOL(1), MultisampleEnable: BOOL(0), AntialiasedLineEnable: BOOL(0), ForcedSampleCount: 0, ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE(0) } ",
            "D3D12_DEPTH_STENCIL_DESC { DepthEnable: BOOL(1), DepthWriteMask: D3D12_DEPTH_WRITE_MASK(1), DepthFunc: D3D12_COMPARISON_FUNC(2), StencilEnable: BOOL(0), StencilReadMask: 255, StencilWriteMask: 255, FrontFace: D3D12_DEPTH_STENCILOP_DESC { StencilFailOp: D3D12_STENCIL_OP(1), StencilDepthFailOp: D3D12_STENCIL_OP(1), StencilPassOp: D3D12_STENCIL_OP(1), StencilFunc: D3D12_COMPARISON_FUNC(8) }, BackFace: D3D12_DEPTH_STENCILOP_DESC { StencilFailOp: D3D12_STENCIL_OP(1), StencilDepthFailOp: D3D12_STENCIL_OP(1), StencilPassOp: D3D12_STENCIL_OP(1), StencilFunc: D3D12_COMPARISON_FUNC(8) } } ",
            "[\"\\\"POSITION\\\" 0 45 1 12 0 0\"] 0 0 ",
            "D3D12_RT_FORMAT_ARRAY { RTFormats: [DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0)], NumRenderTargets: 0 } ",
            "0 DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }"
        );
        assert_eq!(g_a.describe(), GOLDEN_DESC);
        assert_eq!(recipes[0].key_cached(&mut cache), GOLDEN_KEY);
        for r in &recipes {
            assert_eq!(r.key_cached(&mut cache), r.key());
        }
    }

    /// A save appends to a clean catalog while the start still reads it
    /// through a mapping (`XIAOHU_CATALOG_MMAP=1`), and still repairs a torn
    /// one, whose catalog is a copy of the valid prefix.
    #[test]
    fn an_append_runs_beside_a_mapped_catalog_and_repairs_a_torn_one() {
        use super::super::catalog::Catalog;
        let scratch = DrawnTestDir::new();
        let path = scratch.0.join(SHADERS_FILE);
        let valid = |bytes: &[u8]| scan_shader_entries(bytes).1;
        let whole = append(&path, 0, SHADERS_TAG, &[((), b"first container".to_vec())]).unwrap();
        let mapped = Catalog::open_with(&path, true, valid).unwrap();
        assert!(mapped.mapped());
        assert_eq!(mapped.len() as u64, whole);
        let end = append(&path, whole, SHADERS_TAG, &[((), b"second".to_vec())]).unwrap();
        assert_eq!(mapped.len() as u64, whole, "the mapping keeps the snapshot it opened");
        assert_eq!(scan_shader_entries(mapped.bytes()).0.len(), 1);
        let reread = std::fs::read(&path).unwrap();
        assert_eq!(reread.len() as u64, end);
        assert_eq!(scan_shader_entries(&reread).0.len(), 2);
        drop(mapped);
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(&[9, 0, 0, 0, 1]).unwrap();
        }
        let torn = Catalog::open_with(&path, true, valid).unwrap();
        assert!(!torn.mapped(), "a torn catalog is a copy");
        assert_eq!(torn.len() as u64, end);
        let after = append(&path, end, SHADERS_TAG, &[((), b"third".to_vec())]).unwrap();
        let reread = std::fs::read(&path).unwrap();
        assert_eq!(reread.len() as u64, after);
        assert_eq!(scan_shader_entries(&reread).1, after);
        assert_eq!(scan_shader_entries(&reread).0.len(), 3);
        assert_eq!(torn.len() as u64, end, "the copy keeps the prefix it read");
    }

    #[test]
    fn quad_append_keeps_keys_separate_across_restarts() {
        const A: &str = "0123456789abcdef0123456789abcdef";
        const B: &str = "fedcba9876543210fedcba9876543210";
        for ending in ["", "\n", "\r\n"] {
            let scratch = DrawnTestDir::new();
            let dir = scratch.0.as_path();
            let path = dir.join(QUADS_FILE);
            std::fs::write(&path, format!("{A}{ending}")).unwrap();
            let noted = Mutex::new(Some(Noted {
                fresh_quads: vec![A.into(), B.into()],
                ..Default::default()
            }));
            save_to(dir, &mut None, &noted).unwrap().unwrap();

            assert_eq!(
                read_key_file(dir, QUADS_FILE),
                HashSet::from([A.into(), B.into()])
            );
            let separator = if ending.is_empty() { "\n" } else { ending };
            assert_eq!(
                std::fs::read_to_string(path).unwrap(),
                format!("{A}{separator}{B}\n")
            );
        }
    }

    #[test]
    fn quad_retry_after_a_partial_line_keeps_the_next_batch_readable() {
        let scratch = DrawnTestDir::new();
        let dir = scratch.0.as_path();
        let path = dir.join(QUADS_FILE);
        let key = "0123456789abcdef0123456789abcdef";
        let noted = Mutex::new(Some(Noted {
            fresh_quads: vec![key.into()],
            ..Default::default()
        }));
        let mut disk = None;

        // Force an append error, then model a short write left on disk before
        // the queued batch is retried with the same in-memory index.
        std::fs::create_dir(&path).unwrap();
        assert!(save_to(dir, &mut disk, &noted).unwrap().is_err());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, &key[..8]).unwrap();
        save_to(dir, &mut disk, &noted).unwrap().unwrap();
        assert!(read_key_file(dir, QUADS_FILE).contains(key));
    }

    #[test]
    fn new_and_empty_quad_files_start_with_the_first_key() {
        let scratch = DrawnTestDir::new();
        let path = scratch.0.join(QUADS_FILE);
        let keys = ["first".to_owned(), "second".to_owned()];
        append_quads(&path, &keys).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
        std::fs::write(&path, "").unwrap();
        append_quads(&path, &keys).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");
    }

    #[test]
    fn a_failed_catalog_read_does_not_seed_a_truncation() {
        use std::os::windows::fs::OpenOptionsExt;
        for denied in [FILE, SHADERS_FILE] {
            let scratch = DrawnTestDir::new();
            let dir = &scratch.0;
            let mut disk = None;
            let noted = Mutex::new(Some(Noted::default()));
            for (i, body) in [b"first", b"later"].into_iter().enumerate() {
                let shader = super::super::shader("compute", body);
                let mut r = Record::new(false);
                r.shader(&shader);
                let key = super::super::make::key_of(std::iter::once((shader.stage, shader.hash.as_str())), None);
                let mut fresh = Noted::default();
                fresh.fresh.push((parse_hex16(&key).unwrap(), r.body()));
                fresh.fresh_shaders.push((parse_shader_hash(&shader.hash).unwrap(), body.to_vec()));
                *noted.lock().unwrap() = Some(fresh);
                if i == 0 {
                    save_to(dir, &mut disk, &noted).unwrap().unwrap();
                    disk = None;
                    continue;
                }
                let path = dir.join(denied);
                let old = std::fs::read(&path).unwrap();
                let busy = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
                assert!(matches!(save_to(dir, &mut disk, &noted), Some(Err(_))));
                assert!(disk.is_none());
                drop(busy);
                save_to(dir, &mut disk, &noted).unwrap().unwrap();
                assert!(std::fs::read(&path).unwrap().starts_with(&old));
                assert_eq!(parse(&std::fs::read(dir.join(FILE)).unwrap()).0.len(), 2);
                assert_eq!(scan_shader_entries(&std::fs::read(dir.join(SHADERS_FILE)).unwrap()).0.len(), 2);
            }
        }
    }

    #[test]
    fn a_first_save_keeps_records_appended_since_the_seed() {
        let scratch = DrawnTestDir::new();
        let dir = &scratch.0;
        let path = dir.join(FILE);
        let s1 = super::super::shader("compute", b"seed shader container 1");
        let s2 = super::super::shader("compute", b"seed shader container 2");
        let s3 = super::super::shader("compute", b"seed shader container 3");
        let make_rec = |s: &Arc<Shader>| {
            let mut r = Record::new(false);
            r.shader(s);
            let k = super::super::make::key_of(std::iter::once((s.stage, s.hash.as_str())), None);
            (parse_hex16(&k).unwrap(), r.body())
        };
        let (k1, b1) = make_rec(&s1);
        let (k2, b2) = make_rec(&s2);
        let (k3, b3) = make_rec(&s3);

        // Seed from a file holding record 1.
        let initial = append(&path, 0, TAG, &[(k1, b1.clone())]).unwrap();
        let raw_initial = std::fs::read(&path).unwrap();
        let noted = Mutex::new(Some(Noted::default()));
        seed_pipelines_in(
            &noted,
            HashSet::from([k1]),
            initial,
            FileFingerprint::from_bytes(&raw_initial),
            false,
        );

        // Another instance appends record 2 before our first save.
        let grown = append(&path, initial, TAG, &[(k2, b2.clone())]).unwrap();
        assert!(grown > initial);

        // Queue record 3 and run our first save: must re-read and preserve record 2.
        noted.lock().unwrap().as_mut().unwrap().fresh.push((k3, b3.clone()));
        let mut disk = None;
        assert!(matches!(save_to(dir, &mut disk, &noted), Some(Ok((1, 3)))));

        let final_raw = std::fs::read(&path).unwrap();
        let (recs, whole) = parse(&final_raw);
        assert_eq!(whole as usize, final_raw.len());
        assert_eq!(recs.len(), 3, "seeded record, externally appended record, and ours all kept");
    }

    /// With `quick`, a save with nothing for a catalog leaves it unread (here
    /// it could not be read), and the one that appends to it checks it first.
    #[test]
    fn a_quick_save_checks_a_catalog_only_before_it_appends_to_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let scratch = DrawnTestDir::new();
        let dir = &scratch.0;
        let shaders: Vec<_> = [&b"quick container 1"[..], b"quick container 2", b"quick container 3"]
            .iter()
            .map(|bytes| super::super::shader("compute", bytes))
            .collect();
        let listed = |s: &Arc<Shader>| {
            let mut r = Record::new(false);
            r.shader(s);
            let key = super::super::make::key_of(std::iter::once((s.stage, s.hash.as_str())), None);
            let short = parse_shader_hash(&s.hash).unwrap();
            ((parse_hex16(&key).unwrap(), r.body()), (short, s.container.to_vec()))
        };
        let [(r1, c1), (r2, c2), (r3, c3)] = [0, 1, 2].map(|i| listed(&shaders[i]));
        let (list, store) = (dir.join(FILE), dir.join(SHADERS_FILE));
        let list_whole = append(&list, 0, TAG, &[r1.clone()]).unwrap();
        let store_whole = append(&store, 0, SHADERS_TAG, &[c1.clone()]).unwrap();
        let noted = Mutex::new(Some(Noted::default()));
        let list_fp = FileFingerprint::from_bytes(&std::fs::read(&list).unwrap());
        seed_pipelines_in(&noted, HashSet::from([r1.0]), list_whole, list_fp, false);
        let store_fp =
            FileFingerprint::Containers { len: store_whole, hash: containers_hash([blake3::hash(&c1.1)].iter()) };
        seed_shaders_in(&noted, HashSet::from([c1.0]), store_whole, store_fp, false);

        // Only a drawn key: neither catalog is opened, though both are shut.
        let mut disk = None;
        noted.lock().unwrap().as_mut().unwrap().fresh_drawn.push("ab".repeat(16));
        {
            let shut = |path| std::fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap();
            let _shut = (shut(&list), shut(&store));
            assert!(matches!(save_in(dir, &mut disk, &noted, true), Some(Ok((0, 1)))));
        }
        let state = disk.as_ref().unwrap();
        assert!(!state.pipelines_checked && !state.shaders_checked);

        // Another run's record and container, then ours: all are kept.
        append(&list, list_whole, TAG, &[r2]).unwrap();
        append(&store, store_whole, SHADERS_TAG, &[c2]).unwrap();
        {
            let mut noted = noted.lock().unwrap();
            let noted = noted.as_mut().unwrap();
            noted.fresh.push(r3);
            noted.fresh_shaders.push(c3);
        }
        assert!(matches!(save_in(dir, &mut disk, &noted, true), Some(Ok((1, 3)))));
        let (raw, stored) = (std::fs::read(&list).unwrap(), std::fs::read(&store).unwrap());
        assert_eq!((parse(&raw).0.len(), parse(&raw).1), (3, raw.len() as u64));
        let (kept, kept_whole) = scan_shader_entries(&stored);
        assert_eq!((kept.len(), kept_whole), (3, stored.len() as u64));
    }

    #[test]
    fn a_first_save_rereads_when_a_file_is_replaced_with_same_length_contents() {
        let a = super::super::shader("pixel", b"stored shader container A");
        let b = super::super::shader("pixel", b"stored shader container B");
        assert_eq!(a.container.len(), b.container.len());
        assert_ne!(a.hash, b.hash);
        let hash_a = parse_shader_hash(&a.hash).unwrap();
        let hash_b = parse_shader_hash(&b.hash).unwrap();

        for mode in ["renamed", "in-place", "in-place-same-mtime"] {
            let scratch = DrawnTestDir::new();
            let dir = &scratch.0;
            let path = dir.join(SHADERS_FILE);
            let whole = append(&path, 0, SHADERS_TAG, &[(hash_a, a.container.to_vec())]).unwrap();
            let seeded_raw = std::fs::read(&path).unwrap();
            let fp = FileFingerprint::from_bytes(&seeded_raw);
            assert!(fp.matches_at(&path, whole), "mode={mode}: untouched seed matches");
            let by_containers =
                FileFingerprint::Containers { len: whole, hash: containers_hash([blake3::hash(&a.container)].iter()) };
            assert!(by_containers.matches_at(&path, whole), "mode={mode}: and by its containers");
            assert!(!by_containers.matches_at(&path, whole - 1), "a torn tail never matches");

            let replaced_path = dir.join("staged.bin");
            let replaced_whole = append(&replaced_path, 0, SHADERS_TAG, &[(hash_b, b.container.to_vec())]).unwrap();
            let replaced = std::fs::read(&replaced_path).unwrap();
            let _ = std::fs::remove_file(&replaced_path);
            assert_eq!(replaced.len(), seeded_raw.len());
            assert_eq!(replaced_whole, whole);

            match mode {
                "renamed" => {
                    let staged = dir.join("staged-rename.bin");
                    std::fs::write(&staged, &replaced).unwrap();
                    std::fs::rename(&staged, &path).unwrap();
                }
                "in-place" => {
                    let then = std::fs::metadata(&path).unwrap().modified().unwrap();
                    let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(&path).unwrap();
                    file.write_all(&replaced).unwrap();
                    file.set_modified(then + std::time::Duration::from_secs(2)).unwrap();
                }
                "in-place-same-mtime" => {
                    let then = std::fs::metadata(&path).unwrap().modified().unwrap();
                    let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(&path).unwrap();
                    file.write_all(&replaced).unwrap();
                    file.set_modified(then).unwrap();
                    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), then);
                }
                _ => unreachable!(),
            }
            assert!(!fp.matches_at(&path, whole), "mode={mode}: same-length replacement detected");
            assert!(!by_containers.matches_at(&path, whole), "mode={mode}: and by its containers");

            let noted = Mutex::new(Some(Noted::default()));
            seed_shaders_in(&noted, HashSet::from([hash_a]), whole, fp, false);
            noted.lock().unwrap().as_mut().unwrap().fresh_shaders.push((hash_a, a.container.to_vec()));
            let mut disk = None;
            assert!(matches!(save_to(dir, &mut disk, &noted), Some(Ok((0, 0)))), "mode={mode}");

            let mut stored = Vec::new();
            visit_shaders(&std::fs::read(&path).unwrap(), |_, body| stored.push(body.to_vec()));
            assert_eq!(stored, [b.container.to_vec(), a.container.to_vec()], "mode={mode}: A written again");
        }
    }

    #[test]
    fn dispatched_keys_leave_out_a_torn_last_line_and_other_records() {
        let keys = dispatched_index(b"aa11\nbb22\r\n\nnot a key\naa11\n\xff\xfe\ncc3");
        assert_eq!(keys, HashSet::from(["aa11".to_owned(), "bb22".to_owned()]));
        assert!(dispatched_index(b"").is_empty());
        assert!(dispatched_index(b"dd44").is_empty(), "no line ended: torn");
        assert!(dispatched_index(b"not-hex\n\x80\x81\n").is_empty());
    }

    #[test]
    fn dispatched_in_returns_empty_for_missing_empty_corrupt_or_unreadable_history() {
        let scratch = DrawnTestDir::new();
        let dir = &scratch.0;
        assert!(dispatched_in(dir).is_empty(), "missing file");

        let path = dir.join(DISPATCHED_FILE);
        std::fs::write(&path, b"").unwrap();
        assert!(dispatched_in(dir).is_empty(), "empty file");

        std::fs::write(&path, b"\x00\xffcorrupt-not-hex\npartial_without_nl").unwrap();
        assert!(dispatched_in(dir).is_empty(), "corrupt file");

        std::fs::write(&path, b"0123456789abcdef0123456789abcdef").unwrap();
        assert!(dispatched_in(dir).is_empty(), "torn single line without newline");

        let key_a = "0123456789abcdef0123456789abcdef";
        let key_b = "fedcba9876543210fedcba9876543210";
        std::fs::write(&path, format!("{key_a}\n{key_b}\n")).unwrap();
        assert_eq!(
            dispatched_in(dir),
            HashSet::from([key_a.to_owned(), key_b.to_owned()])
        );

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(dispatched_in(dir).is_empty(), "unreadable path");
    }

    #[test]
    fn dispatched_compute_keys_save_atomically_deduplicate_merge_and_retry() {
        let scratch = DrawnTestDir::new();
        let dir = &scratch.0;
        let path = dir.join(DISPATCHED_FILE);
        let key_a = "a".repeat(32);
        let key_b = "b".repeat(32);
        let key_c = "c".repeat(32);
        let key_d = "d".repeat(32);

        std::fs::write(&path, format!("{key_c}\n1234")).unwrap();

        let noted = Mutex::new(Some(Noted {
            dispatched: HashSet::from([key_b.clone(), key_a.clone()]),
            fresh_dispatched: vec![key_b.clone(), key_a.clone()],
            ..Noted::default()
        }));
        let mut disk = None;
        assert!(matches!(save_to(dir, &mut disk, &noted), Some(Ok((0, 0)))));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{key_a}\n{key_b}\n{key_c}\n"),
            "atomic write must merge existing valid keys, drop torn tail, and sort deterministically"
        );
        let dir_entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(dir_entries, vec![DISPATCHED_FILE], "no leftover temporary files");

        {
            let mut guard = noted.lock().unwrap();
            let n = guard.as_mut().unwrap();
            n.fresh_dispatched.push(key_a.clone());
            n.fresh_dispatched.push(key_d.clone());
        }
        assert!(matches!(save_to(dir, &mut disk, &noted), Some(Ok((0, 0)))));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{key_a}\n{key_b}\n{key_c}\n{key_d}\n")
        );

        let key_e = "e".repeat(32);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        {
            let mut guard = noted.lock().unwrap();
            guard.as_mut().unwrap().fresh_dispatched.push(key_e.clone());
        }
        assert!(matches!(save_to(dir, &mut disk, &noted), Some(Err(_))));
        assert_eq!(
            noted.lock().unwrap().as_ref().unwrap().fresh_dispatched,
            vec![key_e.clone()],
            "failed save must restore pending dispatched keys for retry"
        );

        std::fs::remove_dir(&path).unwrap();
        assert!(matches!(save_to(dir, &mut disk, &noted), Some(Ok((0, 0)))));
        assert!(dispatched_in(dir).contains(&key_e));
    }

    #[test]
    fn drawn_ordered_preserves_first_use_dedups_and_drops_torn_tail() {
        let a = "a".repeat(32);
        let b = "b".repeat(32);
        let c = "c".repeat(32);
        let raw = format!("{c}\n{a}\n{c}\n\n{b}\n0123456789ab");
        assert_eq!(drawn_ordered_from_bytes(raw.as_bytes()), vec![c, a, b]);
    }

    #[test]
    fn pipeline_history_files_strip_leading_utf8_bom_only_at_byte_zero() {
        let a = "0123456789abcdef0123456789abcdef";
        let b = "fedcba9876543210fedcba9876543210";

        let with_bom = format!("\u{feff}{a}\r\n{b}\r\n");
        let (drawn, whole) = drawn_index(with_bom.as_bytes());
        assert_eq!(whole, with_bom.len());
        assert_eq!(drawn, HashSet::from([a.to_owned(), b.to_owned()]));
        assert_eq!(dispatched_index(with_bom.as_bytes()), HashSet::from([a.to_owned(), b.to_owned()]));
        assert_eq!(drawn_ordered_from_bytes(with_bom.as_bytes()), vec![a.to_owned(), b.to_owned()]);

        // Single-line BOM without trailing newline: complete key kept, short torn key dropped.
        let single_full = format!("\u{feff}{a}");
        let (drawn_single, whole_single) = drawn_index(single_full.as_bytes());
        assert_eq!(whole_single, single_full.len());
        assert_eq!(drawn_single, HashSet::from([a.to_owned()]));
        assert_eq!(drawn_ordered_from_bytes(single_full.as_bytes()), vec![a.to_owned()]);

        let single_torn = "\u{feff}01234567";
        let (drawn_torn, whole_torn) = drawn_index(single_torn.as_bytes());
        assert_eq!(whole_torn, 0);
        assert!(drawn_torn.is_empty());
        assert!(drawn_ordered_from_bytes(single_torn.as_bytes()).is_empty());

        // Embedded BOM on a later line is NOT stripped for dispatched hex validation.
        let embedded = format!("{a}\n\u{feff}{b}\n");
        assert_eq!(dispatched_index(embedded.as_bytes()), HashSet::from([a.to_owned()]));

        // read_key_file strips leading BOM on quad/drawn text files.
        let scratch = DrawnTestDir::new();
        let dir = &scratch.0;
        std::fs::write(dir.join(QUADS_FILE), with_bom.as_bytes()).unwrap();
        assert_eq!(read_key_file(dir, QUADS_FILE), HashSet::from([a.to_owned(), b.to_owned()]));
    }

    #[test]
    #[ignore = "offline timing: XIAOHU_LIST_BENCH_DIR is a private, populated pipeline cache"]
    fn compare_listed_shader_resolution() {
        use std::time::Instant;
        let Some(dir) = std::env::var_os("XIAOHU_LIST_BENCH_DIR").map(std::path::PathBuf::from) else { return };
        let list_bytes = std::fs::read(dir.join(FILE)).unwrap();
        let recipes = parse(&list_bytes).0;
        let bytes = std::fs::read(dir.join(SHADERS_FILE)).unwrap();
        let mut expected = None;
        for fast in [false, true, true, false] {
            let began = Instant::now();
            let mut stored = ListedShaders::new(&bytes);
            let mut used = 0;
            let mut fingerprint = blake3::Hasher::new();
            for r in &recipes {
                for &(stage, short) in r.shaders() {
                    let s = if fast {
                        stored.resolve(stage, short).unwrap()
                    } else {
                        super::super::shader(stage, stored.0.get(&short).unwrap().1)
                    };
                    fingerprint.update(s.stage.as_bytes());
                    fingerprint.update(s.hash.as_bytes());
                    used += 1;
                }
            }
            let digest = fingerprint.finalize();
            assert_eq!(expected.get_or_insert(digest), &digest);
            println!(
                "listed resolver cached={fast} records={} references={used} containers={} ms={:.2}",
                recipes.len(),
                stored.0.len(),
                began.elapsed().as_secs_f64() * 1000.0
            );
        }
    }
}
