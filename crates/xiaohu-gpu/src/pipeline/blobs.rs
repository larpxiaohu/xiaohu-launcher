//! Compiled host pipelines kept on disk in sharded append-only pack files,
//! with transparent read fallback for legacy loose files.
//!
//! Each host pipeline's own cache, `GetCachedBlob`, is keyed by a hash of all
//! that its host description holds ([`name`]: kind, root signature, the
//! translated shaders' code, which changes when a translation does, and the
//! graphics state), and handed back at creation as
//! `D3D12_CACHED_PIPELINE_STATE`.
//!
//! - Pack files live beside the title creation lists under `entries()`:
//!   4 sharded append-only packs `blobs-{0..3}.pak` paired with flat 32-byte
//!   sidecar indices `blobs-{0..3}.idx` (`shard = key[0] as usize % 4`).
//!   Each `.pak` record begins with a 32-byte header ([`TAG`], `blob_len: u64`,
//!   16-byte BLAKE3 of the blob) followed immediately by the host's blob bytes.
//!   Legacy loose files under `<00..ff>/<30-hex>` are indexed in parallel at
//!   startup and read transparently as a fallback.
//! - Pack readers open each `.pak` with `FILE_FLAG_OVERLAPPED |
//!   FILE_FLAG_RANDOM_ACCESS` and read via overlapped `ReadFile`, avoiding
//!   Windows' synchronous `FILE_OBJECT` kernel lock serialization across
//!   worker threads.
//! - Four bounded sharded writer threads batch up to 1 MiB of records, append
//!   to `.pak` then `.idx`, publish offsets into the 16-shard in-memory
//!   `pack_index`, and only then remove keys from the 16-shard `queued_map`
//!   so concurrent readers never observe an unflushed offset.
//! - On native Windows, `entries()/driver-stamp.bin` tracks the active GPU
//!   adapter + UMD driver version so driver updates force re-verification
//!   during startup hold / preload instead of stalling mid-frame.
//! - `dir()/warm-map.bin` maps `pending_key -> blob_key` keyed by the exact
//!   translator, replacement-shader, driver, and device-limit fingerprint so
//!   warm starts and warm preloads skip already-cached pipelines in O(1).
//! - The list of the title's creations (`created`) is appended to by shard 0
//!   (at most every 20 s, from the sweep), and at the end.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::mpsc::{SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_DRIVER_INTERNAL_ERROR,
};
use windows::core::{Error, HRESULT};

/// The cache's folder for pipelines: the entries in `blobs/` under it, the
/// lists of the title's creations (`super::created`) and `warm-map.bin`
/// beside them.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keeps compiled pipelines and the lists of the title's creations in
/// `dir` from now on.
pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder they are kept in, if any.
pub(crate) fn dir() -> Option<&'static PathBuf> {
    DIR.get()
}

/// The persistent properties of the device used to create native Windows blobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowsIdentity {
    pub(crate) adapter: [u8; 32],
    pub(crate) driver: u64,
    pub(crate) pix: bool,
}

static WINDOWS_IDENTITY: OnceLock<Option<WindowsIdentity>> = OnceLock::new();

/// Called once the native Windows device and its capture mode have been selected.
pub(crate) fn set_windows_identity(identity: Option<WindowsIdentity>) {
    let _ = WINDOWS_IDENTITY.set(identity);
}

/// The native Windows folders' names: this, the adapter's hash in 64 hex
/// digits, `-`, the driver version, `-`, the capture mode.
const NATIVE_DIR_PREFIX: &str = "blobs-windows-v1-";

fn native_windows_dir(root: &Path, identity: WindowsIdentity) -> PathBuf {
    let adapter = blake3::Hash::from_bytes(identity.adapter);
    let mode = if identity.pix { "pix" } else { "plain" };
    root.join(format!("{NATIVE_DIR_PREFIX}{adapter}-{:016x}-{mode}", identity.driver))
}

/// With no folder for this adapter yet: the fullest one of the same card
/// model, driver and capture mode that another place in the PC made. The
/// adapter's hash holds the path Windows gives the device, which changes when
/// the card moves to another slot or the firmware numbers the slots anew; the
/// blobs do not, and without this every pipeline was compiled again. The stamp
/// ([`crate::host::Host::driver_stamp`]) names the model and the driver, not
/// the place, and the driver checks each blob itself.
fn same_card_entries_dir(root: &Path, target: &Path, stamp: &[u8; 32]) -> Option<PathBuf> {
    if target.exists() {
        return None;
    }
    let own = target.file_name()?.to_str()?;
    // The driver version and the capture mode.
    let ending = own.strip_prefix(NATIVE_DIR_PREFIX)?.get(64..)?;
    let mut fullest: Option<(u64, PathBuf)> = None;
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let name = entry.file_name();
        let other = name
            .to_str()
            .and_then(|n| n.strip_prefix(NATIVE_DIR_PREFIX))
            .and_then(|n| n.get(64..));
        if other != Some(ending) {
            continue;
        }
        let dir = entry.path();
        if std::fs::read(dir.join(DRIVER_STAMP_FILE)).ok().as_deref() != Some(&stamp[..]) {
            continue;
        }
        let indexed: u64 = (0..WRITER_SHARDS)
            .filter_map(|shard| std::fs::metadata(dir.join(format!("blobs-{shard}.idx"))).ok())
            .map(|m| m.len())
            .sum();
        if indexed > 0 && fullest.as_ref().is_none_or(|(most, _)| indexed > *most) {
            fullest = Some((indexed, dir));
        }
    }
    let (_, dir) = fullest?;
    tracing::info!(
        dir = %dir.display(),
        "pipeline blobs: the same card and driver in another slot made these; they are used on"
    );
    Some(dir)
}

/// Adopts an existing pre-scoped `blobs/` (or `blobs-pix/`) directory once into
/// the scoped native Windows `target` folder when its driver stamp matches (or
/// is absent), so users updating never recompile their existing cache. If the
/// legacy folder belongs to a different driver/adapter it is left untouched for
/// rollbacks; if Windows refuses the rename, the legacy folder is used in place.
fn adopt_legacy_entries_dir(
    root: &Path,
    target: &Path,
    pix: bool,
    current_stamp: Option<[u8; 32]>,
) -> PathBuf {
    if target.exists() {
        return target.to_path_buf();
    }
    let legacy = root.join(if pix { "blobs-pix" } else { "blobs" });
    if !legacy.is_dir() {
        return target.to_path_buf();
    }
    if let Some(stamp) = current_stamp
        && let Ok(existing) = std::fs::read(legacy.join(DRIVER_STAMP_FILE))
        && existing.len() == DRIVER_STAMP_LEN
        && existing.as_slice() != stamp
    {
        tracing::info!(
            legacy = %legacy.display(),
            target = %target.display(),
            "pipeline blobs: legacy blob folder belongs to another adapter or driver; leaving it intact and using scoped folder"
        );
        return target.to_path_buf();
    }
    match std::fs::rename(&legacy, target) {
        Ok(()) => {
            tracing::info!(
                from = %legacy.display(),
                to = %target.display(),
                "pipeline blobs: adopted existing blob folder for current adapter and driver"
            );
            target.to_path_buf()
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                from = %legacy.display(),
                to = %target.display(),
                "pipeline blobs: could not rename existing blob folder; continuing to use it in place"
            );
            legacy
        }
    }
}

/// Whether compiled pipelines are kept on disk and loaded from there
/// (`XIAOHU_PIPELINE_BLOBS=0` / `VICTORY_PIPELINE_BLOBS=0` turns that off).
static STABLE_PRELOAD_ORDER: AtomicBool = AtomicBool::new(false);

pub(super) fn stable_preload_order() {
    STABLE_PRELOAD_ORDER.store(true, Relaxed);
}

pub(super) fn preload_cache_available() -> bool {
    blobs_on() && entries().is_some()
}

/// Off, every pipeline is made without a blob and none is kept, while the
/// lists of the title's creations are still read and written.
fn blobs_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_PIPELINE_BLOBS")
            .or_else(|_| std::env::var("VICTORY_PIPELINE_BLOBS"))
            .ok();
        let on = blobs_switch(raw.as_deref());
        if !on {
            tracing::info!("pipeline blobs: off (XIAOHU_PIPELINE_BLOBS=0), every pipeline is made anew");
        }
        on
    })
}

/// `XIAOHU_PIPELINE_BLOBS`: `0` or `off` turns the blobs off; unset or any
/// other value keeps them.
fn blobs_switch(value: Option<&str>) -> bool {
    !value.map(str::trim).is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// The entries' folder: on native Windows scoped by adapter, driver, and PIX
/// mode (adopting a matching legacy `blobs/` folder on first start; `None` if
/// the native identity could not be established); under Wine, `blobs-pix`,
/// `blobs-<vkd3d_host>`, or `blobs`.
fn entries() -> Option<PathBuf> {
    static ENTRIES: OnceLock<PathBuf> = OnceLock::new();
    let dir = DIR.get()?;
    if crate::host::on_wine() {
        return Some(
            ENTRIES
                .get_or_init(|| {
                    if crate::pix::capturing() {
                        dir.join("blobs-pix")
                    } else if let Some(host) = vkd3d_host() {
                        dir.join(format!("blobs-{host}"))
                    } else {
                        dir.join("blobs")
                    }
                })
                .clone(),
        );
    }
    let identity = (*WINDOWS_IDENTITY.get()?)?;
    Some(
        ENTRIES
            .get_or_init(|| {
                let target = native_windows_dir(dir, identity);
                let stamp = crate::host::host().map(crate::host::Host::driver_stamp);
                stamp
                    .and_then(|stamp| same_card_entries_dir(dir, &target, &stamp))
                    .unwrap_or_else(|| adopt_legacy_entries_dir(dir, &target, identity.pix, stamp))
            })
            .clone(),
    )
}

/// Under vkd3d-proton, what it takes a cached blob by, as 16 hex digits:
/// a hash of the blob header's version, vendor and device, its build, its
/// shader interface key and the driver's cache UUID
/// (`struct vkd3d_pipeline_blob`, `d3d12_cached_pipeline_state_validate`:
/// a blob that differs in one of them is refused), read from the blob of
/// a pipeline of our own (`crate::indirect::own_pipeline`). `None` on
/// Windows, where a blob's layout is the driver's own, and if that
/// pipeline or its blob is not to be had.
fn vkd3d_host() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        if !crate::host::on_wine() {
            return None;
        }
        let Some(pso) = crate::indirect::own_pipeline() else {
            tracing::warn!("pipeline blobs: no pipeline of ours to read the host from, the entries are in `blobs`");
            return None;
        };
        // SAFETY: a live pipeline; the header is copied out before the blob is let go.
        let header = unsafe { pso.GetCachedBlob() }.ok().and_then(|blob| {
            // SAFETY: the blob's own bytes, alive until it is released.
            let bytes =
                unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
            // Version, vendor, device (12 bytes), a checksum of the
            // contents (4), then build, interface key and UUID (32).
            (bytes.len() >= 48).then(|| [&bytes[..12], &bytes[16..48]].concat())
        });
        let Some(header) = header else {
            tracing::warn!(
                "pipeline blobs: no cached blob of our own pipeline to read the host from, the entries are in `blobs`"
            );
            return None;
        };
        // FNV-1a, 64 bits.
        let hash =
            header.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let word = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap_or_default());
        let host = format!("{hash:016x}");
        tracing::info!(
            folder = %format!("blobs-{host}"),
            build = %format!("{:x}", word(12)),
            interface_key = %format!("{:x}", word(20)),
            cache_uuid = %header[28..44].iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "pipeline blobs: this host's entries (vkd3d-proton's build, its shader interface key and the driver's cache UUID)"
        );
        Some(host)
    })
    .as_deref()
}

/// Appends the title's creations the list on disk lacks
/// (`super::created::save`), persists newly drawn early-pipeline keys
/// (`super::make::save_early`), and flushes the warm-skip manifest.
pub(crate) fn save_created() {
    if DIR
        .get()
        .is_some_and(|dir| !crate::cache_space::allow_write(dir, 0))
    {
        return;
    }
    match super::created::save() {
        Some(Ok((new, listed))) if new > 0 => {
            tracing::debug!(new, listed, "pipeline creations: listed for the next start")
        }
        Some(Err(e)) => tracing::warn!(error = %e, "pipeline creations: the list for the next start is not saved"),
        _ => {}
    }
    super::make::save_early();
    save_warm_map();
}

/// The option of vkd3d-proton's `VKD3D_CONFIG` that has it keep compiled
/// pipelines in the application's library.
const APP_CACHE: &str = "pipeline_library_app_cache";

/// Called before the host device is made: under Wine (vkd3d-proton), with
/// pipelines kept on disk, asks vkd3d-proton to keep no cache of its own,
/// so that a pipeline's cached blob holds what it is made from.
pub(crate) fn prepare_host() {
    if DIR.get().is_none() || !crate::host::on_wine() {
        return;
    }
    let config = std::env::var("VKD3D_CONFIG").unwrap_or_default();
    if config.split([',', ';']).any(|o| o.trim() == APP_CACHE) {
        return;
    }
    let config = if config.trim().is_empty() { APP_CACHE.to_owned() } else { format!("{config},{APP_CACHE}") };
    // SAFETY: on Windows the standard library sets the variable under its
    // own lock with SetEnvironmentVariableW, which is safe to call while
    // other threads run; nothing holds a pointer into the environment.
    unsafe { std::env::set_var("VKD3D_CONFIG", &config) };
    tracing::info!(
        config,
        "vkd3d-proton: keeps compiled pipelines in their cached blobs, not in a cache of its own"
    );
}

/// Writes `bytes` atomically via a unique temporary sibling, flushed to disk
/// and renamed into place with bounded Windows sharing-violation retries.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let (tmp, mut file) = loop {
        let seq = TMP_SEQ.fetch_add(1, Relaxed);
        let mut name = path.as_os_str().to_os_string();
        name.push(format!(".tmp-{pid}-{seq}"));
        let candidate = PathBuf::from(name);
        match std::fs::File::create_new(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let written = file.write_all(bytes).and_then(|()| file.sync_data());
    drop(file);
    let result = written.and_then(|()| {
        const RETRY_MS: [u64; 5] = [2, 4, 8, 16, 32];
        let mut delays = RETRY_MS.into_iter();
        loop {
            match std::fs::rename(&tmp, path) {
                Ok(()) => return Ok(()),
                Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                    let Some(ms) = delays.next() else { return Err(e) };
                    std::thread::sleep(Duration::from_millis(ms));
                }
                Err(e) => return Err(e),
            }
        }
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

// ---------------------------------------------------------------------------
// Windows GPU driver version stamp (`entries()/driver-stamp.bin`)
// ---------------------------------------------------------------------------

const DRIVER_STAMP_FILE: &str = "driver-stamp.bin";
const DRIVER_STAMP_LEN: usize = 32;

/// 0 = unchecked, 1 = unchanged (warm-skip allowed), 2 = changed (re-verify blobs).
static DRIVER_STATE: AtomicU8 = AtomicU8::new(0);

pub(crate) fn driver_changed() -> bool {
    match DRIVER_STATE.load(Acquire) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    init_driver_state()
}

#[cold]
fn init_driver_state() -> bool {
    static INIT_LOCK: Mutex<()> = Mutex::new(());
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    match DRIVER_STATE.load(Acquire) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    if crate::host::on_wine() {
        DRIVER_STATE.store(1, Release);
        return false;
    }
    let Some(host) = crate::host::host() else {
        return false;
    };
    let Some(dir) = entries() else {
        if WINDOWS_IDENTITY.get() == Some(&None) {
            DRIVER_STATE.store(1, Release);
        }
        return false;
    };
    let current = host.driver_stamp();
    let path = dir.join(DRIVER_STAMP_FILE);
    let changed = match std::fs::read(&path) {
        Ok(existing) if existing.len() == DRIVER_STAMP_LEN => existing.as_slice() != current,
        _ => {
            // First time writing a stamp (or upgrading user): persist current
            // stamp immediately so existing valid caches are not invalidated.
            let _ = write_atomic(&path, &current);
            false
        }
    };
    if changed {
        tracing::info!(
            path = %path.display(),
            "pipeline blobs: GPU adapter or driver version changed; cached blobs will be re-verified"
        );
        DRIVER_STATE.store(2, Release);
    } else {
        DRIVER_STATE.store(1, Release);
    }
    changed
}

/// Writes the current GPU adapter/driver stamp and clears the driver-changed
/// flag once preload or startup hold verification completes.
pub(crate) fn commit_driver_stamp() {
    if crate::host::on_wine() {
        DRIVER_STATE.store(1, Release);
        return;
    }
    let Some(dir) = entries() else {
        return;
    };
    let Some(host) = crate::host::host() else {
        return;
    };
    let current = host.driver_stamp();
    let path = dir.join(DRIVER_STAMP_FILE);
    if let Err(e) = write_atomic(&path, &current) {
        tracing::warn!(error = %e, path = %path.display(), "pipeline blobs: failed to commit driver stamp");
        return;
    }
    DRIVER_STATE.store(1, Release);
}

// ---------------------------------------------------------------------------
// Warm-skip manifest (`dir()/warm-map-<16hex>.bin`, fallback `warm-map.bin`)
// ---------------------------------------------------------------------------

const WARM_MAP_FILE: &str = "warm-map.bin";
const WARM_MAP_IDENTITY_PREFIX: &str = "warm-map-";
const WARM_MAP_IDENTITY_SUFFIX: &str = ".bin";
const WARM_MAP_IDENTITY_HEX_BYTES: usize = 8;
/// Maximum number of per-identity warm-skip manifests retained on disk
/// (including the active run's manifest).
const MAX_WARM_MAPS: usize = 16;
const WARM_MAP_TAG: &[u8; 8] = b"VICWMAP1";
const WARM_MAP_HEADER: usize = 8 + 32;
const WARM_MAP_REC_SIZE: usize = 32;

/// Per-identity warm-map path under `dir` using the 64-bit prefix of `fp`.
/// The file header still verifies all 32 bytes of `fp`.
fn warm_map_identity_path(dir: &Path, fp: &[u8; 32]) -> PathBuf {
    use std::fmt::Write;
    let mut name = String::with_capacity(
        WARM_MAP_IDENTITY_PREFIX.len()
            + WARM_MAP_IDENTITY_HEX_BYTES * 2
            + WARM_MAP_IDENTITY_SUFFIX.len(),
    );
    name.push_str(WARM_MAP_IDENTITY_PREFIX);
    for b in &fp[..WARM_MAP_IDENTITY_HEX_BYTES] {
        let _ = write!(name, "{b:02x}");
    }
    name.push_str(WARM_MAP_IDENTITY_SUFFIX);
    dir.join(name)
}

fn is_identity_warm_map_name(name: &str) -> bool {
    let Some(hex) = name
        .strip_prefix(WARM_MAP_IDENTITY_PREFIX)
        .and_then(|rest| rest.strip_suffix(WARM_MAP_IDENTITY_SUFFIX))
    else {
        return false;
    };
    hex.len() == WARM_MAP_IDENTITY_HEX_BYTES * 2
        && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn touch_warm_map_modified(dir: &Path, path: &Path) {
    // Recency matters only relative to the other identities. Avoid dirtying
    // the file's mtime when it is already strictly newest.
    let Ok(ours) = std::fs::metadata(path).and_then(|m| m.modified()) else {
        return;
    };
    let Ok(mut entries) = std::fs::read_dir(dir) else {
        return;
    };
    let own_name = path.file_name();
    if !entries.any(|entry| {
        let Ok(entry) = entry else { return false };
        let file_name = entry.file_name();
        if Some(file_name.as_os_str()) == own_name {
            return false;
        }
        if !file_name.to_str().is_some_and(is_identity_warm_map_name) {
            return false;
        }
        entry
            .metadata()
            .ok()
            .filter(|meta| meta.is_file())
            .and_then(|meta| meta.modified().ok())
            .is_some_and(|other| other >= ours)
    }) {
        return;
    }
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
}

fn prune_identity_warm_maps(dir: &Path, own: &Path, max_keep: usize) {
    let own_name = own.file_name();
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut others: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
    for entry in read.filter_map(Result::ok) {
        let file_name = entry.file_name();
        if Some(file_name.as_os_str()) == own_name {
            continue;
        }
        let Some(name_str) = file_name.to_str().filter(|s| is_identity_warm_map_name(s)) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        others.push((modified, name_str.to_owned(), entry.path()));
    }
    let keep_others = max_keep.saturating_sub(1);
    if others.len() <= keep_others {
        return;
    }
    others.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let drop_count = others.len() - keep_others;
    for (_, _, path) in others.into_iter().take(drop_count) {
        let _ = std::fs::remove_file(path);
    }
}

fn read_warm_map_into(
    path: &Path,
    fingerprint: &[u8; 32],
    shards: &mut [RwLock<HashMap<[u8; 16], [u8; 16]>>; INDEX_SHARDS],
) -> Option<usize> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < WARM_MAP_HEADER || &bytes[..8] != WARM_MAP_TAG {
        return None;
    }
    if &bytes[8..WARM_MAP_HEADER] != fingerprint {
        return None;
    }
    let mut loaded = 0usize;
    for rec in bytes[WARM_MAP_HEADER..].chunks_exact(WARM_MAP_REC_SIZE) {
        let mut pk = [0u8; 16];
        let mut bk = [0u8; 16];
        pk.copy_from_slice(&rec[..16]);
        bk.copy_from_slice(&rec[16..32]);
        shards[index_shard(&pk)]
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .insert(pk, bk);
        loaded += 1;
    }
    Some(loaded)
}

/// Hint `pending_key`s carried over from the newest valid previous warm-skip
/// manifest when the current fingerprint's manifest is missing
/// (`XIAOHU_WARM_MAP_CARRY=1`). Stores only title `pending_key`s and never
/// trusts stale `blob_key`s from a prior build or translator configuration.
pub(super) struct WarmMapCarryHints {
    pub(super) source: PathBuf,
    pub(super) keys: HashSet<[u8; 16]>,
}

/// Reads unique `pending_key`s from any valid `VICWMAP1` manifest regardless of
/// its build fingerprint, discarding all stored `blob_key`s so nothing stale
/// can be trusted.
fn read_warm_map_pending_keys(path: &Path) -> Option<HashSet<[u8; 16]>> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < WARM_MAP_HEADER + WARM_MAP_REC_SIZE || &bytes[..8] != WARM_MAP_TAG {
        return None;
    }
    let count = (bytes.len() - WARM_MAP_HEADER) / WARM_MAP_REC_SIZE;
    let mut keys = HashSet::with_capacity(count);
    for rec in bytes[WARM_MAP_HEADER..].chunks_exact(WARM_MAP_REC_SIZE) {
        let mut pk = [0u8; 16];
        pk.copy_from_slice(&rec[..16]);
        keys.insert(pk);
    }
    (!keys.is_empty()).then_some(keys)
}

/// Scans `dir` for the newest valid non-empty previous warm-skip manifest
/// (excluding `own`) and extracts its `pending_key` set as carry-over hints.
fn find_newest_previous_warm_map_hints(dir: &Path, own: &Path) -> Option<WarmMapCarryHints> {
    let own_name = own.file_name();
    let read = std::fs::read_dir(dir).ok()?;
    let min_bytes = (WARM_MAP_HEADER + WARM_MAP_REC_SIZE) as u64;
    let mut candidates: Vec<(std::time::SystemTime, String, PathBuf)> = Vec::new();
    for entry in read.filter_map(Result::ok) {
        let file_name = entry.file_name();
        if Some(file_name.as_os_str()) == own_name {
            continue;
        }
        let Some(name_str) = file_name
            .to_str()
            .filter(|s| is_identity_warm_map_name(s) || *s == WARM_MAP_FILE)
        else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() < min_bytes {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        candidates.push((modified, name_str.to_owned(), entry.path()));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, path) in candidates {
        if let Some(keys) = read_warm_map_pending_keys(&path) {
            return Some(WarmMapCarryHints { source: path, keys });
        }
    }
    None
}

struct WarmMap {
    path: PathBuf,
    fingerprint: [u8; 32],
    shards: [RwLock<HashMap<[u8; 16], [u8; 16]>>; INDEX_SHARDS],
    loaded_entries: usize,
    dirty: AtomicBool,
    save_lock: Mutex<()>,
}

impl WarmMap {
    fn load(path: PathBuf, fingerprint: [u8; 32], accept_existing: bool) -> Self {
        let mut shards: [RwLock<HashMap<[u8; 16], [u8; 16]>>; INDEX_SHARDS] =
            std::array::from_fn(|_| RwLock::new(HashMap::new()));
        let loaded = if accept_existing {
            read_warm_map_into(&path, &fingerprint, &mut shards).unwrap_or(0)
        } else {
            0
        };
        if loaded > 0 {
            tracing::debug!(entries = loaded, path = %path.display(), "pipeline blobs: loaded warm-skip manifest");
        }
        Self {
            path,
            fingerprint,
            shards,
            loaded_entries: loaded,
            dirty: AtomicBool::new(false),
            save_lock: Mutex::new(()),
        }
    }

    /// Loads per-identity `warm-map-<16hex>.bin` under `dir`, falling back
    /// read-only to legacy `warm-map.bin` when no per-identity file exists yet
    /// (marking non-empty legacy loads dirty so the next save migrates to the
    /// per-identity file without overwriting `warm-map.bin`).
    #[cfg_attr(not(test), allow(dead_code))]
    fn load_for_dir(dir: &Path, fingerprint: [u8; 32], accept_existing: bool) -> Self {
        Self::load_for_dir_with_carry(dir, fingerprint, accept_existing, false).0
    }

    /// Like [`Self::load_for_dir`], and when `allow_carry` is true and no
    /// manifest matches `fingerprint` (while `accept_existing` is true),
    /// extracts `pending_key` hints from the newest valid previous manifest
    /// while leaving the active `WarmMap` shards completely empty until each
    /// entry is re-resolved against content-keyed `blobs-*.pak`.
    fn load_for_dir_with_carry(
        dir: &Path,
        fingerprint: [u8; 32],
        accept_existing: bool,
        allow_carry: bool,
    ) -> (Self, Option<WarmMapCarryHints>) {
        let path = warm_map_identity_path(dir, &fingerprint);
        let mut shards: [RwLock<HashMap<[u8; 16], [u8; 16]>>; INDEX_SHARDS] =
            std::array::from_fn(|_| RwLock::new(HashMap::new()));
        let mut dirty = false;
        let mut loaded = 0usize;
        let mut matched_current = false;
        if accept_existing {
            if let Some(n) = read_warm_map_into(&path, &fingerprint, &mut shards) {
                touch_warm_map_modified(dir, &path);
                loaded = n;
                matched_current = n > 0;
            } else {
                let legacy = dir.join(WARM_MAP_FILE);
                if let Some(n) = read_warm_map_into(&legacy, &fingerprint, &mut shards) {
                    loaded = n;
                    dirty = n > 0;
                    matched_current = n > 0;
                }
            }
        }
        let carry = if accept_existing && allow_carry && !matched_current {
            find_newest_previous_warm_map_hints(dir, &path)
        } else {
            None
        };
        if loaded > 0 {
            tracing::debug!(
                entries = loaded,
                path = %path.display(),
                from_legacy = dirty,
                "pipeline blobs: loaded warm-skip manifest"
            );
        } else if let Some(ref hints) = carry {
            tracing::debug!(
                carried = hints.keys.len(),
                source = %hints.source.display(),
                target = %path.display(),
                "pipeline blobs: loaded previous warm-skip manifest as carry-over hints"
            );
        }
        (
            Self {
                path,
                fingerprint,
                shards,
                loaded_entries: loaded,
                dirty: AtomicBool::new(dirty),
                save_lock: Mutex::new(()),
            },
            carry,
        )
    }

    fn lookup(&self, pk: &[u8; 16]) -> Option<[u8; 16]> {
        self.shards[index_shard(pk)]
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(pk)
            .copied()
    }

    fn note(&self, pk: [u8; 16], bk: [u8; 16]) {
        let shard = &self.shards[index_shard(&pk)];
        if shard.read().unwrap_or_else(|e| e.into_inner()).get(&pk) == Some(&bk) {
            return;
        }
        let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
        if map.insert(pk, bk) != Some(bk) {
            self.dirty.store(true, Release);
        }
    }

    fn forget(&self, pk: &[u8; 16]) {
        let shard = &self.shards[index_shard(pk)];
        if !shard.read().unwrap_or_else(|e| e.into_inner()).contains_key(pk) {
            return;
        }
        let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
        if map.remove(pk).is_some() {
            self.dirty.store(true, Release);
        }
    }

    fn is_dirty(&self) -> bool {
        self.dirty.load(Acquire)
    }

    fn save(&self) -> std::io::Result<usize> {
        if !self.dirty.load(Acquire) {
            return Ok(0);
        }
        let _guard = self.save_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.dirty.swap(false, AcqRel) {
            return Ok(0);
        }
        let mut pairs: Vec<([u8; 16], [u8; 16])> = Vec::new();
        for shard in &self.shards {
            let map = shard.read().unwrap_or_else(|e| e.into_inner());
            pairs.reserve(map.len());
            for (&pk, &bk) in map.iter() {
                pairs.push((pk, bk));
            }
        }
        if STABLE_PRELOAD_ORDER.load(Relaxed) {
            pairs.sort_unstable();
        }
        let mut buf = Vec::with_capacity(WARM_MAP_HEADER + pairs.len() * WARM_MAP_REC_SIZE);
        buf.extend_from_slice(WARM_MAP_TAG);
        buf.extend_from_slice(&self.fingerprint);
        for (pk, bk) in &pairs {
            buf.extend_from_slice(pk);
            buf.extend_from_slice(bk);
        }
        if let Some(parent) = self.path.parent()
            && !crate::cache_space::allow_write(parent, buf.len() as u64)
        {
            self.dirty.store(true, Release);
            return Ok(0);
        }
        if let Err(e) = write_atomic(&self.path, &buf) {
            self.dirty.store(true, Release);
            return Err(e);
        }
        if let Some(parent) = self.path.parent()
            && self
                .path
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(is_identity_warm_map_name)
        {
            prune_identity_warm_maps(parent, &self.path, MAX_WARM_MAPS);
        }
        Ok(pairs.len())
    }
}

fn warm_manifest_switch(xiaohu: Option<&std::ffi::OsStr>, victory: Option<&std::ffi::OsStr>) -> bool {
    const OFF: &[&str] = &["0", "off", "false", "no"];
    let (name, value) = match (xiaohu, victory) {
        (Some(v), _) => ("XIAOHU_WARM_MANIFEST", Some(v)),
        (None, Some(v)) => ("VICTORY_WARM_MANIFEST", Some(v)),
        (None, None) => return true,
    };
    xiaohu_core::switch::word_in(name, value, OFF).is_none()
}

/// Whether the warm-skip manifest (`warm-map.bin`) is active: on by default,
/// turned off by `XIAOHU_WARM_MANIFEST=0|off|false|no` (or `VICTORY_WARM_MANIFEST`).
pub(crate) fn warm_manifest_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = warm_manifest_switch(
            std::env::var_os("XIAOHU_WARM_MANIFEST").as_deref(),
            std::env::var_os("VICTORY_WARM_MANIFEST").as_deref(),
        );
        if !on {
            tracing::info!("pipeline blobs: warm-skip manifest off (XIAOHU_WARM_MANIFEST)");
        }
        on
    })
}

/// The loaded module `name`: the bytes of its file, or that it is not loaded.
fn module_identity(name: &str) -> Vec<u8> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    const ROOM: usize = 32_768;
    let mut out = name.as_bytes().to_vec();
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a terminated name; no reference is taken.
    let handle = unsafe { GetModuleHandleW(wide.as_ptr()) };
    if handle.is_null() {
        out.extend_from_slice(b": not loaded");
        return out;
    }
    let mut path = vec![0u16; ROOM];
    // SAFETY: a module's handle and a buffer of the length given.
    let length = unsafe { GetModuleFileNameW(handle, path.as_mut_ptr(), ROOM as u32) } as usize;
    // The whole buffer: a path cut short.
    let Some(path) = path.get(..length).filter(|p| !p.is_empty() && p.len() < ROOM) else {
        out.extend_from_slice(b": no path");
        return out;
    };
    out.extend_from_slice(&module_file_identity(&PathBuf::from(OsString::from_wide(path))));
    out
}

/// The module's file by its bytes alone: every release brings its own copy of
/// `D3D12Core.dll` in a folder of its own, and the same bytes in another folder
/// make the same pipelines. Only a file that cannot be read goes by its path.
fn module_file_identity(path: &Path) -> Vec<u8> {
    let mut out = b": ".to_vec();
    match module_bytes(path) {
        Ok(identity) => {
            out.push(1);
            out.extend_from_slice(&identity);
        }
        Err(e) => {
            out.extend_from_slice(path.as_os_str().as_encoded_bytes());
            out.push(0);
            out.extend_from_slice(format!(" unreadable {:?}", e.kind()).as_bytes());
        }
    }
    out
}

/// The bytes of the file at `path`, hashed: a replaced module changes this
/// even when its size and modification time are put back.
fn module_bytes(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = blake3::Hasher::new();
    hash.update_reader(&mut file)?;
    Ok(*hash.finalize().as_bytes())
}

fn mix_module_identities(h: &mut blake3::Hasher, modules: &[&[u8]]) {
    for m in modules {
        h.update(&(m.len() as u64).to_le_bytes());
        h.update(m);
    }
}

/// The `xiaohu-gpu` source files that determine pipeline descriptions, root
/// signatures, descriptor/sampler heap limits, shader replacement/caching, and
/// blob names. Verified in `tests/pipeline_sources.rs` against `pipeline/` and
/// `descriptor/` files and transitive `crate::` imports.
pub(crate) const PIPELINE_SOURCES: &[(&str, &str)] = &[
    ("bvh.rs", include_str!("../bvh.rs")),
    ("byteviews.rs", include_str!("../byteviews.rs")),
    ("descriptor.rs", include_str!("../descriptor.rs")),
    ("descriptor/host.rs", include_str!("../descriptor/host.rs")),
    ("descriptor/host/poolslots.rs", include_str!("../descriptor/host/poolslots.rs")),
    ("descriptor/host/stripes.rs", include_str!("../descriptor/host/stripes.rs")),
    ("descriptor/stage.rs", include_str!("../descriptor/stage.rs")),
    ("draw.rs", include_str!("../draw.rs")),
    ("draw/camera_cb.rs", include_str!("../draw/camera_cb.rs")),
    ("draw/camera_override.rs", include_str!("../draw/camera_override.rs")),
    ("draw/recheck.rs", include_str!("../draw/recheck.rs")),
    ("formatviews.rs", include_str!("../formatviews.rs")),
    ("halves.rs", include_str!("../halves.rs")),
    ("hwrt_policy.rs", include_str!("../hwrt_policy.rs")),
    ("indirect.rs", include_str!("../indirect.rs")),
    ("nullviews.rs", include_str!("../nullviews.rs")),
    ("pipeline.rs", include_str!("../pipeline.rs")),
    ("pipeline/archive.rs", include_str!("archive.rs")),
    ("pipeline/blobs.rs", include_str!("blobs.rs")),
    ("pipeline/catalog.rs", include_str!("catalog.rs")),
    ("pipeline/crash_journal.rs", include_str!("crash_journal.rs")),
    ("pipeline/created.rs", include_str!("created.rs")),
    ("pipeline/drive.rs", include_str!("drive.rs")),
    ("pipeline/first_start.rs", include_str!("first_start.rs")),
    ("pipeline/first_use.rs", include_str!("first_use.rs")),
    ("pipeline/hitch_detail.rs", include_str!("hitch_detail.rs")),
    ("pipeline/host.rs", include_str!("host.rs")),
    ("pipeline/known.rs", include_str!("known.rs")),
    ("pipeline/lock_closure.rs", include_str!("lock_closure.rs")),
    ("pipeline/make.rs", include_str!("make.rs")),
    ("pipeline/permits.rs", include_str!("permits.rs")),
    ("pipeline/preload_process.rs", include_str!("preload_process.rs")),
    ("pipeline/prepare_watch.rs", include_str!("prepare_watch.rs")),
    ("pipeline/pso_first.rs", include_str!("pso_first.rs")),
    ("pipeline/refused.rs", include_str!("refused.rs")),
    ("pipeline/samplers.rs", include_str!("samplers.rs")),
    ("pipeline/spec.rs", include_str!("spec.rs")),
    ("primitive.rs", include_str!("../primitive.rs")),
    ("resource.rs", include_str!("../resource.rs")),
    ("resource/idle.rs", include_str!("../resource/idle.rs")),
    ("root.rs", include_str!("../root.rs")),
    ("rootsize.rs", include_str!("../rootsize.rs")),
    ("rt.rs", include_str!("../rt.rs")),
    ("rt/beside.rs", include_str!("../rt/beside.rs")),
    ("rt/kept_tops.rs", include_str!("../rt/kept_tops.rs")),
    ("sampler.rs", include_str!("../sampler.rs")),
    ("shader_cache.rs", include_str!("../shader_cache.rs")),
    ("shader_cache/digest_manifest.rs", include_str!("../shader_cache/digest_manifest.rs")),
    ("shader_cache/reuse.rs", include_str!("../shader_cache/reuse.rs")),
    ("shader_replace.rs", include_str!("../shader_replace.rs")),
    ("signature.rs", include_str!("../signature.rs")),
];

const CARGO_LOCK: &[u8] = include_bytes!("../../../../Cargo.lock");
const RUSTC_VERSION: &str = env!("XIAOHU_RUSTC_VERSION");
const BUILD_CONFIG: &str = env!("XIAOHU_BUILD_CONFIG");
const SCOPED_BUILD_CONFIG: &str = env!("XIAOHU_SCOPED_BUILD_CONFIG");

/// Explicit format version tag for [`name_prefix`] / [`finish_name_key`] so
/// I/O-only edits to `pipeline/blobs.rs` never invalidate the scoped warm
/// manifest (`XIAOHU_CACHE_KEY_SCOPED=1`). Bump whenever blob key framing changes.
const BLOB_KEY_FORMAT_TAG: &[u8] = b"xiaohu-blob-key-v1";
const SCOPED_WARM_SOURCES_DOMAIN: &[u8] = b"xiaohu-warm-sources-scoped-v1";

/// Minimal `xiaohu-gpu` source subset that can change `(pending_key -> blob_key)`
/// (PSO descriptors, root signature layout, stage translation hookup, replacement
/// binding rewrites, or `pending_key` framing) for `XIAOHU_CACHE_KEY_SCOPED=1`.
/// Runtime/scheduling/VRAM/draw/hitch modules are omitted; format and RT root-UAV
/// tables from `resource.rs` and `rt.rs` are hashed by evaluated value instead.
const SCOPED_PIPELINE_SOURCES: &[(&str, &str)] = &[
    ("pipeline.rs", include_str!("../pipeline.rs")),
    ("pipeline/created.rs", include_str!("created.rs")),
    ("pipeline/host.rs", include_str!("host.rs")),
    ("pipeline/known.rs", include_str!("known.rs")),
    ("pipeline/samplers.rs", include_str!("samplers.rs")),
    ("sampler.rs", include_str!("../sampler.rs")),
    // Which translation a stage takes (`host_shader*`: lifted/unlifted, lean,
    // console layout, quad mask) and the closure each runs: DXIL selection
    // that no settings value captures.
    ("shader_cache.rs", include_str!("../shader_cache.rs")),
    ("shader_replace.rs", include_str!("../shader_replace.rs")),
];

/// Every `PIPELINE_SOURCES` entry left out of [`SCOPED_PIPELINE_SOURCES`], and
/// why it cannot change a title pipeline's `pending_key -> blob_key` (its
/// stages' DXIL, its root signature or its state text). A new pipeline source
/// fails `scoped_pipeline_sources_classify_every_pipeline_source` until it is
/// put in one list or the other.
#[cfg(test)]
const SCOPED_EXCLUDED: &[(&str, &str)] = &[
    ("bvh.rs", "acceleration-structure builds at run time"),
    ("byteviews.rs", "views made at bind time"),
    ("descriptor.rs", "descriptor heaps at run time; the view heap limit is keyed by value (settings_digest)"),
    ("descriptor/host.rs", "heap regions at run time; `probe_view_limit` is keyed by value (settings_digest)"),
    ("descriptor/host/poolslots.rs", "which slots show a pool, kept at run time"),
    ("descriptor/host/stripes.rs", "heap striping at run time"),
    ("descriptor/stage.rs", "stage tables filled at bind time"),
    ("draw.rs", "draw recording; quad/rect variants are chosen by keyed state"),
    ("draw/camera_cb.rs", "constant-buffer reads at run time"),
    ("draw/camera_override.rs", "constant-buffer writes at run time"),
    ("draw/recheck.rs", "compares answers of the bind path at run time, no pipeline state"),
    ("formatviews.rs", "views made at bind time"),
    ("halves.rs", "16-bit twin views made at bind time"),
    ("hwrt_policy.rs", "its decision is keyed by value (`hw_rt` in settings_digest, replacement digest)"),
    ("indirect.rs", "indirect execution at run time"),
    ("nullviews.rs", "null views at run time; the null slot is keyed by value (settings_digest)"),
    ("pipeline/archive.rs", "archive recipe loader for opt-in precompilation; pending and blob keys come from actual shaders and state"),
    ("pipeline/blobs.rs", "blob I/O; key framing is pinned by BLOB_KEY_FORMAT_TAG and `blob_key_framing_is_pinned`"),
    ("pipeline/catalog.rs", "record storage; pending keys are recomputed from the described state"),
    ("pipeline/crash_journal.rs", "names what the driver compiles in a file of its own; a pipeline it leaves out gets no blob, never another one"),
    ("pipeline/drive.rs", "scheduling"),
    ("pipeline/first_start.rs", "scheduling"),
    ("pipeline/first_use.rs", "scheduling"),
    ("pipeline/hitch_detail.rs", "diagnostics"),
    ("pipeline/lock_closure.rs", "key machinery itself (its output is hashed)"),
    ("pipeline/make.rs", "scheduling; a change to `key_of_described` changes every pending key (a miss, never a stale hit)"),
    ("pipeline/permits.rs", "scheduling"),
    ("pipeline/preload_process.rs", "scheduling"),
    ("pipeline/prepare_watch.rs", "scheduling"),
    ("pipeline/pso_first.rs", "scheduling"),
    ("pipeline/refused.rs", "scheduling: when one refused for want of memory is made again"),
    ("pipeline/spec.rs", "compute specialization made after the PSO, never recorded in the warm map"),
    ("primitive.rs", "rectangle/quad index expansion at draw time"),
    ("resource.rs", "format tables are hashed by value (hash_evaluated_descriptor_tables)"),
    ("resource/idle.rs", "residency priority of idle textures at run time"),
    ("root.rs", "the title's own root signatures, not host pipelines'"),
    ("rootsize.rs", "root view sizes at bind time"),
    ("rt.rs", "root-UAV slot tables are hashed by value (hash_evaluated_descriptor_tables)"),
    ("rt/beside.rs", "on which queue structures are built (XIAOHU_LANES), no pipeline state"),
    ("rt/kept_tops.rs", "which top levels are built again at run time, no pipeline state"),
    ("shader_cache/digest_manifest.rs", "serves only translations whose output digest it verifies"),
    ("shader_cache/reuse.rs", "promotes translations into the shader cache; their bytes are what the translator makes"),
    ("signature.rs", "command signatures, not pipelines"),
];

fn hash_evaluated_descriptor_tables(h: &mut blake3::Hasher) {
    // Format mappings consumed by `GraphicsState` (`pipeline/host.rs`):
    // hashes exact semantics without pulling in unrelated `resource.rs` edits.
    h.update(b"fmt-table-v1");
    for raw in 0u32..256 {
        let pc = crate::resource::pc_format(raw);
        let rt = crate::resource::target_format(pc);
        let ds = crate::resource::depth_format(pc);
        h.update(&pc.to_le_bytes());
        h.update(&rt.to_le_bytes());
        h.update(&ds.to_le_bytes());
    }
    // RT root-UAV slot classification consumed by `tabled()` (`pipeline/host.rs`):
    // hashes exact semantics without pulling in unrelated `rt.rs` edits.
    h.update(b"rt-uav-slots-v1");
    h.update(&[crate::rt::SLOT_INSTANCES, crate::rt::SLOT_POOL]);
    let mut mask = [0u8; 32];
    for slot in 0u8..=255 {
        if crate::rt::is_positions_slot(slot) {
            mask[(slot / 8) as usize] |= 1u8 << (slot % 8);
        }
    }
    h.update(&mask);
}

fn compute_scoped_warm_sources_digest(
    shader_sources: &[&str],
    scoped_pipeline_sources: &[(&str, &str)],
    lock_closure_digest: &[u8; 32],
    rustc_version: &str,
    scoped_build_config: &str,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(SCOPED_WARM_SOURCES_DOMAIN);
    h.update(&(BLOB_KEY_FORMAT_TAG.len() as u64).to_le_bytes());
    h.update(BLOB_KEY_FORMAT_TAG);
    h.update(&(shader_sources.len() as u64).to_le_bytes());
    for source in shader_sources {
        h.update(&(source.len() as u64).to_le_bytes());
        h.update(source.as_bytes());
    }
    h.update(&(scoped_pipeline_sources.len() as u64).to_le_bytes());
    for &(path, source) in scoped_pipeline_sources {
        h.update(&(path.len() as u64).to_le_bytes());
        h.update(path.as_bytes());
        h.update(&(source.len() as u64).to_le_bytes());
        h.update(source.as_bytes());
    }
    h.update(lock_closure_digest);
    hash_evaluated_descriptor_tables(&mut h);
    h.update(&(rustc_version.len() as u64).to_le_bytes());
    h.update(rustc_version.as_bytes());
    h.update(&(scoped_build_config.len() as u64).to_le_bytes());
    h.update(scoped_build_config.as_bytes());
    *h.finalize().as_bytes()
}

fn warm_sources_digest() -> &'static [u8; 32] {
    static DIGEST: OnceLock<[u8; 32]> = OnceLock::new();
    DIGEST.get_or_init(|| {
        if crate::perf_flags::cache_key_scoped() {
            let lock = super::lock_closure::xiaohu_shader_lock_closure();
            let digest = compute_scoped_warm_sources_digest(
                xiaohu_shader::manifest_sources(),
                SCOPED_PIPELINE_SOURCES,
                &lock.digest,
                RUSTC_VERSION,
                SCOPED_BUILD_CONFIG,
            );
            tracing::info!(
                lock_crates = lock.closure_packages,
                total_lock_crates = lock.total_packages,
                scoped_pipeline_sources = SCOPED_PIPELINE_SOURCES.len(),
                legacy_pipeline_sources = PIPELINE_SOURCES.len(),
                fallback_raw_lock = lock.fell_back_to_raw,
                digest_prefix = %format_hex16(&digest[..16].try_into().unwrap_or([0u8; 16])),
                "pipeline blobs (XIAOHU_CACHE_KEY_SCOPED): scoped warm manifest key active"
            );
            return digest;
        }
        let mut h = blake3::Hasher::new();
        let shader_sources = xiaohu_shader::manifest_sources();
        h.update(&(shader_sources.len() as u64).to_le_bytes());
        for source in shader_sources {
            h.update(&(source.len() as u64).to_le_bytes());
            h.update(source.as_bytes());
        }
        h.update(&(PIPELINE_SOURCES.len() as u64).to_le_bytes());
        for &(path, source) in PIPELINE_SOURCES {
            h.update(&(path.len() as u64).to_le_bytes());
            h.update(path.as_bytes());
            h.update(&(source.len() as u64).to_le_bytes());
            h.update(source.as_bytes());
        }
        h.update(&(CARGO_LOCK.len() as u64).to_le_bytes());
        h.update(CARGO_LOCK);
        h.update(&(RUSTC_VERSION.len() as u64).to_le_bytes());
        h.update(RUSTC_VERSION.as_bytes());
        h.update(&(BUILD_CONFIG.len() as u64).to_le_bytes());
        h.update(BUILD_CONFIG.as_bytes());
        *h.finalize().as_bytes()
    })
}

/// Non-`xiaohu_shader::SWITCHES` environment variables that feed
/// [`warm_map_fingerprint`] through `shader_cache::settings_digest`,
/// `shader_replace`, `samplers`, or `sampler`.
const WARM_MANIFEST_ENV_VARS: &[&str] = &[
    "VICTORY_HW_RT",
    "VICTORY_HW_RT_LIFT",
    "VICTORY_HWRT_MIN_T",
    "VICTORY_BVH_MISS",
    "XIAOHU_SHADER_REPLACE",
    "VICTORY_SHADER_REPLACE",
    "XIAOHU_SHADER_REPLACE_MATCH",
    "VICTORY_SHADER_REPLACE_MATCH",
    "XIAOHU_REPLACE_CANDIDATES",
    "VICTORY_REPLACE_CANDIDATES",
    "XIAOHU_RT_COUNTERS",
    "VICTORY_RT_COUNTERS",
    "XIAOHU_LOCAL_SHADOW_AVG",
    "VICTORY_LOCAL_SHADOW_AVG",
    "XIAOHU_REPLACE_LOOP_BOUNDS",
    "VICTORY_REPLACE_LOOP_BOUNDS",
    "XIAOHU_LIST_WORDS",
    "VICTORY_LIST_WORDS",
    "XIAOHU_FOLIAGE_SHORT_WIND",
    "VICTORY_FOLIAGE_SHORT_WIND",
    "XIAOHU_REPLACE_SHORT_CHAIN",
    "VICTORY_REPLACE_SHORT_CHAIN",
    "XIAOHU_GROUP_VOTE",
    "VICTORY_GROUP_VOTE",
    "XIAOHU_REPLACE_PAIR_HALVES",
    "VICTORY_REPLACE_PAIR_HALVES",
    "XIAOHU_REPLACE_ROAD_GRAD",
    "VICTORY_REPLACE_ROAD_GRAD",
    "XIAOHU_NVIDIA_SHADOW_REPLACE",
    "VICTORY_NVIDIA_SHADOW_REPLACE",
    "XIAOHU_FORCE_191ECAED",
    "VICTORY_FORCE_191ECAED",
    "XIAOHU_STATIC_SAMPLERS_27",
    "VICTORY_STATIC_SAMPLERS_27",
    "XIAOHU_SAMPLER_SEC_BIAS",
    "VICTORY_SAMPLER_SEC_BIAS",
    "XIAOHU_ANISO_16",
    "VICTORY_ANISO_16",
    "XIAOHU_D16_S8_DEPTH_BIAS",
    "VICTORY_D16_S8_DEPTH_BIAS",
    "XIAOHU_INTEL_DEPTH16_AS_32",
    "VICTORY_INTEL_DEPTH16_AS_32",
    "XIAOHU_REPLACE_NVIDIA_ONLY_ANY",
    "VICTORY_REPLACE_NVIDIA_ONLY_ANY",
    "XIAOHU_REPLACE_AMD_SET",
    "VICTORY_REPLACE_AMD_SET",
    "XIAOHU_INTEL_RAY_BINS",
    "VICTORY_INTEL_RAY_BINS",
    "XIAOHU_AMD_WHOLE_TILES",
    "VICTORY_AMD_WHOLE_TILES",
    "XIAOHU_DEPTH_ONLY_PIXELS",
    "VICTORY_DEPTH_ONLY_PIXELS",
    "XIAOHU_ROOT_CONSTANTS_FIRST",
    "VICTORY_ROOT_CONSTANTS_FIRST",
    "XIAOHU_ROOT_DENY_UNUSED",
    "VICTORY_ROOT_DENY_UNUSED",
    "XIAOHU_MESH_CONSERVATIVE",
    "VICTORY_MESH_CONSERVATIVE",
    "XIAOHU_INTEL_SHARED_ROOTS",
    "VICTORY_INTEL_SHARED_ROOTS",
    "XIAOHU_STATIC_SCRATCH_SRV",
    "VICTORY_STATIC_SCRATCH_SRV",
];

/// AMD root-signature layout switches (`pipeline/host.rs`: `constants_first`,
/// `deny_unused_stages`), `XIAOHU_MESH_CONSERVATIVE` and
/// `XIAOHU_INTEL_SHARED_ROOTS`: they change a pipeline's description or root
/// signature, so its blob key, with no settings value capturing them. Hashed by
/// raw value only when set, so fingerprints without them stay as they were.
const ROOT_LAYOUT_ENV_VARS: &[&str] = &[
    "XIAOHU_ROOT_CONSTANTS_FIRST",
    "VICTORY_ROOT_CONSTANTS_FIRST",
    "XIAOHU_ROOT_DENY_UNUSED",
    "VICTORY_ROOT_DENY_UNUSED",
    "XIAOHU_MESH_CONSERVATIVE",
    "VICTORY_MESH_CONSERVATIVE",
    "XIAOHU_INTEL_SHARED_ROOTS",
    "VICTORY_INTEL_SHARED_ROOTS",
];

/// Whether the environment variable `name` may change [`warm_map_fingerprint`]
/// (a title pipeline's description or a shader translation).
pub(super) fn affects_warm_manifest(name: &str) -> bool {
    let key = name.to_ascii_uppercase();
    xiaohu_shader::SWITCHES.contains(&key.as_str())
        || WARM_MANIFEST_ENV_VARS.contains(&key.as_str())
}

/// `XIAOHU_STATIC_SCRATCH_SRV` is in every root signature with a scratch table, so in the names
/// of its pipelines. Mixed in only where it is on: the fingerprint without it stays as it was.
fn mix_static_scratch(h: &mut blake3::Hasher, on: bool) {
    if on {
        h.update(b"static_scratch_srv=1");
    }
}

// Title keys can remain D16 while the host blob changes to D32.
fn mix_depth_promotion(h: &mut blake3::Hasher, promoted: bool) {
    if promoted {
        h.update(b"depth16_as_32=1");
    }
}

pub(super) fn warm_map_fingerprint() -> [u8; 32] {
    // Initialize the host device first so vendor/capability flags and
    // evaluated descriptor tables (`depth16_as_32`, `target_format`,
    // `shader_cache::build_digest`) never latch pre-device defaults.
    let host = crate::host::host();
    let mut h = blake3::Hasher::new();
    h.update(WARM_MAP_TAG);
    h.update(warm_sources_digest());
    h.update(crate::shader_cache::build_digest());
    h.update(&crate::shader_cache::settings_digest());
    if xiaohu_shader::emit::user_data_layout().0 || xiaohu_shader::emit::shift_words_asked() {
        for hash in super::visibility_program_hashes() {
            h.update(b"console-cull=");
            h.update(&hash.to_le_bytes());
        }
    }
    if super::heavy_list_words() {
        h.update(&super::heavy_key());
        if xiaohu_shader::emit::with_list_words(xiaohu_shader::emit::user_table_hot) {
            h.update(b"heavy-user-table-hot=1");
        }
    }
    h.update(&crate::shader_replace::digest());
    h.update(&crate::shader_replace::identity());
    let stamp = host.map_or([0u8; 32], crate::host::Host::driver_stamp);
    h.update(&stamp);
    super::samplers::mix_fingerprint(&mut h);
    if crate::sampler::aniso_16() {
        h.update(b"aniso_16=1");
    }
    if super::host::GraphicsState::d16_s8_depth_bias_enabled() {
        h.update(b"d16_s8_depth_bias=1");
    }
    if crate::depth_pixel::on() {
        h.update(b"depth_only_pixels=1");
    }
    mix_depth_promotion(&mut h, crate::resource::depth16_as_32());
    mix_static_scratch(&mut h, super::host::static_scratch_srv());
    h.update(&xiaohu_shader::emit::wave_lane_count_min().to_le_bytes());
    let pix = crate::pix::capturing()
        || WINDOWS_IDENTITY
            .get()
            .and_then(|id| *id)
            .is_some_and(|id| id.pix);
    h.update(&[
        u8::from(xiaohu_shader::emit::host_is_amd()),
        u8::from(xiaohu_shader::emit::host_is_intel()),
        u8::from(xiaohu_shader::emit::host_on_wine()),
        u8::from(xiaohu_shader::emit::sites::counted()),
        u8::from(host.is_some_and(crate::host::Host::mesh_shaders)),
        u8::from(host.is_some_and(crate::host::Host::depth_bounds)),
        u8::from(host.is_some_and(crate::host::Host::is_amd)),
        u8::from(pix),
    ]);
    if let Some(vkd3d) = vkd3d_host() {
        h.update(vkd3d.as_bytes());
    }
    let d3d12 = module_identity("d3d12.dll");
    let d3d12core = module_identity("D3D12Core.dll");
    mix_module_identities(&mut h, &[&d3d12, &d3d12core]);
    for &name in ROOT_LAYOUT_ENV_VARS {
        if let Some(value) = std::env::var_os(name) {
            h.update(b"root-layout-switch");
            h.update(&(name.len() as u64).to_le_bytes());
            h.update(name.as_bytes());
            let value = value.as_encoded_bytes();
            h.update(&(value.len() as u64).to_le_bytes());
            h.update(value);
        }
    }
    *h.finalize().as_bytes()
}

static WARM_MAP: OnceLock<Option<WarmMap>> = OnceLock::new();
static WARM_MAP_CARRY: OnceLock<Option<WarmMapCarryHints>> = OnceLock::new();

/// Whether the names of the version before are looked up again during the load:
/// only while a list keeps the shaders over the update. Without one (Intel
/// cards, a refused list) every name costs a new translation on the loading
/// screen, up to thousands more than the start makes otherwise, to spare
/// first draws later.
fn carry_wanted(asked: bool, list_in_use: impl FnOnce() -> bool) -> bool {
    asked && list_in_use()
}

fn warm_map() -> Option<&'static WarmMap> {
    if !warm_manifest_on() {
        return None;
    }
    WARM_MAP
        .get_or_init(|| {
            let dir = DIR.get()?;
            let fp = warm_map_fingerprint();
            let (wm, carry) = WarmMap::load_for_dir_with_carry(
                dir,
                fp,
                !driver_changed(),
                // (after the fingerprint, which makes the device: the list is chosen by the card)
                carry_wanted(
                    crate::perf_flags::warm_map_carry(),
                    crate::shader_cache::digest_manifest::in_use,
                ),
            );
            let loaded = wm.loaded_entries;
            let _ = WARM_MAP_CARRY.set(carry);
            if loaded > 0 && crate::perf_flags::warm_workers_scale() {
                super::make::on_warm_manifest_loaded(loaded);
            }
            Some(wm)
        })
        .as_ref()
}

/// Returns carry-over `pending_key` hints from the newest valid previous warm
/// map when `XIAOHU_WARM_MAP_CARRY=1`, the current build's warm map was
/// missing, and the GPU driver has not changed.
pub(super) fn warm_map_carry_hints() -> Option<&'static WarmMapCarryHints> {
    if !crate::perf_flags::warm_map_carry()
        || !blobs_on()
        || !warm_manifest_on()
        || driver_changed()
    {
        return None;
    }
    let _ = entries()?;
    let _ = warm_map()?;
    WARM_MAP_CARRY.get().and_then(Option::as_ref)
}

fn warm_map_dirty() -> bool {
    WARM_MAP
        .get()
        .and_then(Option::as_ref)
        .is_some_and(WarmMap::is_dirty)
}

/// Returns `true` if `pending_key` has a recorded blob key in the active
/// warm-skip manifest, the GPU driver has not changed, and that blob is
/// currently present in the queue or on disk.
#[allow(dead_code)]
pub(crate) fn warm_map_hit(pending_key: &str) -> bool {
    if !blobs_on() || !warm_manifest_on() || driver_changed() {
        return false;
    }
    if entries().is_none() {
        return false;
    }
    let Some(pk) = parse_hex16(pending_key) else {
        return false;
    };
    let Some(wm) = warm_map() else {
        return false;
    };
    let Some(blob_key) = wm.lookup(&pk) else {
        return false;
    };
    on_disk_key(&blob_key)
}

/// Records `pending_key -> blob_name` in the warm-skip manifest so subsequent
/// warm starts and preloads can skip shader loading and DXIL hashing.
#[allow(dead_code)]
pub(crate) fn note_warm_map(pending_key: &str, blob_name: &str) {
    if !warm_manifest_on() {
        return;
    }
    let (Some(pk), Some(bk), Some(wm)) = (parse_hex16(pending_key), parse_hex16(blob_name), warm_map()) else {
        return;
    };
    wm.note(pk, bk);
}

/// Like [`note_warm_map`], taking the compact 16-byte `blob_key` directly to
/// avoid hex formatting and re-parsing on the preload/compile hot path.
pub(crate) fn note_warm_map_key(pending_key: &str, blob_key: [u8; 16]) {
    if !warm_manifest_on() {
        return;
    }
    let (Some(pk), Some(wm)) = (parse_hex16(pending_key), warm_map()) else {
        return;
    };
    wm.note(pk, blob_key);
}

/// Whether `key` is already queued or persisted on disk (for offline preload
/// pre-skip without re-entering D3D12 creation).
pub(crate) fn on_disk_key_now(key: &[u8; 16]) -> bool {
    on_disk_key(key)
}

/// Records `count` duplicate or pre-skipped pipelines as passed over.
pub(crate) fn record_passed_over(count: u64) {
    if count > 0 {
        PASSED_OVER.fetch_add(count, Relaxed);
    }
}

/// Drops `pending_key` from the warm-skip manifest (for pipelines whose static
/// sampler place is this run's own, so a later run will never skip them).
pub(crate) fn forget_warm_map(pending_key: &str) {
    let (Some(pk), Some(wm)) = (parse_hex16(pending_key), warm_map()) else {
        return;
    };
    wm.forget(&pk);
}

/// Atomically persists the warm-skip manifest if any new mappings were recorded.
pub(crate) fn save_warm_map() {
    let Some(Some(wm)) = WARM_MAP.get() else {
        return;
    };
    match wm.save() {
        Ok(n) if n > 0 => {
            tracing::debug!(entries = n, path = %wm.path.display(), "pipeline blobs: saved warm-skip manifest");
        }
        Err(e) => {
            tracing::warn!(error = %e, path = %wm.path.display(), "pipeline blobs: failed to save warm-skip manifest");
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Active creation tracking (lock-free per-thread slots)
// ---------------------------------------------------------------------------

/// Host pipelines made, and created from their blobs, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);
/// Number of pipeline blobs found on disk when the cache index opened (`u64::MAX` = not indexed yet).
pub(crate) static INDEXED_AT_START: AtomicU64 = AtomicU64::new(u64::MAX);

const CALL_IDLE: u8 = 0;
const CALL_LOAD: u8 = 1;
const CALL_MAKE: u8 = 2;

/// Lock-free per-thread active creation slot, scanned only in [`removal_note`]
/// when the host GPU device is removed.
struct CallSlot {
    thread: AtomicU32,
    state: AtomicU8,
    since_us: AtomicU64,
    key_lo: AtomicU64,
    key_hi: AtomicU64,
}

impl CallSlot {
    fn new(thread: u32) -> Self {
        Self {
            thread: AtomicU32::new(thread),
            state: AtomicU8::new(CALL_IDLE),
            since_us: AtomicU64::new(0),
            key_lo: AtomicU64::new(0),
            key_hi: AtomicU64::new(0),
        }
    }
}

/// Registered once per thread; never locked by [`call`] or [`Call::drop`].
static CALL_SLOTS: Mutex<Vec<Arc<CallSlot>>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for trail / Tracy text.
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };

    /// This thread's active-creation slot registered once in [`CALL_SLOTS`].
    static MY_CALL_SLOT: Arc<CallSlot> = {
        let slot = Arc::new(CallSlot::new(crate::host::thread_id()));
        CALL_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::clone(&slot));
        slot
    };
}

/// Names the pipeline this thread makes next: its shaders.
pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

/// The pipeline this thread is making ([`label`]).
fn label_now() -> String {
    LABEL.with(|l| l.borrow().clone())
}

/// Marks this thread's active PSO creation in [`MY_CALL_SLOT`] with zero mutex
/// locks and zero heap allocations until dropped.
struct Call(#[allow(dead_code)] xiaohu_tracy::Zone);

fn call(what: u8, key: &[u8; 16]) -> Call {
    let since = crate::host::now_us();
    let lo = u64::from_le_bytes(key[..8].try_into().unwrap());
    let hi = u64::from_le_bytes(key[8..16].try_into().unwrap());
    let zone = xiaohu_tracy::Zone::at(match what {
        CALL_LOAD => xiaohu_tracy::location!("pipeline: load"),
        _ => xiaohu_tracy::location!("pipeline: create"),
    });
    if zone.on() {
        LABEL.with(|l| zone.text(format_args!("{}", l.borrow())));
    }
    MY_CALL_SLOT.with(|slot| {
        slot.since_us.store(since, Relaxed);
        slot.key_lo.store(lo, Relaxed);
        slot.key_hi.store(hi, Relaxed);
        slot.state.store(what, Release);
    });
    Call(zone)
}

impl Drop for Call {
    fn drop(&mut self) {
        let _ = MY_CALL_SLOT.try_with(|slot| {
            slot.state.store(CALL_IDLE, Release);
        });
    }
}

/// The thread `owner` is parked for good inside the driver's compiler
/// (`make::amd_guard`): none of its guards ever drops, so what they stand for ends
/// here. Whoever waits for its creation is refused ([`abandon_flights_of`]), and it is
/// not taken for one still running, by `pipeline::is_busy`, the progress line or a
/// crash record.
pub(super) fn thread_parked(owner: u32) {
    abandon_flights_of(owner);
    super::permits::thread_parked(owner);
    for slot in CALL_SLOTS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        if slot.thread.load(Relaxed) == owner {
            slot.state.store(CALL_IDLE, Release);
        }
    }
    xiaohu_core::pipeline_in_flight::IN_FLIGHT.clear_owner(owner);
    xiaohu_core::host_call::HOST_CALLS.clear_thread(owner);
}

/// For the report when the host device is removed: the pipeline creations
/// running at that moment.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipelines: ");
    let slots = CALL_SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let mut shown = 0usize;
    for slot in slots.iter() {
        let state = slot.state.load(Acquire);
        if state == CALL_IDLE {
            continue;
        }
        let what = if state == CALL_LOAD { "load" } else { "make" };
        let since = slot.since_us.load(Relaxed);
        let thread = slot.thread.load(Relaxed);
        let mut key = [0u8; 16];
        key[..8].copy_from_slice(&slot.key_lo.load(Relaxed).to_le_bytes());
        key[8..16].copy_from_slice(&slot.key_hi.load(Relaxed).to_le_bytes());
        let name = format_hex16(&key);
        let _ = write!(
            text,
            "{}{what} of {name} running for {:.1} ms on thread {thread}",
            if shown == 0 { "" } else { ", " },
            now.saturating_sub(since) as f64 / 1000.0
        );
        shown += 1;
    }
    if shown == 0 {
        text.push_str("no creation running");
    }
    text
}

// ---------------------------------------------------------------------------
// Blob naming, record framing, and hex helpers
// ---------------------------------------------------------------------------

/// Computes the reusable BLAKE3 prefix for `(kind, root, code...)` so state
/// permutations sharing identical shader stages and root signature only hash
/// their `state` description ([`finish_name_key`]).
pub(crate) fn name_prefix(kind: &str, root: &[u8], code: &[&[u8]]) -> blake3::Hasher {
    let mut h = blake3::Hasher::new();
    for part in [kind.as_bytes(), root].into_iter().chain(code.iter().copied()) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h
}

/// Completes a [`name_prefix`] with `state` to produce the exact 16-byte
/// compact blob key matching [`name`].
pub(crate) fn finish_name_key(mut prefix: blake3::Hasher, state: &str) -> [u8; 16] {
    let part = state.as_bytes();
    prefix.update(&(part.len() as u64).to_le_bytes());
    prefix.update(part);
    let mut out = [0u8; 16];
    out.copy_from_slice(&prefix.finalize().as_bytes()[..16]);
    out
}

/// A pipeline's name on disk: the hash of what its host
/// description holds.
#[allow(dead_code)]
pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    format_hex16(&finish_name_key(name_prefix(kind, root, code), state))
}

/// Compact 16-byte blob key for `(kind, root, code..., state)`.
pub(crate) fn name_key(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> [u8; 16] {
    finish_name_key(name_prefix(kind, root, code), state)
}

/// The legacy loose file path for the pipeline named `name` (32 hex digits).
fn path_of(dir: &Path, name: &str) -> PathBuf {
    let split = name.len().min(2);
    dir.join(&name[..split]).join(&name[split..])
}

/// An entry's header: [`TAG`], the blob's length (u64, little-endian) and
/// the first 16 bytes of its blake3 hash; the blob follows.
const TAG: &[u8; 8] = b"VICBLOB1";
const HEADER: usize = 8 + 8 + 16;

fn header(blob: &[u8]) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..8].copy_from_slice(TAG);
    header[8..16].copy_from_slice(&(blob.len() as u64).to_le_bytes());
    header[16..].copy_from_slice(&blake3::hash(blob).as_bytes()[..16]);
    header
}

/// Builds a single `[HEADER | blob_bytes]` buffer in one allocation at
/// `GetCachedBlob()` time (moved into `Arc<Vec<u8>>` with zero second copy).
pub(super) fn build_record(blob: &[u8]) -> Arc<Vec<u8>> {
    let hdr = header(blob);
    let mut buf = Vec::with_capacity(HEADER + blob.len());
    buf.extend_from_slice(&hdr);
    buf.extend_from_slice(blob);
    Arc::new(buf)
}

pub(super) fn validate_record(bytes: &[u8], expected_blob_len: Option<u64>) -> bool {
    if bytes.len() < HEADER || &bytes[..8] != TAG {
        return false;
    }
    let body_len = (bytes.len() - HEADER) as u64;
    let stored_len = u64::from_le_bytes(bytes[8..16].try_into().unwrap_or_default());
    if stored_len != body_len {
        return false;
    }
    if let Some(want) = expected_blob_len
        && body_len != want
    {
        return false;
    }
    bytes[16..HEADER] == blake3::hash(&bytes[HEADER..]).as_bytes()[..16]
}

/// Parses a 32-hex blob or pipeline key into 16 compact bytes.
fn parse_hex16(name: &str) -> Option<[u8; 16]> {
    let b = name.as_bytes();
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

pub(crate) fn format_hex16(key: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 32];
    for (i, &b) in key.iter().enumerate() {
        out[2 * i] = HEX[(b >> 4) as usize];
        out[2 * i + 1] = HEX[(b & 0xf) as usize];
    }
    std::str::from_utf8(&out).unwrap_or_default().to_owned()
}

// ---------------------------------------------------------------------------
// Windows overlapped pack file I/O (zero shared-handle FILE_OBJECT lock)
// ---------------------------------------------------------------------------

const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
const FILE_FLAG_RANDOM_ACCESS: u32 = 0x1000_0000;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;

struct OverlappedEvent(windows_sys::Win32::Foundation::HANDLE);

impl OverlappedEvent {
    fn new() -> std::io::Result<Self> {
        // SAFETY: manual-reset, initially non-signaled anonymous event.
        let handle = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                1,
                0,
                std::ptr::null(),
            )
        };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }
}

impl Drop for OverlappedEvent {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: event handle owned by this thread-local wrapper.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

/// Reads up to `out.len()` bytes at `offset` from an overlapped `file` handle
/// without serializing across worker threads on Windows' synchronous file lock.
fn read_overlapped(file: &std::fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, ERROR_IO_PENDING, GetLastError};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

    if out.is_empty() {
        return Ok(0);
    }
    thread_local! {
        static EVENT: std::cell::OnceCell<OverlappedEvent> = const { std::cell::OnceCell::new() };
    }
    let event = EVENT.with(|cell| -> std::io::Result<windows_sys::Win32::Foundation::HANDLE> {
        if let Some(ev) = cell.get() {
            return Ok(ev.0);
        }
        let ev = OverlappedEvent::new()?;
        let raw = ev.0;
        let _ = cell.set(ev);
        Ok(raw)
    })?;

    let to_read = out.len().min(64 << 20) as u32;
    let mut ov = OVERLAPPED {
        Internal: 0,
        InternalHigh: 0,
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: offset as u32,
                OffsetHigh: (offset >> 32) as u32,
            },
        },
        hEvent: event,
    };
    let handle = file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
    let mut transferred: u32 = 0;
    // SAFETY: `handle` is a live `FILE_FLAG_OVERLAPPED` file handle, `out` has
    // at least `to_read` writable bytes and remains valid until `GetOverlappedResult`
    // returns, and `ov` stays pinned on the stack until the I/O finishes.
    let ok = unsafe {
        ReadFile(
            handle,
            out.as_mut_ptr(),
            to_read,
            std::ptr::null_mut(),
            &mut ov,
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        if err == ERROR_HANDLE_EOF {
            return Ok(0);
        }
        if err != ERROR_IO_PENDING {
            return Err(std::io::Error::from_raw_os_error(err as i32));
        }
    }
    // SAFETY: `ov` was just submitted to `ReadFile` on `handle`; blocking wait
    // ensures `out` and `ov` stay alive until the kernel completes the request.
    let done = unsafe { GetOverlappedResult(handle, &ov, &mut transferred, 1) };
    if done == 0 {
        let err = unsafe { GetLastError() };
        if err == ERROR_HANDLE_EOF {
            return Ok(transferred as usize);
        }
        return Err(std::io::Error::from_raw_os_error(err as i32));
    }
    Ok(transferred as usize)
}

fn read_overlapped_exact(file: &std::fs::File, mut out: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    while !out.is_empty() {
        let n = read_overlapped(file, out, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "short overlapped pack read",
            ));
        }
        out = &mut out[n..];
        offset += n as u64;
    }
    Ok(())
}

fn open_pak_reader(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OVERLAPPED | FILE_FLAG_RANDOM_ACCESS)
        .open(path)
}

fn open_pak_writer(path: &Path) -> std::io::Result<std::fs::File> {
    // Allow concurrent overlapped readers (`open_pak_reader` opens with
    // `FILE_SHARE_READ | FILE_SHARE_WRITE`), while refusing a second writer
    // process so two copies of the game/preload cannot interleave `.pak`/`.idx`.
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ)
        .open(path)
}

// ---------------------------------------------------------------------------
// Sharded pack store + parallel legacy loose-file index
// ---------------------------------------------------------------------------

/// Number of sharded append-only pack files (`blobs-0.pak`..`blobs-3.pak`)
/// and dedicated writer threads.
const WRITER_SHARDS: usize = 4;

/// Number of lock shards for `queued_map`, `pack_index`, `existing_loose`,
/// `inflight`, and `warm_map`. Because `pack_shard` uses `key[0] % 4` and
/// `index_shard` uses `key[0] & 15`, the 4 writer shards touch disjoint sets
/// of index shards.
const INDEX_SHARDS: usize = 16;

/// Flat sidecar index magic followed by 32-byte records:
/// `[key: [u8; 16]][offset: u64 LE][blob_len: u32 LE][reserved: u32 LE]`.
const IDX_TAG: &[u8; 8] = b"VICBIDX1";
const IDX_REC_SIZE: usize = 16 + 8 + 4 + 4;

#[inline]
fn pack_shard(key: &[u8; 16]) -> usize {
    key[0] as usize % WRITER_SHARDS
}

#[inline]
fn index_shard(key: &[u8; 16]) -> usize {
    key[0] as usize & (INDEX_SHARDS - 1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PackLoc {
    shard: u8,
    offset: u64,
    blob_len: u32,
}

/// Scans `blobs-{shard}.idx` and validates every record against `blobs-{shard}.pak`'s
/// length so torn tails from an interrupted process are ignored cleanly.
fn load_pack_shard(
    dir: &Path,
    shard: usize,
    open_reader: bool,
) -> (Vec<([u8; 16], PackLoc)>, Option<Arc<std::fs::File>>) {
    let pak_path = dir.join(format!("blobs-{shard}.pak"));
    let idx_path = dir.join(format!("blobs-{shard}.idx"));
    let Ok(pak_meta) = std::fs::metadata(&pak_path) else {
        return (Vec::new(), None);
    };
    let pak_len = pak_meta.len();
    let Ok(idx_bytes) = std::fs::read(&idx_path) else {
        return (Vec::new(), None);
    };
    if !idx_bytes.starts_with(IDX_TAG) {
        return (Vec::new(), None);
    }
    let body = &idx_bytes[IDX_TAG.len()..];
    let mut entries = Vec::with_capacity(body.len() / IDX_REC_SIZE);
    for rec in body.chunks_exact(IDX_REC_SIZE) {
        let mut key = [0u8; 16];
        key.copy_from_slice(&rec[..16]);
        let offset = u64::from_le_bytes(rec[16..24].try_into().unwrap());
        let blob_len = u32::from_le_bytes(rec[24..28].try_into().unwrap());
        let valid = blob_len > 0
            && offset
                .checked_add(HEADER as u64)
                .and_then(|end| end.checked_add(u64::from(blob_len)))
                .is_some_and(|end| end <= pak_len);
        if valid {
            entries.push((
                key,
                PackLoc {
                    shard: shard as u8,
                    offset,
                    blob_len,
                },
            ));
        }
    }
    let reader = if open_reader && !entries.is_empty() {
        open_pak_reader(&pak_path).ok().map(Arc::new)
    } else {
        None
    };
    (entries, reader)
}

/// Scans legacy loose `dir/<00..ff>/<rest>` subdirectories in parallel across
/// up to 4 threads so upgrading users keep 100% of their existing cache.
fn scan_loose_blob_dir(dir: &Path) -> Vec<[u8; 16]> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut subdirs = Vec::with_capacity(256);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if s.len() == 2 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            subdirs.push((s.to_owned(), entry.path()));
        }
    }
    if subdirs.is_empty() {
        return Vec::new();
    }
    let threads = 4usize.min(subdirs.len());
    let chunk_size = subdirs.len().div_ceil(threads);
    let mut all = Vec::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = subdirs
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut local = Vec::new();
                    let mut full = String::with_capacity(32);
                    for (prefix, sub) in chunk {
                        let Ok(files) = std::fs::read_dir(sub) else { continue };
                        for f in files.flatten() {
                            let fname = f.file_name();
                            let Some(rest) = fname.to_str() else { continue };
                            if rest.len() != 30 {
                                continue;
                            }
                            if !f.metadata().is_ok_and(|m| m.is_file() && m.len() > HEADER as u64) {
                                continue;
                            }
                            full.clear();
                            full.push_str(prefix);
                            full.push_str(rest);
                            if let Some(key) = parse_hex16(&full) {
                                local.push(key);
                            }
                        }
                    }
                    local
                })
            })
            .collect();
        for h in handles {
            if let Ok(local) = h.join() {
                all.extend(local);
            }
        }
    });
    all
}

struct PackStore {
    dir: PathBuf,
    pack_index: [RwLock<HashMap<[u8; 16], PackLoc>>; INDEX_SHARDS],
    existing_loose: [RwLock<HashSet<[u8; 16]>>; INDEX_SHARDS],
    readers: [RwLock<Option<Arc<std::fs::File>>>; WRITER_SHARDS],
}

impl PackStore {
    fn open(dir: PathBuf) -> Self {
        let began = Instant::now();
        let mut pack_index: [RwLock<HashMap<[u8; 16], PackLoc>>; INDEX_SHARDS] =
            std::array::from_fn(|_| RwLock::new(HashMap::new()));
        let mut existing_loose: [RwLock<HashSet<[u8; 16]>>; INDEX_SHARDS] =
            std::array::from_fn(|_| RwLock::new(HashSet::new()));
        let mut readers: [RwLock<Option<Arc<std::fs::File>>>; WRITER_SHARDS] =
            std::array::from_fn(|_| RwLock::new(None));

        for shard in 0..WRITER_SHARDS {
            let (entries, reader) = load_pack_shard(&dir, shard, true);
            for (key, loc) in entries {
                pack_index[index_shard(&key)]
                    .get_mut()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, loc);
            }
            *readers[shard].get_mut().unwrap_or_else(|e| e.into_inner()) = reader;
        }
        let loose = scan_loose_blob_dir(&dir);
        for key in loose {
            existing_loose[index_shard(&key)]
                .get_mut()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key);
        }

        let pack_count: usize = pack_index
            .iter_mut()
            .map(|m| m.get_mut().unwrap_or_else(|e| e.into_inner()).len())
            .sum();
        let loose_count: usize = existing_loose
            .iter_mut()
            .map(|s| s.get_mut().unwrap_or_else(|e| e.into_inner()).len())
            .sum();
        INDEXED_AT_START.store((pack_count + loose_count) as u64, Relaxed);
        if pack_count > 0 || loose_count > 0 {
            tracing::info!(
                pack_blobs = pack_count,
                loose_blobs = loose_count,
                ms = began.elapsed().as_millis() as u64,
                "pipeline blobs: indexed existing cache on disk"
            );
        }

        Self {
            dir,
            pack_index,
            existing_loose,
            readers,
        }
    }

    fn has_pack_key(&self, key: &[u8; 16]) -> bool {
        self.pack_index[index_shard(key)]
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(key)
    }

    fn get_pack_loc(&self, key: &[u8; 16]) -> Option<PackLoc> {
        self.pack_index[index_shard(key)]
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .copied()
    }

    fn has_loose_key(&self, key: &[u8; 16]) -> bool {
        self.existing_loose[index_shard(key)]
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
    }

    fn contains(&self, key: &[u8; 16]) -> bool {
        self.has_pack_key(key) || self.has_loose_key(key)
    }

    fn insert_pack_batch(&self, entries: &[([u8; 16], PackLoc)]) {
        if entries.is_empty() {
            return;
        }
        if entries.len() == 1 {
            let (k, loc) = entries[0];
            self.pack_index[index_shard(&k)]
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(k, loc);
            return;
        }
        let mut mask = 0u16;
        for &(k, _) in entries {
            mask |= 1u16 << index_shard(&k);
        }
        while mask != 0 {
            let shard = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let mut map = self.pack_index[shard].write().unwrap_or_else(|e| e.into_inner());
            for &(k, loc) in entries {
                if index_shard(&k) == shard {
                    map.insert(k, loc);
                }
            }
        }
    }

    fn remove_pack_if_eq(&self, key: &[u8; 16], expected: PackLoc) {
        let mut map = self.pack_index[index_shard(key)]
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if map.get(key) == Some(&expected) {
            map.remove(key);
        }
    }

    fn remove_loose(&self, key: &[u8; 16]) {
        self.existing_loose[index_shard(key)]
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }

    /// Lazily opens the shared overlapped reader handle for `shard` (handling
    /// packs newly created by writers after startup). Never holds a lock across
    /// `ReadFile`.
    fn reader_for(&self, shard: usize) -> std::io::Result<Arc<std::fs::File>> {
        if let Some(file) = self.readers[shard].read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return Ok(Arc::clone(file));
        }
        let mut slot = self.readers[shard].write().unwrap_or_else(|e| e.into_inner());
        if let Some(file) = slot.as_ref() {
            return Ok(Arc::clone(file));
        }
        let path = self.dir.join(format!("blobs-{shard}.pak"));
        let file = Arc::new(open_pak_reader(&path)?);
        *slot = Some(Arc::clone(&file));
        Ok(file)
    }

    /// Reads `key` from its pack file (via overlapped `ReadFile`), falling back
    /// to legacy loose files if not in `pack_index`.
    fn read_disk_opt(&self, key: &[u8; 16], name: Option<&str>) -> Found {
        if let Some(loc) = self.get_pack_loc(key) {
            let frame = super::pso_first::enabled().then(crate::frame::current);
            let _zone = xiaohu_tracy::zone!("pipeline blob: read");
            let began = Instant::now();
            let shard = usize::from(loc.shard);
            let total = HEADER + loc.blob_len as usize;
            let found = match self.reader_for(shard) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Absent,
                Err(_) => Found::Damaged,
                Ok(file) => {
                    let mut buf = vec![0u8; total];
                    match read_overlapped_exact(&file, &mut buf, loc.offset) {
                        Ok(()) if validate_record(&buf, Some(u64::from(loc.blob_len))) => Found::Disk(buf),
                        _ => Found::Damaged,
                    }
                }
            };
            if matches!(found, Found::Damaged | Found::Absent) {
                self.remove_pack_if_eq(key, loc);
            }
            let elapsed = began.elapsed();
            COUNTS.read.add(elapsed);
            if let Some(frame) = frame {
                super::pso_first::record(frame, super::pso_first::Event::Read, elapsed);
            }
            return found;
        }
        if !self.has_loose_key(key) {
            return Found::Absent;
        }
        let frame = super::pso_first::enabled().then(crate::frame::current);
        let _zone = xiaohu_tracy::zone!("pipeline blob: read");
        let began = Instant::now();
        let owned_name;
        let name = match name {
            Some(s) => s,
            None => {
                owned_name = format_hex16(key);
                &owned_name
            }
        };
        let found = match std::fs::read(path_of(&self.dir, name)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Absent,
            Err(_) => Found::Damaged,
            Ok(bytes) => {
                if validate_record(&bytes, None) {
                    Found::Disk(bytes)
                } else {
                    Found::Damaged
                }
            }
        };
        if matches!(found, Found::Damaged | Found::Absent) {
            self.remove_loose(key);
        }
        let elapsed = began.elapsed();
        COUNTS.read.add(elapsed);
        if let Some(frame) = frame {
            super::pso_first::record(frame, super::pso_first::Event::Read, elapsed);
        }
        found
    }

    #[cfg(test)]
    fn read_disk(&self, key: &[u8; 16], name: &str) -> Found {
        self.read_disk_opt(key, Some(name))
    }
}

fn store() -> Option<&'static PackStore> {
    if !blobs_on() {
        return None;
    }
    static STORE: OnceLock<PackStore> = OnceLock::new();
    let dir = entries()?;
    Some(STORE.get_or_init(|| {
        if crate::perf_flags::blobs_old_clean() {
            clean_old_drivers_later(dir.clone());
        }
        PackStore::open(dir)
    }))
}

/// How long a driver was neither started with (each start writes its stamp anew,
/// [`commit_driver_stamp`]) nor written for before its blobs may go: a driver
/// gone back to within that time finds them. The packs' times alone would not
/// do: with everything compiled nothing is written to them for weeks, and the
/// first start after a driver update would remove what was played with the day
/// before.
const OLD_DRIVER_AGE: Duration = Duration::from_secs(14 * 24 * 3600);

/// `XIAOHU_BLOBS_OLD_CLEAN`: removes, on an idle thread two minutes in, the
/// blobs of drivers and cards other than those that made `own`.
fn clean_old_drivers_later(own: PathBuf) {
    let Some(root) = DIR.get().filter(|_| !crate::host::on_wine()) else {
        return;
    };
    let Some(stamp) = crate::host::host().map(crate::host::Host::driver_stamp) else {
        return;
    };
    let spawned = std::thread::Builder::new().name("xiaohu-old-blobs".into()).spawn(move || {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE};
        // SAFETY: the pseudo-handle of the calling thread and a documented priority.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
        }
        std::thread::sleep(Duration::from_secs(120));
        let (folders, bytes) = clean_old_drivers(root, &own, &stamp, std::time::SystemTime::now());
        tracing::info!(
            folders,
            mb = bytes >> 20,
            "pipeline blobs: those of drivers no longer used here removed (XIAOHU_BLOBS_OLD_CLEAN)"
        );
    });
    if let Err(e) = spawned {
        tracing::debug!(error = %e, "pipeline blobs: no thread to remove old ones");
    }
}

/// Removes the blobs in the folders of `root` that another driver's or card's
/// stamp names, that were not used for [`OLD_DRIVER_AGE`] and that no other copy
/// of the game has open: only files this module writes, and the folder once it
/// is empty. How many folders went, and how many bytes.
fn clean_old_drivers(root: &Path, own: &Path, stamp: &[u8; 32], now: std::time::SystemTime) -> (usize, u64) {
    let (mut folders, mut bytes) = (0, 0);
    let Ok(entries) = std::fs::read_dir(root) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if dir == own || !entry.file_name().to_str().is_some_and(|n| n.starts_with(NATIVE_DIR_PREFIX)) {
            continue;
        }
        let stamp_file = dir.join(DRIVER_STAMP_FILE);
        let Ok(theirs) = std::fs::read(&stamp_file) else { continue };
        if theirs.len() != DRIVER_STAMP_LEN || theirs == stamp {
            continue;
        }
        let packs: Vec<(PathBuf, std::fs::Metadata)> = (0..WRITER_SHARDS)
            .flat_map(|shard| ["idx", "pak"].map(|kind| dir.join(format!("blobs-{shard}.{kind}"))))
            .filter_map(|path| std::fs::metadata(&path).ok().map(|meta| (path, meta)))
            .collect();
        // (A time that cannot be told, or one to come, is no age.)
        let old = |meta: &std::fs::Metadata| {
            meta.modified()
                .ok()
                .and_then(|at| now.duration_since(at).ok())
                .is_some_and(|age| age >= OLD_DRIVER_AGE)
        };
        let started_long_ago = std::fs::metadata(&stamp_file).is_ok_and(|meta| old(&meta));
        if packs.is_empty() || !started_long_ago || !packs.iter().all(|(_, meta)| old(meta)) {
            continue;
        }
        // A copy running on another card holds its packs open. Its index files
        // may be free, and without them the packs would be lost all the same.
        let in_use =
            |path: &Path| std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(path).is_err();
        if packs.iter().any(|(path, _)| in_use(path)) {
            continue;
        }
        for key in scan_loose_blob_dir(&dir) {
            let path = path_of(&dir, &format_hex16(&key));
            let len = std::fs::metadata(&path).map_or(0, |m| m.len());
            if std::fs::remove_file(&path).is_ok() {
                bytes += len;
            }
            if let Some(parent) = path.parent() {
                // Goes with its last file.
                let _ = std::fs::remove_dir(parent);
            }
        }
        for (path, meta) in packs {
            if std::fs::remove_file(path).is_ok() {
                bytes += meta.len();
            }
        }
        let _ = std::fs::remove_file(stamp_file);
        folders += usize::from(std::fs::remove_dir(&dir).is_ok());
    }
    (folders, bytes)
}

struct PendingEntry {
    key: [u8; 16],
    record: Arc<Vec<u8>>,
    replace: bool,
}

/// Exclusive per-shard sequential append writer for `blobs-{shard}.pak` and
/// `blobs-{shard}.idx`.
struct PackShardWriter {
    shard: usize,
    pak_path: PathBuf,
    idx_path: PathBuf,
    pak: Option<std::fs::File>,
    idx: Option<std::fs::File>,
    pak_end: u64,
    idx_end: u64,
    pak_buf: Vec<u8>,
    idx_buf: Vec<u8>,
}

impl PackShardWriter {
    fn new(dir: &Path, shard: usize) -> Self {
        Self {
            shard,
            pak_path: dir.join(format!("blobs-{shard}.pak")),
            idx_path: dir.join(format!("blobs-{shard}.idx")),
            pak: None,
            idx: None,
            pak_end: 0,
            idx_end: 0,
            pak_buf: Vec::new(),
            idx_buf: Vec::new(),
        }
    }

    fn ensure_open(&mut self) -> std::io::Result<()> {
        if self.pak.is_some() && self.idx.is_some() {
            return Ok(());
        }
        if let Some(parent) = self.pak_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if self.pak.is_none() {
            let mut pak = open_pak_writer(&self.pak_path)?;
            let pak_end = pak.seek(SeekFrom::End(0))?;
            self.pak_end = pak_end;
            self.pak = Some(pak);
        }
        if self.idx.is_none() {
            let mut idx = open_pak_writer(&self.idx_path)?;
            let raw_len = idx.metadata()?.len();
            let idx_end = if raw_len < IDX_TAG.len() as u64 {
                idx.set_len(0)?;
                idx.seek(SeekFrom::Start(0))?;
                idx.write_all(IDX_TAG)?;
                IDX_TAG.len() as u64
            } else {
                let mut magic = [0u8; 8];
                idx.seek(SeekFrom::Start(0))?;
                idx.read_exact(&mut magic)?;
                if &magic != IDX_TAG {
                    idx.set_len(0)?;
                    idx.seek(SeekFrom::Start(0))?;
                    idx.write_all(IDX_TAG)?;
                    IDX_TAG.len() as u64
                } else {
                    // Truncate any partial (< 32-byte) torn index tail so new
                    // 32-byte records stay aligned after `IDX_TAG`.
                    let tail = (raw_len - IDX_TAG.len() as u64) % (IDX_REC_SIZE as u64);
                    let aligned = raw_len - tail;
                    if tail != 0 {
                        idx.set_len(aligned)?;
                    }
                    // With both writers held exclusively, invalidate complete
                    // records past EOF before an append can give their offsets
                    // new contents. Preserve valid records after a bad one.
                    let mut pos = IDX_TAG.len() as u64;
                    let mut block = [0u8; IDX_REC_SIZE * 256];
                    while pos < aligned {
                        let n = (aligned - pos).min(block.len() as u64) as usize;
                        idx.read_exact(&mut block[..n])?;
                        for (i, rec) in block[..n].chunks_exact(IDX_REC_SIZE).enumerate() {
                            let offset = u64::from_le_bytes(rec[16..24].try_into().unwrap());
                            let len = u32::from_le_bytes(rec[24..28].try_into().unwrap());
                            if len != 0 && offset.checked_add(HEADER as u64 + u64::from(len))
                                .is_none_or(|end| end > self.pak_end)
                            {
                                idx.seek(SeekFrom::Start(pos + (i * IDX_REC_SIZE + 24) as u64))?;
                                idx.write_all(&0u32.to_le_bytes())?;
                                idx.seek(SeekFrom::Start(pos + n as u64))?;
                            }
                        }
                        pos += n as u64;
                    }
                    aligned
                }
            };
            self.idx_end = idx_end;
            self.idx = Some(idx);
        }
        Ok(())
    }

    /// Sequentially appends `batch` to `.pak`, appends its index records to
    /// `.idx`, and publishes all new offsets into `store.pack_index`.
    fn write_batch_to(&mut self, store: &PackStore, batch: &[PendingEntry]) -> std::io::Result<(u64, u64)> {
        if batch.is_empty() {
            return Ok((0, 0));
        }
        self.ensure_open()?;

        let mut selected: Vec<(usize, [u8; 16], PackLoc)> = Vec::with_capacity(batch.len());
        let mut batch_seen: HashSet<[u8; 16]> = HashSet::new();
        let mut next_offset = self.pak_end;
        let mut total_pak_bytes = 0usize;

        for (idx, entry) in batch.iter().enumerate() {
            let Some(blob_len_usize) = entry.record.len().checked_sub(HEADER) else {
                continue;
            };
            if blob_len_usize == 0 {
                continue;
            }
            let Ok(blob_len) = u32::try_from(blob_len_usize) else {
                continue;
            };
            if !entry.replace && (store.has_pack_key(&entry.key) || batch_seen.contains(&entry.key)) {
                continue;
            }
            let offset = next_offset;
            let Some(end) = offset.checked_add(entry.record.len() as u64) else {
                break;
            };
            next_offset = end;
            total_pak_bytes += entry.record.len();
            selected.push((
                idx,
                entry.key,
                PackLoc {
                    shard: self.shard as u8,
                    offset,
                    blob_len,
                },
            ));
            batch_seen.insert(entry.key);
        }

        if selected.is_empty() {
            return Ok((0, 0));
        }

        self.idx_buf.clear();
        self.idx_buf.reserve(selected.len() * IDX_REC_SIZE);
        for &(_, key, loc) in &selected {
            self.idx_buf.extend_from_slice(&key);
            self.idx_buf.extend_from_slice(&loc.offset.to_le_bytes());
            self.idx_buf.extend_from_slice(&loc.blob_len.to_le_bytes());
            self.idx_buf.extend_from_slice(&0u32.to_le_bytes());
        }

        let pak_res = if selected.len() == 1 {
            let single = &batch[selected[0].0].record;
            self.pak.as_mut().expect("pak opened above").write_all(single)
        } else {
            self.pak_buf.clear();
            self.pak_buf.reserve(total_pak_bytes);
            for &(idx, _, _) in &selected {
                self.pak_buf.extend_from_slice(&batch[idx].record);
            }
            self.pak.as_mut().expect("pak opened above").write_all(&self.pak_buf)
        };
        if let Err(e) = pak_res {
            if let Some(pak) = self.pak.as_mut() {
                let _ = pak.set_len(self.pak_end);
            }
            self.pak = None;
            return Err(e);
        }
        self.pak_end = next_offset;

        if let Err(e) = self.idx.as_mut().expect("idx opened above").write_all(&self.idx_buf) {
            if let Some(idx) = self.idx.as_mut() {
                let _ = idx.set_len(self.idx_end);
            }
            self.idx = None;
            return Err(e);
        }
        self.idx_end += self.idx_buf.len() as u64;

        let published: Vec<([u8; 16], PackLoc)> = selected.iter().map(|&(_, k, loc)| (k, loc)).collect();
        store.insert_pack_batch(&published);

        if self.pak_buf.capacity() > 4 * 1024 * 1024 {
            self.pak_buf = Vec::new();
        }
        Ok((selected.len() as u64, total_pak_bytes as u64))
    }
}

// ---------------------------------------------------------------------------
// Warming mode (`unless_on_disk` / `unless_on_disk_all`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct WarmMode {
    active: bool,
    skip_compute: bool,
    passed: bool,
    blob_only: bool,
    quiet_pass: bool,
    blob_missed: bool,
    from_blob: bool,
}

/// Per-call pipeline creation outcome reported by [`run_with_mode`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BlobMakeOutcome {
    pub(crate) passed: bool,
    pub(crate) blob_missed: bool,
    pub(crate) from_blob: bool,
}

thread_local! {
    /// This thread makes a pipeline only for its blob ([`unless_on_disk_all`]),
    /// whether compute pipelines may also be skipped, and whether [`pipeline`]
    /// passed one over because it was already present on disk.
    static WARMING: std::cell::Cell<WarmMode> = const { std::cell::Cell::new(WarmMode {
        active: false,
        skip_compute: false,
        passed: false,
        blob_only: false,
        quiet_pass: false,
        blob_missed: false,
        from_blob: false,
    }) };
    /// The last pipeline this thread created ([`pipeline_in`]): from its
    /// blob or compiled without one, and the time in the driver's creation
    /// call. Read by [`in_play`].
    static LAST_CREATED: std::cell::Cell<Option<(bool, Duration)>> = const { std::cell::Cell::new(None) };
}

/// Whether this thread is currently inside [`unless_on_disk`] / [`unless_on_disk_all`]
/// with warming enabled.
pub(crate) fn is_warming() -> bool {
    WARMING.get().active
}

/// Runs `make` under an explicit warming / blob-only mode and reports whether
/// `pipeline_inner` passed the pipeline over on disk, aborted on a blob-only
/// miss without compiling, or loaded it from a cached blob. The mode ends with `make`
/// also when that panics: a worker outlives it (`make::catch_make`).
pub(crate) fn run_with_mode<T>(
    warming: bool,
    skip_compute: bool,
    blob_only: bool,
    quiet_pass: bool,
    make: impl FnOnce() -> T,
) -> (T, BlobMakeOutcome) {
    struct Back(WarmMode);
    impl Drop for Back {
        fn drop(&mut self) {
            WARMING.set(self.0);
        }
    }
    let _back = Back(WARMING.replace(WarmMode {
        active: warming,
        skip_compute,
        passed: false,
        blob_only,
        quiet_pass,
        blob_missed: false,
        from_blob: false,
    }));
    let made = make();
    let done = WARMING.get();
    (
        made,
        BlobMakeOutcome {
            passed: done.passed,
            blob_missed: done.blob_missed,
            from_blob: done.from_blob,
        },
    )
}

/// `make`'s result and whether it was passed over: with `warming`, any
/// pipeline [`pipeline`] is asked for on this thread meanwhile (including
/// compute when `skip_compute` is `true`, else graphics and mesh only) is not
/// created if the driver has not changed and its entry is already queued or on
/// disk ([`on_disk`]).
pub(crate) fn unless_on_disk_all<T>(warming: bool, skip_compute: bool, make: impl FnOnce() -> T) -> (T, bool) {
    let (made, outcome) = run_with_mode(warming, skip_compute, false, false, make);
    (made, outcome.passed)
}

/// Graphics and mesh variant of [`unless_on_disk_all`] (`skip_compute = false`).
pub(crate) fn unless_on_disk<T>(warming: bool, make: impl FnOnce() -> T) -> (T, bool) {
    unless_on_disk_all(warming, false, make)
}

/// Whether [`pipeline`] passed over the creation it was last asked for on
/// this thread ([`unless_on_disk`] / [`unless_on_disk_all`]): not a failure,
/// and not to be tried another way.
pub(crate) fn passed_over() -> bool {
    WARMING.get().passed
}

/// Whether [`pipeline`] aborted on this thread because `blob_only` was set and
/// the content-keyed blob was missing or refused (not a failure; leave for
/// normal on-demand compilation).
pub(crate) fn blob_only_missed() -> bool {
    WARMING.get().blob_missed
}

/// Notes that this thread satisfied a pipeline from an already-cached blob
/// (e.g. via live `shared_pso_get` deduplication when the blob is on disk).
pub(crate) fn note_resolved_from_blob() {
    let mode = WARMING.get();
    WARMING.set(WarmMode { from_blob: true, ..mode });
}

// ---------------------------------------------------------------------------
// Sharded in-memory writer queue map & reads
// ---------------------------------------------------------------------------

/// Blobs handed to the writers and not yet flushed to disk, sharded across 16
/// buckets by `[u8; 16]` key. Each value stores `(full_record, refcount)` where
/// `full_record` is `[HEADER | blob_bytes]` and `refcount` prevents an earlier
/// flush from evicting a newer replacement still queued for the same key.
fn queued_shards() -> &'static [RwLock<HashMap<[u8; 16], (Arc<Vec<u8>>, u32)>>; INDEX_SHARDS] {
    static QUEUED: OnceLock<[RwLock<HashMap<[u8; 16], (Arc<Vec<u8>>, u32)>>; INDEX_SHARDS]> = OnceLock::new();
    QUEUED.get_or_init(|| std::array::from_fn(|_| RwLock::new(HashMap::new())))
}

#[inline]
fn queued_shard(key: &[u8; 16]) -> &'static RwLock<HashMap<[u8; 16], (Arc<Vec<u8>>, u32)>> {
    &queued_shards()[index_shard(key)]
}

fn read_queued(key: &[u8; 16]) -> Option<Arc<Vec<u8>>> {
    queued_shard(key)
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .map(|(rec, _)| Arc::clone(rec))
}

fn on_disk_key(key: &[u8; 16]) -> bool {
    if !blobs_on() {
        return false;
    }
    if queued_shard(key)
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(key)
    {
        return true;
    }
    store().is_some_and(|s| s.contains(key))
}

/// Runs `f`, which makes one pipeline, and counts the creation it did (if
/// any) towards the in-play split when `waited` says, once it is made, that
/// a title thread waited for it ([`super::make::ready`]). Checked after the
/// creation, so a title thread that started waiting while a worker was
/// already in the driver's call counts too: fresh compiles in play are
/// mostly made by workers while a title thread waits on another thread.
pub(crate) fn in_play<R>(waited: impl FnOnce() -> bool, f: impl FnOnce() -> R) -> R {
    LAST_CREATED.set(None);
    let made = f();
    if let Some((from_blob, driver)) = LAST_CREATED.take()
        && waited()
    {
        let counts = if from_blob {
            &COUNTS.in_play_from_blob
        } else {
            &COUNTS.in_play_compiled
        };
        counts.add(driver);
    }
    made
}

/// Notes a creation for [`in_play`]: with its blob or compiled without one,
/// and the time in the driver's creation call.
fn note_created(from_blob: bool, driver: Duration) {
    LAST_CREATED.set(Some((from_blob, driver)));
}

/// What [`read`] found for a pipeline.
enum Found {
    /// `[HEADER | blob_bytes]` from the in-memory writer queue.
    Queued(Arc<Vec<u8>>),
    /// `[HEADER | blob_bytes]` read from a `.pak` file or legacy loose file.
    Disk(Vec<u8>),
    /// No entry.
    Absent,
    /// An entry that is short, of another tag or whose hash does not match.
    Damaged,
}

impl Found {
    fn blob_slice(&self) -> Option<&[u8]> {
        match self {
            Found::Queued(b) => b.get(HEADER..),
            Found::Disk(v) => v.get(HEADER..),
            Found::Absent | Found::Damaged => None,
        }
    }
}

/// The entry for `key`/`name`: still in the writer's queue, in a pack file, or
/// in a legacy loose file. No lock is ever held across disk I/O.
pub(super) fn preload_input(key: &[u8;16]) -> (Option<Vec<u8>>, bool) {
    let entry = read_key(key, None);
    (entry.blob_slice().map(<[u8]>::to_vec), !matches!(entry, Found::Absent))
}

fn read_key(key: &[u8; 16], name: Option<&str>) -> Found {
    if !blobs_on() {
        return Found::Absent;
    }
    if let Some(rec) = read_queued(key) {
        return Found::Queued(rec);
    }
    let Some(s) = store() else {
        return Found::Absent;
    };
    s.read_disk_opt(key, name)
}

// ---------------------------------------------------------------------------
// In-flight singleflight dedup (16 shards)
// ---------------------------------------------------------------------------

/// How the creation others wait for stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FlightState {
    Running,
    Over,
    /// Its thread never comes back ([`abandon_flights_of`]).
    Lost,
}

/// What a twin of a [`FlightState::Lost`] creation is refused with, and a
/// pipeline `make::crash_journal` leaves out; no driver answers a creation so.
/// The driver was not asked, so nothing is to be tried in the pipeline's place
/// (`super::host::with_rect_fallback`).
pub(super) const TWIN_LOST: HRESULT = windows::Win32::Foundation::E_ABORT;

/// One creation under way, and the thread that does it.
struct FlightSlot {
    owner: u32,
    state: Mutex<FlightState>,
    ended: Condvar,
}

impl FlightSlot {
    fn new() -> Self {
        Self {
            owner: crate::host::thread_id(),
            state: Mutex::new(FlightState::Running),
            ended: Condvar::new(),
        }
    }

    fn end(&self, state: FlightState) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = state;
        self.ended.notify_all();
    }

    /// Waits until the creation is over or lost; which of the two.
    fn wait(&self) -> FlightState {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while *state == FlightState::Running {
            state = self.ended.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        *state
    }
}

type FlightWaiter = Arc<FlightSlot>;

fn inflight_shards() -> &'static [Mutex<HashMap<[u8; 16], FlightWaiter>>; INDEX_SHARDS] {
    static INFLIGHT: OnceLock<[Mutex<HashMap<[u8; 16], FlightWaiter>>; INDEX_SHARDS]> = OnceLock::new();
    INFLIGHT.get_or_init(|| std::array::from_fn(|_| Mutex::new(HashMap::new())))
}

struct FlightGuard {
    key: [u8; 16],
    waiter: FlightWaiter,
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        let shard = &inflight_shards()[index_shard(&self.key)];
        shard.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.key);
        self.waiter.end(FlightState::Over);
    }
}

/// The thread `owner` crashed inside the driver's compiler and is parked for
/// good (`make::amd_guard`), so its [`FlightGuard`] never drops. Whoever waits
/// for its creation, or asks for the same blob later (about one pipeline in
/// nine has a twin with the same blob), is refused instead of waiting for
/// ever: the entry stays, as the driver would crash on it again.
pub(super) fn abandon_flights_of(owner: u32) {
    for shard in inflight_shards() {
        for flight in shard.lock().unwrap_or_else(|e| e.into_inner()).values() {
            if flight.owner == owner {
                flight.end(FlightState::Lost);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Counters and timing
// ---------------------------------------------------------------------------

/// A time measured many times: how many, the total and the longest, in
/// microseconds.
struct Timed([AtomicU64; 3]);

impl Timed {
    const fn new() -> Timed {
        Timed([const { AtomicU64::new(0) }; 3])
    }

    fn add(&self, took: Duration) {
        let us = took.as_micros() as u64;
        self.0[0].fetch_add(1, Relaxed);
        self.0[1].fetch_add(us, Relaxed);
        self.0[2].fetch_max(us, Relaxed);
    }

    fn n(&self) -> u64 {
        self.0[0].load(Relaxed)
    }

    /// "<n> in <total> ms, longest <longest> ms".
    fn text(&self) -> String {
        let ms = |i: usize| self.0[i].load(Relaxed) as f64 / 1e3;
        format!("{} in {:.1} ms, longest {:.1} ms", self.n(), ms(1), ms(2))
    }
}

/// The kinds of pipeline [`pipeline`] is given.
const KINDS: [&str; 3] = ["compute", "graphics", "mesh"];

struct Counts {
    /// Pipelines whose entry was not on disk, was damaged, or was refused
    /// by the host (and created without it).
    absent: AtomicU64,
    damaged: AtomicU64,
    /// Entries written, and their bytes (header included); writes that
    /// failed; `GetCachedBlob` calls that failed.
    written: AtomicU64,
    written_bytes: AtomicU64,
    write_failed: AtomicU64,
    blob_failed: AtomicU64,
    /// Entries in the writer's queue now, and the most at once.
    queue: AtomicU64,
    queue_peak: AtomicU64,
    write: Timed,
    get_blob: Timed,
    read: Timed,
    /// Creation by kind ([`KINDS`]): with a blob (accepted), and without.
    with_blob: [Timed; 3],
    without: [Timed; 3],
    /// Creation of a pipeline a title thread waited for, by that thread or
    /// a worker ([`in_play`]): with its blob, and compiled without one.
    in_play_from_blob: Timed,
    in_play_compiled: Timed,
    /// The bytes of the blobs pipelines were created with, by kind: what a
    /// pipeline kept alive holds on the host's side is about its blob.
    blob_bytes: [AtomicU64; 3],
}

static COUNTS: Counts = Counts {
    absent: AtomicU64::new(0),
    damaged: AtomicU64::new(0),
    written: AtomicU64::new(0),
    written_bytes: AtomicU64::new(0),
    write_failed: AtomicU64::new(0),
    blob_failed: AtomicU64::new(0),
    queue: AtomicU64::new(0),
    queue_peak: AtomicU64::new(0),
    write: Timed::new(),
    get_blob: Timed::new(),
    read: Timed::new(),
    with_blob: [const { Timed::new() }; 3],
    without: [const { Timed::new() }; 3],
    in_play_from_blob: Timed::new(),
    in_play_compiled: Timed::new(),
    blob_bytes: [const { AtomicU64::new(0) }; 3],
};

/// In-play creations of one kind (with a blob or compiled without one), with
/// the time in the driver's creation call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InPlay {
    pub(crate) n: u64,
    pub(crate) total_ms: f64,
    pub(crate) longest_ms: f64,
}

/// In-play creations from their blob and compiled without one ([`in_play`]).
pub(crate) fn in_play_counts() -> (InPlay, InPlay) {
    let one = |timed: &Timed| InPlay {
        n: timed.n(),
        total_ms: timed.0[1].load(Relaxed) as f64 / 1e3,
        longest_ms: timed.0[2].load(Relaxed) as f64 / 1e3,
    };
    (one(&COUNTS.in_play_from_blob), one(&COUNTS.in_play_compiled))
}

/// Pipelines that lacked a usable cached blob (absent, damaged, or driver-refused)
/// and entered cold driver compilation, counted BEFORE the compile starts so
/// `XIAOHU_WARM_WORKERS_SCALE` can retire extra warm-start workers immediately
/// when a cache turns out cold.
static UNCACHED_CREATIONS: AtomicU64 = AtomicU64::new(0);

pub(super) fn uncached_creations() -> u64 {
    UNCACHED_CREATIONS.load(Relaxed)
}

/// Blobs the host refused at creation, by result code.
static REFUSED: Mutex<BTreeMap<i32, u64>> = Mutex::new(BTreeMap::new());

/// Whether the driver refused a blob in this run: from then on one that is on the disk may
/// still end in a compile.
pub(super) fn any_refused() -> bool {
    !REFUSED.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

/// Pipelines not created because their entry was there ([`unless_on_disk`]).
pub(crate) static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Main pipeline creation & caching path
// ---------------------------------------------------------------------------

/// Errors that make further creation attempts on the same device futile.
pub(super) fn device_lost(code: HRESULT) -> bool {
    matches!(
        code,
        DXGI_ERROR_DEVICE_HUNG
            | DXGI_ERROR_DEVICE_REMOVED
            | DXGI_ERROR_DEVICE_RESET
            | DXGI_ERROR_DRIVER_INTERNAL_ERROR
    )
}

/// D3D12 can return a generic error from creation after removing its device.
fn creation_failure(error: Error, removed_reason: impl FnOnce() -> windows::core::Result<()>) -> Error {
    if device_lost(error.code()) {
        return error;
    }
    match removed_reason() {
        Ok(()) => error,
        Err(reason) if device_lost(reason.code()) => reason,
        Err(reason) => {
            tracing::debug!(
                creation_error = %error,
                removal_reason = %reason,
                "pipeline creation: unrecognized GetDeviceRemovedReason result, keeping creation error"
            );
            error
        }
    }
}

/// The pipeline named `name`, of `kind`: by `create` with its cached blob
/// if there is one, else (or if the host refuses the blob) by `create(None)`,
/// its blob then queued for the writers. Returned at once in every case.
#[allow(dead_code)]
pub(crate) fn pipeline(
    device: &ID3D12Device,
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    let key_opt = parse_hex16(name);
    pipeline_inner(
        key_opt,
        kind,
        || match key_opt {
            Some(ref key) => read_key(key, Some(name)),
            None => Found::Absent,
        },
        |blob| {
            // SAFETY: this reads the status of the device that just rejected creation.
            create(blob).map_err(|error| creation_failure(error, || unsafe { device.GetDeviceRemovedReason() }))
        },
        persist_d3d12_blob,
    )
}

/// Like [`pipeline`], taking the compact 16-byte `key` directly without hex
/// formatting or parsing on the hot path.
#[allow(dead_code)]
pub(crate) fn pipeline_key(
    device: &ID3D12Device,
    key: [u8; 16],
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    pipeline_key_with_ir(device, key, kind, 0, create)
}

/// Like [`pipeline_key`], also passing the combined translated DXIL IR byte
/// size (`ir_bytes`) so `XIAOHU_COMPILE_PERMITS=1` can weight cold driver
/// compiles accurately.
pub(crate) fn pipeline_key_with_ir(
    device: &ID3D12Device,
    key: [u8; 16],
    kind: &str,
    ir_bytes: usize,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    let checked = |blob: Option<&[u8]>| {
        // SAFETY: this reads the status of the device that just rejected creation.
        create(blob).map_err(|error| creation_failure(error, || unsafe { device.GetDeviceRemovedReason() }))
    };
    if super::make::preload_process::child_active() {
        return super::make::preload_process::child_create(key, checked);
    }
    pipeline_inner_with_ir(
        Some(key),
        kind,
        ir_bytes,
        || read_key(&key, None),
        checked,
        persist_d3d12_blob,
    )
    // The error of the last way tried: one refused for memory is made later.
    .inspect_err(super::make::refused::note)
}

fn persist_d3d12_blob(pso: &ID3D12PipelineState, key: [u8; 16], replace: bool) {
    if !preload_cache_available() {
        return;
    }
    let asked = Instant::now();
    let getting = xiaohu_tracy::zone!("pipeline blob: get from the host");
    // SAFETY: a live pipeline; `[HEADER | blob_bytes]` is built in one
    // allocation before the COM blob is released.
    let record = unsafe { pso.GetCachedBlob() }.map(|blob| {
        // SAFETY: the blob's own bytes, alive until it is released.
        let bytes =
            unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        (!bytes.is_empty()).then(|| build_record(bytes))
    });
    drop(getting);
    COUNTS.get_blob.add(asked.elapsed());
    match record {
        Ok(Some(rec)) => queue(key, rec, replace),
        Ok(None) => {
            COUNTS.blob_failed.fetch_add(1, Relaxed);
        }
        Err(e) => {
            if COUNTS.blob_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(
                    error = %e,
                    "pipeline blobs: the host gave none for a pipeline, it is compiled again by the next run"
                );
            }
        }
    }
}

fn pipeline_inner<T>(
    key_opt: Option<[u8; 16]>,
    kind: &str,
    read_entry: impl Fn() -> Found,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<T>,
    persist: impl FnOnce(&T, [u8; 16], bool),
) -> windows::core::Result<T> {
    pipeline_inner_with_ir(key_opt, kind, 0, read_entry, create, persist)
}

/// For tests: makes a graphics pipeline whose entry is damaged. `compiled` counts the
/// times the compiler would be called.
#[cfg(test)]
pub(super) fn make_of_damaged(compiled: &std::cell::Cell<u32>) {
    let _ = pipeline_inner(
        None,
        "graphics",
        || Found::Damaged,
        |blob| {
            assert!(blob.is_none(), "a damaged blob is not given to the driver");
            compiled.set(compiled.get() + 1);
            Ok(())
        },
        |_, _, _| (),
    );
}

fn pipeline_inner_with_ir<T>(
    key_opt: Option<[u8; 16]>,
    kind: &str,
    ir_bytes: usize,
    read_entry: impl Fn() -> Found,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<T>,
    persist: impl FnOnce(&T, [u8; 16], bool),
) -> windows::core::Result<T> {
    let mode = WARMING.get();
    let skip_kind = mode.skip_compute || kind != "compute";
    if mode.blob_only && driver_changed() {
        WARMING.set(WarmMode { blob_missed: true, ..mode });
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
    }
    if mode.active && skip_kind && !driver_changed() {
        if key_opt.is_some_and(|k| on_disk_key(&k)) {
            WARMING.set(WarmMode { passed: true, ..mode });
            if !mode.quiet_pass {
                PASSED_OVER.fetch_add(1, Relaxed);
            }
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
        }
        if mode.blob_only {
            WARMING.set(WarmMode { blob_missed: true, ..mode });
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
        }
    }

    let create = |blob: Option<&[u8]>| {
        if !super::pso_first::enabled() {
            return create(blob);
        }
        let frame = crate::frame::current();
        let start = Instant::now();
        let result = create(blob);
        let event = if blob.is_some() {
            super::pso_first::Event::WithBlob
        } else {
            super::pso_first::Event::Cold
        };
        super::pso_first::record(frame, event, start.elapsed());
        result
    };
    let call_key = key_opt.unwrap_or([0u8; 16]);
    let kind_idx = KINDS.iter().position(|&k| k == kind).unwrap_or(KINDS.len() - 1);
    let began = Instant::now();

    enum MissKind {
        Absent,
        Damaged,
        Refused(Cow<'static, str>),
    }

    let (miss_kind, replace) = {
        let entry = if mode.active && skip_kind && !driver_changed() {
            // `on_disk_key` above just confirmed `key` is neither in
            // `queued_shard` nor in `store`, so avoid a redundant second lookup.
            Found::Absent
        } else {
            read_entry()
        };
        if let Some(blob) = entry.blob_slice() {
            let created = Instant::now();
            let made = {
                let _call = call(CALL_LOAD, &call_key);
                create(Some(blob))
            };
            match made {
                Ok(pso) => {
                    let driver = created.elapsed();
                    COUNTS.with_blob[kind_idx].add(driver);
                    note_created(true, driver);
                    COUNTS.blob_bytes[kind_idx].fetch_add(blob.len() as u64, Relaxed);
                    LOADED.fetch_add(1, Relaxed);
                    WARMING.set(WarmMode { from_blob: true, ..WARMING.get() });
                    if !is_warming() {
                        crate::host::trail(|| {
                            format!(
                                "pipeline blobs: created {} from its blob in {:.1} ms",
                                label_now(),
                                began.elapsed().as_secs_f64() * 1e3
                            )
                        });
                    }
                    return Ok(pso);
                }
                Err(e) if device_lost(e.code()) => return Err(e),
                Err(e) => {
                    let first = {
                        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
                        let first = refused.is_empty();
                        *refused.entry(e.code().0).or_default() += 1;
                        first
                    };
                    if first {
                        tracing::debug!(
                            error = %e,
                            "pipeline blobs: the host refused a cached blob (another driver, adapter or vkd3d-proton \
                             build, or a damaged blob), the pipeline is made without it and its entry replaced; the \
                             counts line has them by code"
                        );
                    }
                    let note = if is_warming() {
                        Cow::Borrowed("its blob refused")
                    } else {
                        Cow::Owned(format!("its blob refused: {e}"))
                    };
                    (MissKind::Refused(note), true)
                }
            }
        } else {
            match entry {
                Found::Absent => (MissKind::Absent, false),
                Found::Damaged => (MissKind::Damaged, true),
                Found::Queued(_) | Found::Disk(_) => unreachable!(),
            }
        }
    };

    if mode.blob_only {
        WARMING.set(WarmMode { blob_missed: true, ..WARMING.get() });
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
    }

    // In-flight singleflight deduplication: if another worker is actively
    // compiling this exact blob key, wait for it to finish and then try a
    // fast `queued_map` RAM hit before invoking the driver compiler again.
    let _flight_guard: Option<FlightGuard> = if let Some(key) = key_opt {
        loop {
            enum Flight {
                Leader(FlightGuard),
                Wait(FlightWaiter),
            }
            let step = {
                let shard = &inflight_shards()[index_shard(&key)];
                let mut map = shard.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(waiter) = map.get(&key) {
                    Flight::Wait(Arc::clone(waiter))
                } else {
                    let waiter = Arc::new(FlightSlot::new());
                    map.insert(key, Arc::clone(&waiter));
                    Flight::Leader(FlightGuard { key, waiter })
                }
            };
            match step {
                Flight::Leader(guard) => {
                    // Catch the narrow race where a prior leader finished and
                    // queued its blob just before we claimed leadership.
                    if !replace && let Some(rec) = read_queued(&key) {
                        if mode.active && skip_kind && !driver_changed() {
                            drop(guard);
                            WARMING.set(WarmMode { passed: true, ..mode });
                            if !mode.quiet_pass {
                                PASSED_OVER.fetch_add(1, Relaxed);
                            }
                            return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
                        }
                        if let Some(blob) = rec.get(HEADER..) {
                            let created = Instant::now();
                            let made = {
                                let _call = call(CALL_LOAD, &key);
                                create(Some(blob))
                            };
                            match made {
                                Ok(pso) => {
                                    drop(guard);
                                    let driver = created.elapsed();
                                    COUNTS.with_blob[kind_idx].add(driver);
                                    note_created(true, driver);
                                    COUNTS.blob_bytes[kind_idx].fetch_add(blob.len() as u64, Relaxed);
                                    LOADED.fetch_add(1, Relaxed);
                                    WARMING.set(WarmMode { from_blob: true, ..WARMING.get() });
                                    if !is_warming() {
                                        crate::host::trail(|| {
                                            format!(
                                                "pipeline blobs: created {} from its blob in {:.1} ms",
                                                label_now(),
                                                began.elapsed().as_secs_f64() * 1e3
                                            )
                                        });
                                    }
                                    return Ok(pso);
                                }
                                Err(e) if device_lost(e.code()) => {
                                    drop(guard);
                                    return Err(e);
                                }
                                Err(_) => {}
                            }
                        }
                    }
                    break Some(guard);
                }
                Flight::Wait(waiter) => {
                    if waiter.wait() == FlightState::Lost {
                        return Err(Error::from(TWIN_LOST));
                    }
                    if mode.active && skip_kind && !driver_changed() && on_disk_key(&key) {
                        WARMING.set(WarmMode { passed: true, ..mode });
                        if !mode.quiet_pass {
                            PASSED_OVER.fetch_add(1, Relaxed);
                        }
                        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
                    }
                    let retry = read_entry();
                    if let Some(blob) = retry.blob_slice() {
                        let created = Instant::now();
                        let made = {
                            let _call = call(CALL_LOAD, &key);
                            create(Some(blob))
                        };
                        match made {
                            Ok(pso) => {
                                let driver = created.elapsed();
                                COUNTS.with_blob[kind_idx].add(driver);
                                note_created(true, driver);
                                COUNTS.blob_bytes[kind_idx].fetch_add(blob.len() as u64, Relaxed);
                                LOADED.fetch_add(1, Relaxed);
                                WARMING.set(WarmMode { from_blob: true, ..WARMING.get() });
                                if !is_warming() {
                                    crate::host::trail(|| {
                                        format!(
                                            "pipeline blobs: created {} from its blob in {:.1} ms",
                                            label_now(),
                                            began.elapsed().as_secs_f64() * 1e3
                                        )
                                    });
                                }
                                return Ok(pso);
                            }
                            Err(e) if device_lost(e.code()) => return Err(e),
                            Err(_) => {}
                        }
                    }
                }
            }
        }
    } else {
        None
    };

    let found: Cow<'static, str> = match miss_kind {
        MissKind::Absent => {
            COUNTS.absent.fetch_add(1, Relaxed);
            Cow::Borrowed("no blob")
        }
        MissKind::Damaged => {
            COUNTS.damaged.fetch_add(1, Relaxed);
            Cow::Borrowed("its blob damaged")
        }
        MissKind::Refused(note) => note,
    };

    // No cached blob was usable; the host driver will compile this pipeline
    // from scratch. Count it before compiling and notify `pipeline::make` so
    // waiting draws on compile-droppable world graphics PSOs wake and drop
    // cleanly, and `XIAOHU_WARM_WORKERS_SCALE` retires extra warm workers if
    // the cache proves cold.
    UNCACHED_CREATIONS.fetch_add(1, Relaxed);
    super::make::compile_begins();

    let created = Instant::now();
    let pso = {
        let _compile_permit = super::permits::acquire(kind, ir_bytes);
        let _call = call(CALL_MAKE, &call_key);
        create(None)?
    };
    let driver = created.elapsed();
    COUNTS.without[kind_idx].add(driver);
    note_created(false, driver);
    MADE.fetch_add(1, Relaxed);
    if !is_warming() {
        crate::host::trail(|| {
            format!(
                "pipeline blobs: made {} in {:.1} ms ({found})",
                label_now(),
                began.elapsed().as_secs_f64() * 1e3
            )
        });
    }
    if let Some(key) = key_opt {
        persist(&pso, key, replace);
    }
    Ok(pso)
}

// ---------------------------------------------------------------------------
// Sharded bounded writer threads & dynamic priority control
// ---------------------------------------------------------------------------

/// Scales the maximum queued jobs per writer shard before backpressure kicks in
/// by host physical RAM: `64` on `<20 GiB` (saving ~200 MB peak RAM on 16 GB),
/// `256` on `20..44 GiB`, and `512` on `>=44 GiB`.
fn resolve_writer_channel_bound(total_phys: Option<u64>) -> usize {
    match total_phys {
        Some(total) if total > 0 && total < (20 << 30) => 64,
        Some(total) if total >= (44 << 30) => 512,
        _ => 256,
    }
}

fn writer_channel_bound() -> usize {
    let total_phys = super::make::host_memory_status().map(|(total, _, _)| total);
    resolve_writer_channel_bound(total_phys)
}

/// Target batch size for sequential `.pak` + `.idx` writes per flush.
const BATCH_MAX_BYTES: usize = 1024 * 1024;

/// When `true` (during offline `preload` or menu `HOLD`), writer shards run at
/// `THREAD_PRIORITY_NORMAL`; during gameplay they run at
/// `THREAD_PRIORITY_BELOW_NORMAL`.
static PRELOAD_PRIORITY: AtomicBool = AtomicBool::new(false);

/// Switches blob writer thread priority between `THREAD_PRIORITY_NORMAL`
/// (`high = true`, during preload/menu hold) and `THREAD_PRIORITY_BELOW_NORMAL`
/// (`high = false`, during gameplay).
pub(crate) fn set_preload_priority(high: bool) {
    PRELOAD_PRIORITY.store(high, Release);
}

fn apply_writer_priority(high: bool) -> bool {
    // SAFETY: plain thread-priority adjustment on the current writer thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        let prio = if high {
            THREAD_PRIORITY_NORMAL
        } else {
            THREAD_PRIORITY_BELOW_NORMAL
        };
        let _ = SetThreadPriority(GetCurrentThread(), prio);
    }
    high
}

/// What a writer shard is given.
enum Job {
    /// A pre-framed `[HEADER | blob_bytes]` record ready to append sequentially.
    Entry {
        key: [u8; 16],
        record: Arc<Vec<u8>>,
        replace: bool,
    },
    /// The list of the title's creations, and the counts' line after it (shard 0 only).
    Created,
    /// Barrier signalled once all preceding entries on this shard have been
    /// flushed to `.pak` + `.idx`, indexed in `pack_index`, and removed from
    /// `queued_map`.
    Flush(Arc<(Mutex<bool>, Condvar)>),
}

static WRITERS: OnceLock<[Option<SyncSender<Job>>; WRITER_SHARDS]> = OnceLock::new();

/// Only a live writer can release a queued record.
pub(super) fn queue(key: [u8; 16], record: Arc<Vec<u8>>, replace: bool) {
    queue_in(entries().as_deref(), key, record, replace);
}

/// Keeps `record` as one queued and not yet written: a test has no folder to queue it for.
#[cfg(test)]
pub(super) fn put_there(key: [u8; 16], record: Arc<Vec<u8>>) {
    queued_shard(&key).write().unwrap_or_else(|e| e.into_inner()).insert(key, (record, 1));
}

fn queue_in(dir: Option<&Path>, key: [u8; 16], record: Arc<Vec<u8>>, replace: bool) {
    let Some(dir) = dir else { return };
    if !crate::cache_space::allow_enqueue(dir) {
        return;
    }
    {
        let mut map = queued_shard(&key).write().unwrap_or_else(|e| e.into_inner());
        map.entry(key)
            .and_modify(|(existing, count)| {
                *existing = Arc::clone(&record);
                *count += 1;
            })
            .or_insert_with(|| (Arc::clone(&record), 1));
    }
    COUNTS
        .queue_peak
        .fetch_max(COUNTS.queue.fetch_add(1, Relaxed) + 1, Relaxed);
    let shard = pack_shard(&key);
    if !send_shard(shard, Job::Entry { key, record, replace }) {
        forget_key(key);
    }
}

/// Removes one queued instance of `key` from `queued_map` and decrements
/// `COUNTS.queue`. Always called AFTER `.pak`/`.idx` write and `pack_index`
/// publication so concurrent overlapped readers never see an unflushed offset.
fn forget_key(key: [u8; 16]) {
    {
        let mut map = queued_shard(&key).write().unwrap_or_else(|e| e.into_inner());
        if let std::collections::hash_map::Entry::Occupied(mut e) = map.entry(key) {
            if e.get().1 <= 1 {
                e.remove();
            } else {
                e.get_mut().1 -= 1;
            }
        }
    }
    COUNTS.queue.fetch_sub(1, Relaxed);
}

fn writers() -> &'static [Option<SyncSender<Job>>; WRITER_SHARDS] {
    WRITERS.get_or_init(|| {
        let bound = writer_channel_bound();
        std::array::from_fn(|shard| {
            let (sender, jobs) = sync_channel::<Job>(bound);
            let spawned = std::thread::Builder::new()
                .name(format!("xiaohu-pipeline-blobs-{shard}"))
                .spawn(move || {
                    xiaohu_core::threads::hint_background();
                    let mut is_high = apply_writer_priority(PRELOAD_PRIORITY.load(Acquire));
                    let mut writer = entries().map(|dir| PackShardWriter::new(&dir, shard));
                    let mut batch: Vec<PendingEntry> = Vec::with_capacity(64);
                    let mut batch_bytes = 0usize;

                    let flush_batch =
                        |writer: &mut Option<PackShardWriter>, batch: &mut Vec<PendingEntry>, batch_bytes: &mut usize| {
                            if batch.is_empty() {
                                return;
                            }
                            if let (Some(w), Some(s)) = (writer.as_mut(), store()) {
                                let planned_bytes = (*batch_bytes + batch.len() * IDX_REC_SIZE) as u64;
                                if crate::cache_space::allow_write(&s.dir, planned_bytes) {
                                    let _zone = xiaohu_tracy::zone!("pipeline blob: write");
                                    let began = Instant::now();
                                    match w.write_batch_to(s, batch) {
                                        Ok((written, bytes)) => {
                                            COUNTS.write.add(began.elapsed());
                                            if written > 0 {
                                                COUNTS.written.fetch_add(written, Relaxed);
                                                COUNTS.written_bytes.fetch_add(bytes, Relaxed);
                                            }
                                        }
                                        Err(e) => {
                                            COUNTS.write.add(began.elapsed());
                                            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                                                tracing::warn!(
                                                    error = %e,
                                                    path = %w.pak_path.display(),
                                                    "pipeline blobs: a pack batch was not written"
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            for entry in batch.drain(..) {
                                forget_key(entry.key);
                            }
                            *batch_bytes = 0;
                        };

                    while let Ok(first) = jobs.recv() {
                        let want_high = PRELOAD_PRIORITY.load(Acquire);
                        if want_high != is_high {
                            is_high = apply_writer_priority(want_high);
                        }
                        let mut control: Option<Job> = None;
                        match first {
                            Job::Entry { key, record, replace } => {
                                batch_bytes += record.len();
                                batch.push(PendingEntry { key, record, replace });
                            }
                            ctrl @ (Job::Created | Job::Flush(_)) => {
                                control = Some(ctrl);
                            }
                        }
                        while control.is_none() && batch_bytes < BATCH_MAX_BYTES {
                            match jobs.try_recv() {
                                Ok(Job::Entry { key, record, replace }) => {
                                    batch_bytes += record.len();
                                    batch.push(PendingEntry { key, record, replace });
                                }
                                Ok(ctrl @ (Job::Created | Job::Flush(_))) => {
                                    control = Some(ctrl);
                                }
                                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                            }
                        }
                        flush_batch(&mut writer, &mut batch, &mut batch_bytes);
                        if let Some(ctrl) = control {
                            match ctrl {
                                Job::Created => {
                                    save_created();
                                    say("a save of the list");
                                }
                                Job::Flush(done) => {
                                    let (lock, cv) = &*done;
                                    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                                    cv.notify_all();
                                }
                                Job::Entry { .. } => unreachable!(),
                            }
                        }
                    }
                });
            match spawned {
                Ok(_) => Some(sender),
                Err(e) => {
                    tracing::warn!(error = %e, shard, "pipeline blobs: writer shard not started");
                    None
                }
            }
        })
    })
}

fn send_shard(shard: usize, job: Job) -> bool {
    writers()[shard % WRITER_SHARDS]
        .as_ref()
        .is_some_and(|sender| sender.send(job).is_ok())
}

/// Non-blocking send to shard 0 (used by the 1 Hz host sweep for `Job::Created`
/// so a temporarily full bounded blob channel never stalls the sweep thread).
fn try_send_shard0(job: Job) -> bool {
    writers()[0]
        .as_ref()
        .is_some_and(|sender| sender.try_send(job).is_ok())
}

/// Called once a second by the host's sweep: at most every 20 s, when the
/// title created pipelines the list lacks, the warm-skip manifest is dirty, or
/// entries were written since the last time, shard 0 appends to the list and
/// says the counts.
pub(crate) fn save_soon() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if now < LAST.load(Relaxed) + 20_000 {
        return;
    }
    let written = COUNTS.written.load(Relaxed);
    if !super::created::waiting()
        && !super::make::early_waiting()
        && !warm_map_dirty()
        && WRITTEN.load(Relaxed) == written
    {
        return;
    }
    if try_send_shard0(Job::Created) {
        LAST.store(now, Relaxed);
        WRITTEN.store(written, Relaxed);
    }
}

/// Maximum combined time [`end`] spends waiting for queued blob and
/// translated-shader writes during process exit, leaving room inside
/// `lifecycle::CLEANUP_DEADLINE` (5 s) for `save_warm_map`, `save_created`,
/// and the remaining exit steps.
const EXIT_FLUSH_BUDGET: Duration = Duration::from_secs(2);

/// At the end (`end_title`): waits up to [`EXIT_FLUSH_BUDGET`] across the
/// writers' queues and pending translated shader writes, persists the warm-skip
/// manifest, and says the counts.
pub(crate) fn end() {
    set_preload_priority(true);
    let began = Instant::now();
    while COUNTS.queue.load(Relaxed) > 0 && began.elapsed() < EXIT_FLUSH_BUDGET {
        std::thread::sleep(Duration::from_millis(10));
    }
    save_warm_map();
    let remaining = EXIT_FLUSH_BUDGET.saturating_sub(began.elapsed());
    crate::shader_cache::flush_writer_bounded(remaining);
    say("the end");
}

/// The counts' line, said `at` a save of the list, the end, or the
/// diagnostics report.
fn say(at: &str) {
    let refused = {
        let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        let n: u64 = refused.values().sum();
        let codes: Vec<String> = refused.iter().map(|(code, n)| format!("{n} with {:#x}", *code as u32)).collect();
        if codes.is_empty() { "0".to_owned() } else { format!("{n} ({})", codes.join(", ")) }
    };
    let by_kind = |timed: &[Timed; 3]| {
        KINDS
            .iter()
            .zip(timed)
            .map(|(kind, t)| format!("{kind} {}", t.text()))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let blob_mb = KINDS
        .iter()
        .zip(&COUNTS.blob_bytes)
        .map(|(kind, b)| format!("{kind} {:.0}", b.load(Relaxed) as f64 / 1e6))
        .collect::<Vec<_>>()
        .join("; ");
    let loaded: u64 = COUNTS.with_blob.iter().map(Timed::n).sum();
    let made: u64 = COUNTS.without.iter().map(Timed::n).sum();
    tracing::debug!(
        at,
        loaded_with_blob = loaded,
        made_without = made,
        no_entry = COUNTS.absent.load(Relaxed),
        damaged = COUNTS.damaged.load(Relaxed),
        refused = %refused,
        written = COUNTS.written.load(Relaxed),
        written_mb = format_args!("{:.1}", COUNTS.written_bytes.load(Relaxed) as f64 / 1e6),
        write_failed = COUNTS.write_failed.load(Relaxed),
        no_blob_from_host = COUNTS.blob_failed.load(Relaxed),
        queue_now = COUNTS.queue.load(Relaxed),
        queue_peak = COUNTS.queue_peak.load(Relaxed),
        writes = %COUNTS.write.text(),
        get_cached_blob = %COUNTS.get_blob.text(),
        reads = %COUNTS.read.text(),
        create_with_blob = %by_kind(&COUNTS.with_blob),
        create_without = %by_kind(&COUNTS.without),
        blob_mb = %blob_mb,
        "pipeline blobs since the start: pipelines created with their blob and made without one (no entry \
         on disk, a damaged entry, or a blob the host refused, by result code), entries written by the writer \
         shards and their MB, their queue now and at most, and the times: writes, GetCachedBlob, reads, creation \
         with a blob and without by kind, and the MB of the blobs created with by kind"
    );
}

/// The diagnostics report's line (`copystat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    say("the diagnostics report");
}

fn scan_blobs_into(dir: &Path, keys: &mut HashSet<[u8; 16]>) {
    for shard in 0..WRITER_SHARDS {
        let (entries, _) = load_pack_shard(dir, shard, false);
        for (k, _) in entries {
            keys.insert(k);
        }
    }
    for k in scan_loose_blob_dir(dir) {
        keys.insert(k);
    }
}

#[cfg(test)]
fn count_blobs_in_dir(dir: &Path) -> usize {
    let mut keys: HashSet<[u8; 16]> = HashSet::new();
    scan_blobs_into(dir, &mut keys);
    keys.len()
}

/// Snapshot of pipeline cache readiness for offline `victory shader-key --probe-cache`.
#[derive(Debug, Clone, Default)]
pub struct CacheProbe {
    pub driver_stamp_hex: String,
    pub driver_changed: bool,
    pub listed_total: usize,
    pub warm_count: usize,
    pub blob_count: usize,
}

fn format_hex32(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Checks if the persisted `driver-stamp.bin` in `pipelines_dir` differs from
/// `current_stamp`, without mutating any cache file.
fn probe_driver_changed_in(pipelines_dir: &Path, current_stamp: &[u8; 32]) -> bool {
    let mut saw_stamp = false;
    let mut any_match = false;
    let check = |dir: &Path, saw: &mut bool, matched: &mut bool| {
        if let Ok(bytes) = std::fs::read(dir.join(DRIVER_STAMP_FILE))
            && bytes.len() == DRIVER_STAMP_LEN
        {
            *saw = true;
            if bytes.as_slice() == current_stamp {
                *matched = true;
            }
        }
    };
    check(&pipelines_dir.join("blobs"), &mut saw_stamp, &mut any_match);
    if let Ok(read_dir) = std::fs::read_dir(pipelines_dir) {
        for entry in read_dir.flatten() {
            let name = entry.file_name();
            if name.to_str().is_some_and(|s| s.starts_with("blobs-windows-v1-"))
                && entry.path().is_dir()
            {
                check(&entry.path(), &mut saw_stamp, &mut any_match);
            }
        }
    }
    saw_stamp && !any_match
}

/// Counts valid records in `<pipelines_dir>/warm-map-<16hex>.bin` (falling
/// back to legacy `warm-map.bin`) whose header matches `expected_fp`.
fn probe_warm_map_count(pipelines_dir: &Path, expected_fp: &[u8; 32]) -> usize {
    let check = |path: PathBuf| -> Option<usize> {
        let bytes = std::fs::read(path).ok()?;
        if bytes.len() < WARM_MAP_HEADER || &bytes[..8] != WARM_MAP_TAG {
            return None;
        }
        if &bytes[8..WARM_MAP_HEADER] != expected_fp {
            return None;
        }
        Some((bytes.len() - WARM_MAP_HEADER) / WARM_MAP_REC_SIZE)
    };
    check(warm_map_identity_path(pipelines_dir, expected_fp))
        .or_else(|| check(pipelines_dir.join(WARM_MAP_FILE)))
        .unwrap_or(0)
}

/// Probes `<pipelines_dir>` for offline cache status without modifying files:
/// current adapter/driver stamp, whether the driver changed since the cached
/// blobs were built, listed pipeline count, valid warm-map entry count, and
/// total cached blob count.
pub fn probe_cache(pipelines_dir: &Path) -> CacheProbe {
    let listed_total = super::created::count_listed_records(pipelines_dir);
    let blob_count = count_blobs_in_cache(pipelines_dir);
    let stamp = crate::host::host().map(crate::host::Host::driver_stamp);
    let (driver_stamp_hex, driver_changed, warm_count) = match stamp {
        Some(s) => {
            let changed = probe_driver_changed_in(pipelines_dir, &s);
            let fp = warm_map_fingerprint();
            let warm = if changed {
                0
            } else {
                probe_warm_map_count(pipelines_dir, &fp)
            };
            (format_hex32(&s), changed, warm)
        }
        None => (String::new(), false, 0),
    };
    CacheProbe {
        driver_stamp_hex,
        driver_changed,
        listed_total,
        warm_count,
        blob_count,
    }
}

/// Counts valid cached pipeline blobs (union of pack `.idx` entries and legacy
/// loose files) under `pipelines_dir/blobs` and any scoped `blobs-windows-v1-*`
/// folders without touching global state. Used only by offline `victory shader-key`.
pub fn count_blobs_in_cache(pipelines_dir: &Path) -> usize {
    let mut keys: HashSet<[u8; 16]> = HashSet::new();
    let legacy = pipelines_dir.join("blobs");
    if legacy.is_dir() {
        scan_blobs_into(&legacy, &mut keys);
    }
    if let Ok(read_dir) = std::fs::read_dir(pipelines_dir) {
        for entry in read_dir.flatten() {
            let name = entry.file_name();
            if name.to_str().is_some_and(|s| s.starts_with("blobs-windows-v1-"))
                && entry.path().is_dir()
            {
                scan_blobs_into(&entry.path(), &mut keys);
            }
        }
    }
    keys.len()
}

/// Number of compiled pipeline blobs currently queued for background `.pak`
/// writer shards.
pub(crate) fn queued_writes() -> u64 {
    COUNTS.queue.load(Relaxed)
}

fn flush_writer_shards(deadline: Instant) {
    if let Some(shards) = WRITERS.get() {
        let mut barriers = Vec::with_capacity(WRITER_SHARDS);
        for sender in shards.iter().flatten() {
            let done = Arc::new((Mutex::new(false), Condvar::new()));
            if sender.send(Job::Flush(Arc::clone(&done))).is_ok() {
                barriers.push(done);
            }
        }
        for done in barriers {
            let (lock, cv) = &*done;
            let mut finished = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*finished {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                let (guard, timeout) = cv
                    .wait_timeout(finished, left)
                    .unwrap_or_else(|e| e.into_inner());
                finished = guard;
                if timeout.timed_out() {
                    break;
                }
            }
        }
    }
}

/// Sends a FIFO flush barrier to every sharded blob writer and waits (up to
/// 60 s) until all blobs queued *before* this call are written to disk, then
/// persists `warm-map.bin` and flushes the background shader cache writer.
/// Does not spin on concurrent writes enqueued afterwards and does not commit
/// `driver-stamp.bin` (safe for mid-preload `tier1_ready` checkpoints and
/// cancelled preloads).
pub(crate) fn flush_writers_barrier() {
    let deadline = Instant::now() + Duration::from_secs(60);
    flush_writer_shards(deadline);
    save_warm_map();
    crate::shader_cache::flush_writer();
}

/// Waits until all sharded blob writers have flushed every queued blob to disk
/// (up to 60 s), then persists the warm-skip manifest, commits the GPU driver
/// stamp, and flushes the background shader cache writer.
pub(crate) fn wait_for_writer_idle() {
    let deadline = Instant::now() + Duration::from_secs(60);
    flush_writer_shards(deadline);
    while COUNTS.queue.load(Relaxed) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    save_warm_map();
    commit_driver_stamp();
    crate::shader_cache::flush_writer();
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn unidentified_devices_do_not_retain_records_without_a_writer() {
        let record = Arc::new(vec![0; 4096]);
        for i in 0..256 {
            queue_in(None, key_for(i), record.clone(), false);
        }
        assert_eq!(Arc::strong_count(&record), 1);
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-blobs-{label}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            SEQ.fetch_add(1, Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn scratch_folders_made_at_once_on_many_threads_are_all_different() {
        const THREADS: usize = 16;
        for _ in 0..50 {
            let start = std::sync::Barrier::new(THREADS);
            let paths: Vec<PathBuf> = std::thread::scope(|s| {
                let made: Vec<_> = (0..THREADS)
                    .map(|_| {
                        s.spawn(|| {
                            start.wait();
                            unique_temp_dir("concurrent")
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
            assert_eq!(unique.len(), paths.len(), "two scratch folders got one name");
        }
    }

    fn key_for(seed: u32) -> [u8; 16] {
        let hash = blake3::hash(&seed.to_le_bytes());
        let mut out = [0u8; 16];
        out.copy_from_slice(&hash.as_bytes()[..16]);
        out
    }

    fn payload_for(seed: u32, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| ((i.wrapping_mul(31) ^ (seed as usize).wrapping_mul(17) ^ (i >> 5)) & 0xff) as u8)
            .collect()
    }

    #[test]
    fn name_formula_and_hex16_roundtrip() {
        let n1 = name("graphics", b"root", &[b"vs_dxil", b"ps_dxil"], "state");
        let n2 = name("graphics", b"root", &[b"vs_dxil", b"ps_dxil"], "state");
        assert_eq!(n1, n2);
        assert_eq!(n1.len(), 32);
        let parsed = parse_hex16(&n1).expect("valid 32-hex");
        assert_eq!(format_hex16(&parsed), n1);
        assert!(parse_hex16("short").is_none());
        assert!(parse_hex16("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz").is_none());
    }

    #[test]
    fn pack_write_and_overlapped_concurrent_reads() {
        let dir = unique_temp_dir("ov-rw");
        {
            let store = Arc::new(PackStore::open(dir.clone()));
            let mut writers: [PackShardWriter; WRITER_SHARDS] =
                std::array::from_fn(|s| PackShardWriter::new(&dir, s));

            let mut expected: Vec<([u8; 16], String, Vec<u8>)> = Vec::new();
            let mut per_shard: [Vec<PendingEntry>; WRITER_SHARDS] = std::array::from_fn(|_| Vec::new());
            for i in 0..64u32 {
                let key = key_for(i);
                let hex = format_hex16(&key);
                let blob = payload_for(i, 64 + (i as usize) * 521);
                let rec = build_record(&blob);
                per_shard[pack_shard(&key)].push(PendingEntry {
                    key,
                    record: rec,
                    replace: false,
                });
                expected.push((key, hex, blob));
            }
            for s in 0..WRITER_SHARDS {
                let (written, _) = writers[s]
                    .write_batch_to(&store, &per_shard[s])
                    .expect("write initial batch");
                assert_eq!(written as usize, per_shard[s].len());
            }

            // Force readers open on initial batch, then append 8 more records
            // to verify existing overlapped reader handles immediately see
            // newly appended bytes past the initial EOF.
            for (key, hex, blob) in &expected[..8] {
                let found = store.read_disk(key, hex);
                assert_eq!(found.blob_slice(), Some(blob.as_slice()));
            }
            for i in 64..72u32 {
                let key = key_for(i);
                let hex = format_hex16(&key);
                let blob = payload_for(i, 4096 + (i as usize) * 19);
                let entry = PendingEntry {
                    key,
                    record: build_record(&blob),
                    replace: false,
                };
                writers[pack_shard(&key)]
                    .write_batch_to(&store, &[entry])
                    .expect("append second batch");
                expected.push((key, hex, blob));
            }

            let expected = Arc::new(expected);
            std::thread::scope(|scope| {
                for tid in 0..8usize {
                    let store = Arc::clone(&store);
                    let expected = Arc::clone(&expected);
                    scope.spawn(move || {
                        for round in 0..4usize {
                            for idx in 0..expected.len() {
                                let (key, hex, blob) = &expected[(idx + tid * 7 + round * 3) % expected.len()];
                                let found = store.read_disk(key, hex);
                                assert_eq!(
                                    found.blob_slice(),
                                    Some(blob.as_slice()),
                                    "overlapped read mismatch for key {hex}"
                                );
                            }
                        }
                    });
                }
            });

            assert_eq!(count_blobs_in_dir(&dir), expected.len());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_reloads_and_recovers_from_torn_pak_and_idx_tails() {
        let dir = unique_temp_dir("torn-tail");
        let mut shard0_items: Vec<([u8; 16], String, Vec<u8>)> = Vec::new();
        {
            let store = PackStore::open(dir.clone());
            let mut writer = PackShardWriter::new(&dir, 0);
            let mut batch = Vec::new();
            let mut seed = 0u32;
            while batch.len() < 12 {
                let key = key_for(seed);
                seed += 1;
                if pack_shard(&key) != 0 {
                    continue;
                }
                let blob = payload_for(seed, 512 + batch.len() * 137);
                batch.push(PendingEntry {
                    key,
                    record: build_record(&blob),
                    replace: false,
                });
                shard0_items.push((key, format_hex16(&key), blob));
            }
            let (written, _) = writer.write_batch_to(&store, &batch).expect("write shard 0");
            assert_eq!(written, 12);
        }

        // Append torn garbage to `.pak` and both an out-of-bounds 32-byte record
        // plus a partial 13-byte torn record to `.idx`.
        let pak_path = dir.join("blobs-0.pak");
        let idx_path = dir.join("blobs-0.idx");
        let pak_len = std::fs::metadata(&pak_path).unwrap().len();
        {
            let mut pak = std::fs::OpenOptions::new().append(true).open(&pak_path).unwrap();
            pak.write_all(&[0xde; 19]).unwrap();
        }
        {
            let mut idx = std::fs::OpenOptions::new().append(true).open(&idx_path).unwrap();
            let fake_key = key_for(999_999);
            idx.write_all(&fake_key).unwrap();
            // Exactly the offset and size the next valid append will use.
            idx.write_all(&(pak_len + 19).to_le_bytes()).unwrap();
            idx.write_all(&2048u32.to_le_bytes()).unwrap();
            idx.write_all(&0u32.to_le_bytes()).unwrap();
            // Partial torn 13-byte tail:
            idx.write_all(&[0xab; 13]).unwrap();
        }

        // Reload must ignore both the out-of-bounds entry and the 13-byte tail.
        let extra_key;
        let extra_hex;
        let extra_blob;
        {
            let reloaded = PackStore::open(dir.clone());
            assert!(!reloaded.contains(&key_for(999_999)));
            for (key, hex, blob) in &shard0_items {
                assert_eq!(reloaded.read_disk(key, hex).blob_slice(), Some(blob.as_slice()));
            }
            // Append one more valid record; `ensure_open` must truncate the 13-byte
            // torn `.idx` tail so this new record stays 32-byte aligned on reload.
            let mut seed = 10_000u32;
            loop {
                let k = key_for(seed);
                seed += 1;
                if pack_shard(&k) == 0 {
                    extra_key = k;
                    break;
                }
            }
            extra_hex = format_hex16(&extra_key);
            extra_blob = payload_for(seed, 2048);
            let mut writer = PackShardWriter::new(&dir, 0);
            writer
                .write_batch_to(
                    &reloaded,
                    &[PendingEntry {
                        key: extra_key,
                        record: build_record(&extra_blob),
                        replace: false,
                    }],
                )
                .expect("append after torn tail recovery");
        }

        // Third open must see all 12 original entries + the newly appended entry.
        {
            let final_store = PackStore::open(dir.clone());
            assert!(!final_store.contains(&key_for(999_999)));
            for (key, hex, blob) in &shard0_items {
                assert_eq!(final_store.read_disk(key, hex).blob_slice(), Some(blob.as_slice()));
            }
            assert_eq!(
                final_store.read_disk(&extra_key, &extra_hex).blob_slice(),
                Some(extra_blob.as_slice())
            );
            assert_eq!(count_blobs_in_dir(&dir), shard0_items.len() + 1);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pack_replacement_and_loose_fallback_and_damage_eviction() {
        let dir = unique_temp_dir("loose-fallback");
        let loose_key = key_for(42);
        let loose_hex = format_hex16(&loose_key);
        let loose_blob = payload_for(42, 777);
        let loose_path = path_of(&dir, &loose_hex);
        std::fs::create_dir_all(loose_path.parent().unwrap()).unwrap();
        std::fs::write(&loose_path, build_record(&loose_blob).as_ref()).unwrap();

        let pack_key = key_for(100);
        let pack_hex = format_hex16(&pack_key);
        let pack_v1 = payload_for(100, 300);
        let pack_v2 = payload_for(101, 450);

        {
            let store = PackStore::open(dir.clone());
            assert!(store.contains(&loose_key));
            assert_eq!(store.read_disk(&loose_key, &loose_hex).blob_slice(), Some(loose_blob.as_slice()));

            // Write pack v1, then replace with v2 (append-only, last idx wins).
            let mut w = PackShardWriter::new(&dir, pack_shard(&pack_key));
            w.write_batch_to(
                &store,
                &[PendingEntry {
                    key: pack_key,
                    record: build_record(&pack_v1),
                    replace: false,
                }],
            )
            .unwrap();
            assert_eq!(store.read_disk(&pack_key, &pack_hex).blob_slice(), Some(pack_v1.as_slice()));

            w.write_batch_to(
                &store,
                &[PendingEntry {
                    key: pack_key,
                    record: build_record(&pack_v2),
                    replace: true,
                }],
            )
            .unwrap();
            assert_eq!(store.read_disk(&pack_key, &pack_hex).blob_slice(), Some(pack_v2.as_slice()));
            assert_eq!(count_blobs_in_dir(&dir), 2);

            // Corrupt loose file on disk and verify read detects damage and evicts it.
            let mut bad = std::fs::read(&loose_path).unwrap();
            let last = bad.len() - 1;
            bad[last] ^= 0xff;
            std::fs::write(&loose_path, &bad).unwrap();
            assert!(matches!(store.read_disk(&loose_key, &loose_hex), Found::Damaged));
            assert!(!store.has_loose_key(&loose_key));
        }

        // Reloading must preserve v2 as the active entry for `pack_key`.
        {
            let reloaded = PackStore::open(dir.clone());
            assert_eq!(reloaded.read_disk(&pack_key, &pack_hex).blob_slice(), Some(pack_v2.as_slice()));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn warm_map_separates_d16_from_promoted_depth() {
        let fingerprint = |on| {
            let mut h = blake3::Hasher::new();
            mix_depth_promotion(&mut h, on);
            h.finalize()
        };
        assert_ne!(fingerprint(true), fingerprint(false));
        assert!(affects_warm_manifest("XIAOHU_INTEL_DEPTH16_AS_32"));
        assert!(affects_warm_manifest("VICTORY_INTEL_DEPTH16_AS_32"));
    }

    #[test]
    fn warm_map_roundtrip_and_fingerprint_invalidation() {
        let dir = unique_temp_dir("warm-map");
        let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
        let path = dir.join(WARM_MAP_FILE);
        let fp1 = *blake3::hash(b"fingerprint-1").as_bytes();
        let fp2 = *blake3::hash(b"fingerprint-2").as_bytes();

        let map = WarmMap::load(path.clone(), fp1, true);
        assert!(!map.is_dirty());
        let pairs: Vec<([u8; 16], [u8; 16])> = (0..24u32).map(|i| (key_for(i), key_for(i + 1000))).collect();
        for &(pk, bk) in &pairs {
            map.note(pk, bk);
        }
        assert!(map.is_dirty());
        let saved = map.save().expect("save warm map");
        assert_eq!(saved, pairs.len());
        assert!(!map.is_dirty());

        // Matching fingerprint + unchanged driver reloads all entries.
        let reloaded = WarmMap::load(path.clone(), fp1, true);
        for &(pk, bk) in &pairs {
            assert_eq!(reloaded.lookup(&pk), Some(bk));
        }
        // Noting identical entries keeps dirty = false.
        for &(pk, bk) in &pairs {
            reloaded.note(pk, bk);
        }
        assert!(!reloaded.is_dirty());

        // Mismatched fingerprint discards cached entries.
        let wrong_fp = WarmMap::load(path.clone(), fp2, true);
        assert_eq!(wrong_fp.lookup(&pairs[0].0), None);

        // Driver-changed mode (`accept_existing = false`) discards cached entries.
        let driver_changed_map = WarmMap::load(path.clone(), fp1, false);
        assert_eq!(driver_changed_map.lookup(&pairs[0].0), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_identity_warm_maps_preserve_siblings_migrate_legacy_and_prune_oldest() {
        let dir = unique_temp_dir("warm-map-per-id");
        let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
        let fp_a = *blake3::hash(b"id-A").as_bytes();
        let fp_b = *blake3::hash(b"id-B").as_bytes();
        let (pk_a, bk_a) = (key_for(1), key_for(101));
        let (pk_b, bk_b) = (key_for(2), key_for(102));

        // Seed legacy warm-map.bin with identity A; load_for_dir reads it and marks dirty.
        let legacy = WarmMap::load(dir.join(WARM_MAP_FILE), fp_a, true);
        legacy.note(pk_a, bk_a);
        legacy.save().expect("save legacy");
        let migrated = WarmMap::load_for_dir(&dir, fp_a, true);
        assert_eq!(migrated.lookup(&pk_a), Some(bk_a));
        assert!(migrated.is_dirty(), "legacy load must mark dirty to write per-identity file");
        migrated.save().expect("save per-identity A");
        assert!(warm_map_identity_path(&dir, &fp_a).is_file());
        assert!(dir.join(WARM_MAP_FILE).is_file(), "legacy file is not clobbered");

        // Switch to identity B and back to A: both per-identity manifests stay intact.
        let map_b = WarmMap::load_for_dir(&dir, fp_b, true);
        assert_eq!(map_b.lookup(&pk_a), None);
        map_b.note(pk_b, bk_b);
        map_b.save().expect("save per-identity B");
        let back_to_a = WarmMap::load_for_dir(&dir, fp_a, true);
        assert_eq!(back_to_a.lookup(&pk_a), Some(bk_a));
        assert!(!back_to_a.is_dirty());
        assert_eq!(probe_warm_map_count(&dir, &fp_a), 1);
        assert_eq!(probe_warm_map_count(&dir, &fp_b), 1);

        // Saving > MAX_WARM_MAPS identities prunes excess per-identity files to MAX_WARM_MAPS.
        for i in 0..(MAX_WARM_MAPS + 4) {
            let fp = *blake3::hash(format!("prune-id-{i}").as_bytes()).as_bytes();
            let m = WarmMap::load_for_dir(&dir, fp, true);
            m.note(key_for(500 + i as u32), key_for(600 + i as u32));
            m.save().expect("save pruned");
        }
        let identity_files = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_str().is_some_and(is_identity_warm_map_name))
            .count();
        assert_eq!(identity_files, MAX_WARM_MAPS);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_module_is_identified_by_its_bytes() {
        // A replaced module with the same size and time must change this.
        let dir = unique_temp_dir("module-bytes");
        let path = dir.join("module.dll");
        std::fs::write(&path, b"abcd").unwrap();
        let first = module_bytes(&path).unwrap();
        let before = std::fs::metadata(&path).unwrap();
        std::fs::write(&path, b"abce").unwrap();
        // The point of the test: the bytes change, the size and the time do
        // not, so a path/size/mtime identity would not see it.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(before.modified().unwrap())
            .unwrap();
        let after = std::fs::metadata(&path).unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        let second = module_bytes(&path).unwrap();
        assert_ne!(first, second);
        std::fs::write(&path, b"abcd").unwrap();
        assert_eq!(first, module_bytes(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn warm_map_fingerprint_changes_when_d3d12_module_bytes_change() {
        let hash_with = |mods: &[&[u8]]| {
            let mut h = blake3::Hasher::new();
            h.update(WARM_MAP_TAG);
            mix_module_identities(&mut h, mods);
            *h.finalize().as_bytes()
        };
        let m1 = b"d3d12.dll: C:\\Windows\\System32\\d3d12.dll\x01aaaa";
        let m2 = b"D3D12Core.dll: E:\\D3D12\\D3D12Core.dll\x01bbbb";
        let m2_replaced = b"D3D12Core.dll: E:\\D3D12\\D3D12Core.dll\x01bbbc";
        let fp_a = hash_with(&[m1, m2]);
        let fp_b = hash_with(&[m1, m2_replaced]);
        assert_ne!(fp_a, fp_b);
        assert_eq!(fp_a, hash_with(&[m1, m2]));
    }

    /// The stall, stack-dump and watchdog switches only change what a run
    /// reports or whether the title's watchdog may end it, so turning one on
    /// for a diagnostic run must keep the normal run's warm-skip manifest
    /// (and its aliases) intact.
    #[test]
    fn diagnostic_switches_keep_the_warm_manifest() {
        for key in [
            "XIAOHU_STALL_S",
            "VICTORY_STALL_S",
            "XIAOHU_STACKS",
            "VICTORY_STACKS",
            "XIAOHU_STACKS_AT_KILL",
            "VICTORY_STACKS_AT_KILL",
            "XIAOHU_TITLE_WATCHDOG",
            "VICTORY_TITLE_WATCHDOG",
        ] {
            assert!(
                !xiaohu_shader::SWITCHES.contains(&key),
                "{key} must not be hashed into the shader build digest or warm manifest"
            );
        }
    }

    /// Midframe frame-generation pacing (`dlssfg::midframe_on`, present timing
    /// only) and the kept-mip ceiling (`mips`, residency cap only) never enter
    /// a pipeline's description or a shader's translation, so flipping either
    /// in either direction must keep the warm-skip manifest intact.
    #[test]
    fn midframe_pacing_and_kept_cap_switches_keep_the_warm_manifest() {
        for key in [
            "XIAOHU_FG_MIDPOINT_PACER",
            "VICTORY_FG_MIDPOINT_PACER",
            "XIAOHU_FG_MIDFRAME",
            "VICTORY_FG_MIDFRAME",
            "XIAOHU_KEPT_CAP_MB",
            "VICTORY_KEPT_CAP_MB",
            "XIAOHU_KEPT_MIPS_MB",
            "VICTORY_KEPT_MIPS_MB",
        ] {
            assert!(
                !xiaohu_shader::SWITCHES.contains(&key),
                "{key} must not be hashed into the shader build digest or warm manifest"
            );
        }
        // `warm_map_fingerprint()` uses an allowlist of shader/pipeline inputs
        // and does not scan arbitrary environment variables.
        let src = include_str!("blobs.rs");
        let fp_body = src
            .split_once("fn warm_map_fingerprint()")
            .and_then(|(_, rest)| rest.split_once("static WARM_MAP"))
            .map(|(body, _)| body)
            .expect("warm_map_fingerprint body");
        for needle in ["MIDPOINT_PACER", "MIDFRAME", "KEPT_CAP", "KEPT_MIPS", "env::vars"] {
            assert!(
                !fp_body.contains(needle),
                "warm_map_fingerprint must not depend on {needle}"
            );
        }
    }

    /// Host-runtime knobs (descriptor striping, copy memo, untouched-list
    /// skipping, and runtime-only perf/diagnostic switches) never reach a
    /// pipeline's description or a shader's translation, so flipping any of
    /// them keeps the warm-skip manifest intact. Shader-key switches
    /// (`XIAOHU_DIRECT_BINDINGS`, `XIAOHU_DXIL_OPT`) stay in the identity.
    #[test]
    fn changing_runtime_knobs_reuses_the_warm_manifest() {
        const RUNTIME_KNOBS: &[&str] = &[
            "DESCRIPTOR_STRIPES",
            "COPY_MEMO",
            "OPT_SKIP_UNTOUCHED_LISTS",
            "DIRECT_BINDINGS_FAST",
            "COMPUTE_SPEC",
            "SCOPED_BARRIERS",
            "POOL_PACK",
            "SMALL_TEX_ALIGN",
            "ALIAS_SHARE_NARROW",
            "BUF_COMMIT_POOL",
            "ALLOC_OFF_FRAME",
            "VRAM_WATERMARKS",
            "FG_COMPACT",
            "KEEP_EMPTY_TEX_HEAPS",
            "SAMPLER_SANITIZE",
            "HITCH_EXPLAIN",
            "GAME_CLOCK_LOG",
            "TIMER_CARRY",
            "SHORT_STEPS",
            "BG_COMMIT",
            "FRAME_RATE",
        ];
        let src = include_str!("blobs.rs");
        let fp_body = src
            .split_once("fn warm_map_fingerprint()")
            .and_then(|(_, rest)| rest.split_once("static WARM_MAP"))
            .map(|(body, _)| body)
            .expect("warm_map_fingerprint body");
        assert!(!fp_body.contains("env::vars"), "warm_map_fingerprint must stay an explicit allowlist");
        for stem in RUNTIME_KNOBS {
            assert!(
                !fp_body.contains(stem),
                "warm_map_fingerprint must not depend on runtime-only knob {stem}"
            );
            for prefix in ["XIAOHU_", "VICTORY_"] {
                let key = format!("{prefix}{stem}");
                assert!(
                    !xiaohu_shader::SWITCHES.contains(&key.as_str()),
                    "{key} is runtime-only and must not be hashed into shader build digest or warm manifest"
                );
            }
        }
        for required in [
            "XIAOHU_DIRECT_BINDINGS",
            "VICTORY_DIRECT_BINDINGS",
            "XIAOHU_DXIL_OPT",
            "VICTORY_DXIL_OPT",
        ] {
            assert!(
                xiaohu_shader::SWITCHES.contains(&required),
                "{required} reaches shader translation and must stay in the manifest identity"
            );
        }
    }

    /// Settings-menu start options (overlay, display mode, HDR, DLSS preset,
    /// stretch, M&K, DualSense, haptics, performance preset) reach no title
    /// pipeline's description or shader translation, so changing one keeps
    /// `warm-map.bin` intact on the next start. Shader-replacement and HW RT
    /// switches stay in the warm-manifest identity.
    #[test]
    fn settings_menu_start_options_keep_the_warm_manifest() {
        let src = include_str!("blobs.rs");
        let fp_body = src
            .split_once("fn warm_map_fingerprint()")
            .and_then(|(_, rest)| rest.split_once("static WARM_MAP"))
            .map(|(body, _)| body)
            .expect("warm_map_fingerprint body");
        assert!(!fp_body.contains("env::vars"), "warm_map_fingerprint must stay an explicit allowlist");
        for key in [
            "XIAOHU_PERF_OVERLAY",
            "VICTORY_PANEL",
            "XIAOHU_FPS_LINE",
            "VICTORY_FPS_LINE",
            "XIAOHU_PANEL_SCALE",
            "XIAOHU_PANEL_CORNER",
            "XIAOHU_PANEL_OPACITY",
            "XIAOHU_PANEL_COLOR",
            "XIAOHU_PANEL_SMALL_DETAIL",
            "XIAOHU_NO_ADVISOR",
            "XIAOHU_STRETCH",
            "XIAOHU_DISPLAY_MODE",
            "VICTORY_DISPLAY_MODE",
            "XIAOHU_HDR",
            "XIAOHU_HDR_MAX_NITS",
            "XIAOHU_HDR_PAPER_WHITE",
            "XIAOHU_DLSS_PRESET",
            "VICTORY_DLSS_PRESET",
            "XIAOHU_PERFORMANCE_PRESET",
            "VICTORY_MNK",
            "XIAOHU_MNK_PRESET",
            "VICTORY_DS5_ICONS",
            "VICTORY_DS5_TRIGGERS",
            "XIAOHU_DS_TRIGGERS",
            "XIAOHU_DS_TRIGGER_STRENGTH",
            "XIAOHU_DS_LIGHTBAR",
            "XIAOHU_DS_HAPTICS",
            "XIAOHU_HAPTICS_GAIN_DB",
            "XIAOHU_OPT_COPY_BATCH",
            "XIAOHU_OPT_VIEW_MIRROR",
            "XIAOHU_OPT_LIST_REUSE",
            "XIAOHU_OPT_RELEASE_HELD",
            "XIAOHU_OPT_FENCE_WAIT",
            "XIAOHU_FAST_HEAP_TABLES",
            "XIAOHU_OWNED_COPY_STATS",
            "XIAOHU_OWNED_SLAB_SMALL_BINS",
            "VICTORY_OWNED_SLAB_SMALL_BINS",
            "XIAOHU_DEDUP_READABLE",
            "VICTORY_DEDUP_READABLE",
            "XIAOHU_NARROW_BUFFERS",
            "VICTORY_NARROW_BUFFERS",
            "XIAOHU_NARROW_OWNEDSLAB",
            "VICTORY_NARROW_OWNEDSLAB",
            "XIAOHU_BATCH_COPY_BARRIERS",
            "VICTORY_BATCH_COPY_BARRIERS",
            "XIAOHU_SESSION_WATCH",
            "XIAOHU_RESIDENCY_PRIORITY",
            "XIAOHU_RESIDENCY_ALIAS_POOL",
            "XIAOHU_VRAM_RESERVE",
            "VICTORY_VRAM_RESERVE",
            "XIAOHU_TITLE_MEMORY",
            "XIAOHU_SKIP_INTRO",
            "VICTORY_SKIP_INTRO",
            "XIAOHU_GAME_LANGUAGE",
            "VICTORY_GAME_LANGUAGE",
            "XIAOHU_LOAD_TIP",
            "VICTORY_LOAD_TIP",
            "XIAOHU_SKIP_BINK",
            "XIAOHU_PAGER_WARM_POOL",
            "XIAOHU_MESH_WARM_HOLD",
            "VICTORY_MESH_WARM_HOLD",
            "XIAOHU_DLSS_PRECREATE",
            "VICTORY_DLSS_PRECREATE",
            "XIAOHU_SCRATCH_PREWARM",
            "VICTORY_SCRATCH_PREWARM",
            "XIAOHU_CMD_PREWARM",
            "VICTORY_CMD_PREWARM",
            "XIAOHU_MESH_WARM_EARLY",
            "VICTORY_MESH_WARM_EARLY",
            "XIAOHU_HELPER_PREWARM",
            "VICTORY_HELPER_PREWARM",
            "XIAOHU_WARM_MAP_CARRY",
            "VICTORY_WARM_MAP_CARRY",
            "XIAOHU_SHADER_DIGEST_KEEP",
            "VICTORY_SHADER_DIGEST_KEEP",
            "XIAOHU_ARCHIVE_PRECOMPILE",
            "VICTORY_ARCHIVE_PRECOMPILE",
            "XIAOHU_FIRST_START",
            "VICTORY_FIRST_START",
            "XIAOHU_REFLEX_SLEEP",
            "VICTORY_REFLEX_SLEEP",
            "XIAOHU_REFLEX_MIN_QUEUE",
            "VICTORY_REFLEX_MIN_QUEUE",
            "XIAOHU_FRAME_PACER",
            "VICTORY_FRAME_PACER",
            "XIAOHU_FRAME_WAITABLE_TIMER",
            "VICTORY_FRAME_WAITABLE_TIMER",
            "XIAOHU_ONE_QUEUE",
            "XIAOHU_ASYNC_COMPUTE",
            "XIAOHU_TITLE_ASYNC_COMPUTE",
            "XIAOHU_LANES",
            "VICTORY_LANES",
            "XIAOHU_QUEUE_BESIDE",
            "VICTORY_QUEUE_BESIDE",
            "XIAOHU_NATIVE_COMPUTE_QUEUE",
            "VICTORY_NATIVE_COMPUTE_QUEUE",
        ] {
            assert!(!affects_warm_manifest(key), "{key} must keep the warm manifest");
            assert!(!fp_body.contains(key), "warm_map_fingerprint must not read {key}");
        }
        for key in ["XIAOHU_SHADER_REPLACE", "XIAOHU_HW_RT", "VICTORY_HW_RT"] {
            assert!(affects_warm_manifest(key), "{key} must remain in the warm manifest identity");
        }
    }

    /// The switch changes the names of nearly all pipelines: a list of ready ones made without
    /// it must not pass for one made with it.
    #[test]
    fn the_static_scratch_switch_is_part_of_the_warm_manifest() {
        for key in ["XIAOHU_STATIC_SCRATCH_SRV", "VICTORY_STATIC_SCRATCH_SRV"] {
            assert!(affects_warm_manifest(key), "{key}");
        }
        let with = |on: Option<bool>| {
            let mut h = blake3::Hasher::new();
            h.update(b"what else there is");
            if let Some(on) = on {
                mix_static_scratch(&mut h, on);
            }
            *h.finalize().as_bytes()
        };
        assert_eq!(with(Some(false)), with(None), "off, the fingerprint stays as it was");
        assert_ne!(with(Some(true)), with(None));
        let src = include_str!("blobs.rs");
        let fp_body = src
            .split_once("fn warm_map_fingerprint()")
            .and_then(|(_, rest)| rest.split_once("static WARM_MAP"))
            .map(|(body, _)| body)
            .expect("warm_map_fingerprint body");
        assert!(fp_body.contains("mix_static_scratch(&mut h, super::host::static_scratch_srv())"));
    }

    #[test]
    fn retired_float_switches_preserve_the_warm_manifest() {
        for key in [
            "XIAOHU_IEEE_MUL",
            "Xiaohu_Ieee_Mul",
            "XIAOHU_IEEE_MUL_KEEP",
            "VICTORY_IEEE_MUL",
            "VICTORY_IEEE_MUL_KEEP",
        ] {
            assert!(
                !affects_warm_manifest(key),
                "{key} must keep the warm manifest"
            );
        }
        for retired in ["XIAOHU_IEEE_MUL", "XIAOHU_IEEE_MUL_KEEP"] {
            assert!(
                !xiaohu_shader::SWITCHES.contains(&retired),
                "{retired} is a translator switch again"
            );
        }
        assert!(
            !affects_warm_manifest("XIAOHU_IEEE_MUL_2"),
            "unknown unrelated env vars stay out of allowlist warm manifest"
        );
    }

    #[test]
    fn writer_channel_bound_scales_with_ram() {
        let gib = 1u64 << 30;
        assert_eq!(resolve_writer_channel_bound(Some(16 * gib)), 64);
        assert_eq!(resolve_writer_channel_bound(Some(19 * gib)), 64);
        assert_eq!(resolve_writer_channel_bound(Some(20 * gib)), 256);
        assert_eq!(resolve_writer_channel_bound(Some(32 * gib)), 256);
        assert_eq!(resolve_writer_channel_bound(Some(43 * gib)), 256);
        assert_eq!(resolve_writer_channel_bound(None), 256);
        assert_eq!(resolve_writer_channel_bound(Some(0)), 256);
        assert_eq!(resolve_writer_channel_bound(Some(44 * gib)), 512);
        assert_eq!(resolve_writer_channel_bound(Some(64 * gib)), 512);
    }

    #[test]
    fn native_windows_scope_dir_isolates_adapter_driver_and_pix() {
        let root = Path::new("cache-root");
        let base = WindowsIdentity {
            adapter: [0xA1; 32],
            driver: 0x0001_0002_0003_0004,
            pix: false,
        };
        let d_base = native_windows_dir(root, base);
        let d_adapter = native_windows_dir(root, WindowsIdentity { adapter: [0xB2; 32], ..base });
        let d_driver = native_windows_dir(root, WindowsIdentity { driver: base.driver + 1, ..base });
        let d_pix = native_windows_dir(root, WindowsIdentity { pix: true, ..base });
        assert_ne!(d_base, d_adapter);
        assert_ne!(d_base, d_driver);
        assert_ne!(d_base, d_pix);
        assert!(d_base.file_name().unwrap().to_str().unwrap().ends_with("-0001000200030004-plain"));
        assert!(d_pix.file_name().unwrap().to_str().unwrap().ends_with("-0001000200030004-pix"));
    }

    #[test]
    fn adopt_legacy_blobs_renames_matching_or_unstamped_and_preserves_mismatched() {
        // 1) Matching driver-stamp.bin: legacy `blobs/` is renamed to scoped target.
        let root = unique_temp_dir("adopt-match");
        let stamp_a = [0x11u8; DRIVER_STAMP_LEN];
        let stamp_b = [0x22u8; DRIVER_STAMP_LEN];
        let legacy = root.join("blobs");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join(DRIVER_STAMP_FILE), stamp_a).unwrap();
        let key = key_for(7);
        let hex = format_hex16(&key);
        let loose = path_of(&legacy, &hex);
        std::fs::create_dir_all(loose.parent().unwrap()).unwrap();
        std::fs::write(&loose, build_record(&payload_for(7, 256)).as_ref()).unwrap();

        let id_a = WindowsIdentity { adapter: [0xA1; 32], driver: 10, pix: false };
        let target_a = native_windows_dir(&root, id_a);
        let chosen = adopt_legacy_entries_dir(&root, &target_a, false, Some(stamp_a));
        assert_eq!(chosen, target_a);
        assert!(!legacy.exists());
        assert!(path_of(&target_a, &hex).is_file());
        assert_eq!(count_blobs_in_cache(&root), 1);
        let _ = std::fs::remove_dir_all(&root);

        // 2) Mismatched driver-stamp.bin: legacy `blobs/` is left intact for rollbacks.
        let root2 = unique_temp_dir("adopt-mismatch");
        let legacy2 = root2.join("blobs");
        std::fs::create_dir_all(&legacy2).unwrap();
        std::fs::write(legacy2.join(DRIVER_STAMP_FILE), stamp_a).unwrap();
        let target_b = native_windows_dir(&root2, WindowsIdentity { driver: 20, ..id_a });
        let chosen2 = adopt_legacy_entries_dir(&root2, &target_b, false, Some(stamp_b));
        assert_eq!(chosen2, target_b);
        assert!(legacy2.is_dir(), "mismatched legacy folder must stay intact");
        assert!(!target_b.exists());
        let _ = std::fs::remove_dir_all(&root2);

        // 3) Unstamped legacy `blobs/` (pre-stamp cache): adopted cleanly.
        let root3 = unique_temp_dir("adopt-unstamped");
        let legacy3 = root3.join("blobs");
        std::fs::create_dir_all(&legacy3).unwrap();
        let target_c = native_windows_dir(&root3, id_a);
        let chosen3 = adopt_legacy_entries_dir(&root3, &target_c, false, Some(stamp_a));
        assert_eq!(chosen3, target_c);
        assert!(target_c.is_dir());
        assert!(!legacy3.exists());
        let _ = std::fs::remove_dir_all(&root3);
    }

    #[test]
    fn the_same_card_in_another_slot_keeps_its_blobs() {
        let root = unique_temp_dir("same-card");
        let stamp = [0x11u8; DRIVER_STAMP_LEN];
        let here = WindowsIdentity { adapter: [0xA1; 32], driver: 10, pix: false };
        let target = native_windows_dir(&root, here);
        let make = |identity: WindowsIdentity, stamp: Option<[u8; 32]>, idx_len: usize| {
            let dir = native_windows_dir(&root, identity);
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(stamp) = stamp {
                std::fs::write(dir.join(DRIVER_STAMP_FILE), stamp).unwrap();
            }
            std::fs::write(dir.join("blobs-0.idx"), vec![0u8; idx_len]).unwrap();
            dir
        };
        // Not taken: another model or driver by the stamp, no stamp, another
        // driver or capture mode by the name.
        make(WindowsIdentity { adapter: [0xB1; 32], ..here }, Some([0x22; DRIVER_STAMP_LEN]), 900);
        make(WindowsIdentity { adapter: [0xB2; 32], ..here }, None, 900);
        make(WindowsIdentity { adapter: [0xB3; 32], driver: 11, ..here }, Some(stamp), 900);
        make(WindowsIdentity { adapter: [0xB4; 32], pix: true, ..here }, Some(stamp), 900);
        assert_eq!(same_card_entries_dir(&root, &target, &stamp), None);

        // The fullest of those that match.
        make(WindowsIdentity { adapter: [0xC1; 32], ..here }, Some(stamp), 40);
        let fullest = make(WindowsIdentity { adapter: [0xC2; 32], ..here }, Some(stamp), 400);
        assert_eq!(same_card_entries_dir(&root, &target, &stamp), Some(fullest));

        // A folder of this place's own is always the one used.
        std::fs::create_dir_all(&target).unwrap();
        assert_eq!(same_card_entries_dir(&root, &target, &stamp), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_blobs_of_drivers_long_unused_are_removed() {
        let root = unique_temp_dir("old-drivers");
        let (now, theirs) = ([0x11u8; DRIVER_STAMP_LEN], [0x22u8; DRIVER_STAMP_LEN]);
        let make = |driver: u64, stamp: [u8; 32]| {
            let dir = native_windows_dir(&root, WindowsIdentity { adapter: [0xA1; 32], driver, pix: false });
            let loose = path_of(&dir, &format_hex16(&key_for(1)));
            std::fs::create_dir_all(loose.parent().unwrap()).unwrap();
            std::fs::write(&loose, build_record(&payload_for(1, 64)).as_ref()).unwrap();
            std::fs::write(dir.join(DRIVER_STAMP_FILE), stamp).unwrap();
            std::fs::write(dir.join("blobs-0.pak"), [1u8; 100]).unwrap();
            std::fs::write(dir.join("blobs-0.idx"), [1u8; 40]).unwrap();
            dir
        };
        let own = make(1, now);
        let same_card = make(2, now);
        let old = make(3, theirs);
        let with_more = make(4, theirs);
        std::fs::write(with_more.join("notes.txt"), b"not ours").unwrap();
        let other = root.join("blobs");
        std::fs::create_dir_all(&other).unwrap();

        // Written to today: a driver just updated may be gone back from.
        let today = std::time::SystemTime::now();
        assert_eq!(clean_old_drivers(&root, &own, &now, today), (0, 0));
        assert!(old.join("blobs-0.pak").is_file());

        // Nothing new to write for a month, but started with today: kept.
        for file in ["blobs-0.pak", "blobs-0.idx"] {
            let file = std::fs::OpenOptions::new().write(true).open(old.join(file)).unwrap();
            file.set_modified(today - 2 * OLD_DRIVER_AGE).unwrap();
        }
        assert_eq!(clean_old_drivers(&root, &own, &now, today), (0, 0));
        assert!(old.join("blobs-0.idx").is_file());

        // Another copy of the game reads them: nothing goes, not the index either.
        let later = today + OLD_DRIVER_AGE + Duration::from_secs(60);
        let open = [&old, &with_more].map(|dir| open_pak_reader(&dir.join("blobs-0.pak")).unwrap());
        assert_eq!(clean_old_drivers(&root, &own, &now, later), (0, 0));
        assert!(old.join("blobs-0.idx").is_file());
        drop(open);

        let (folders, bytes) = clean_old_drivers(&root, &own, &now, later);
        assert_eq!(folders, 1);
        assert_eq!(bytes, 2 * (100 + 40 + (HEADER as u64 + 64)));
        assert!(!old.exists());
        assert!(own.join("blobs-0.pak").is_file() && same_card.join("blobs-0.pak").is_file());
        assert!(other.is_dir());
        assert!(with_more.join("notes.txt").is_file(), "a file that is not ours stays");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_module_is_known_by_its_bytes_in_any_folder() {
        let root = unique_temp_dir("module-identity");
        let (old, new) = (root.join("v1"), root.join("v2"));
        for dir in [&old, &new] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("D3D12Core.dll"), b"the same module").unwrap();
        }
        let (old, new) = (old.join("D3D12Core.dll"), new.join("D3D12Core.dll"));
        assert_eq!(module_file_identity(&old), module_file_identity(&new));
        std::fs::write(&new, b"another module!").unwrap();
        assert_ne!(module_file_identity(&old), module_file_identity(&new));
        // One that cannot be read says which it is.
        let (a, b) = (root.join("a.dll"), root.join("b.dll"));
        assert_ne!(module_file_identity(&a), module_file_identity(&b));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pipeline_blobs_switch_turns_off_only_on_zero_or_off() {
        assert!(blobs_switch(None));
        assert!(blobs_switch(Some("1")));
        assert!(blobs_switch(Some("")));
        assert!(!blobs_switch(Some("0")));
        assert!(!blobs_switch(Some(" 0 ")));
        assert!(!blobs_switch(Some("OFF")));
    }

    /// The only user of [`in_play`] among the tests, so no other test writes
    /// these counters.
    #[test]
    fn in_play_splits_creations_from_their_blob_and_compiled() {
        let (before_from_blob, before_compiled) = in_play_counts();

        in_play(|| true, || note_created(false, Duration::from_millis(3)));
        in_play(|| true, || note_created(true, Duration::from_millis(2)));

        let (from_blob, compiled) = in_play_counts();
        assert_eq!(compiled.n, before_compiled.n + 1);
        assert_eq!(from_blob.n, before_from_blob.n + 1);
        assert!(compiled.total_ms >= before_compiled.total_ms + 3.0);
        assert!(from_blob.total_ms >= before_from_blob.total_ms + 2.0);

        // Nobody waited for it: not counted, inside `in_play` or outside.
        in_play(|| false, || note_created(true, Duration::from_millis(5)));
        note_created(true, Duration::from_millis(5));
        note_created(false, Duration::from_millis(5));
        assert_eq!(in_play_counts(), (from_blob, compiled));

        // A title thread started waiting while the creation was under way (a
        // worker in the driver's call): asked after it, so counted.
        let waited = std::cell::Cell::new(false);
        in_play(
            || waited.get(),
            || {
                note_created(true, Duration::from_millis(1));
                waited.set(true);
            },
        );
        let (after_from_blob, after_compiled) = in_play_counts();
        assert_eq!(after_from_blob.n, from_blob.n + 1);
        assert_eq!(after_compiled.n, compiled.n);
    }

    #[test]
    fn name_prefix_and_finish_name_key_match_name_identically() {
        let root = b"serialized-root-signature-bytes";
        let vs = b"dxil-vertex-bytecode-payload-0123456789";
        let ps = b"dxil-pixel-bytecode-payload-abcdef";
        let gs = b"dxil-rect-gs-payload";
        for (kind, code, states) in [
            ("compute", vec![vs.as_slice()], vec![""]),
            ("graphics", vec![vs.as_slice(), ps.as_slice()], vec!["state-a", "state-b", "state-b quad mask"]),
            ("mesh triangles", vec![vs.as_slice(), ps.as_slice()], vec!["mesh-state-1", "mesh-state-2"]),
            ("graphics rectangles", vec![vs.as_slice(), ps.as_slice(), gs.as_slice()], vec!["rect-state"]),
        ] {
            let prefix = name_prefix(kind, root, &code);
            for state in states {
                let expected = name(kind, root, &code, state);
                let fast_key = finish_name_key(prefix.clone(), state);
                assert_eq!(format_hex16(&fast_key), expected);
                assert_eq!(parse_hex16(&expected), Some(fast_key));
                assert_eq!(name_key(kind, root, &code, state), fast_key);
            }
        }
    }

    #[test]
    fn creation_failure_preserves_healthy_errors_and_recognizes_confirmed_removal() {
        use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};

        let healthy = creation_failure(E_INVALIDARG.into(), || Ok(()));
        assert_eq!(healthy.code(), E_INVALIDARG);
        assert!(!device_lost(healthy.code()));

        let hung = creation_failure(E_FAIL.into(), || Err(DXGI_ERROR_DEVICE_HUNG.into()));
        assert_eq!(hung.code(), DXGI_ERROR_DEVICE_HUNG);

        let generic = creation_failure(E_INVALIDARG.into(), || Err(E_FAIL.into()));
        assert_eq!(generic.code(), E_INVALIDARG);
        assert!(!device_lost(generic.code()));

        let removed = creation_failure(DXGI_ERROR_DEVICE_REMOVED.into(), || {
            panic!("explicit device removal needs no follow-up query")
        });
        assert_eq!(removed.code(), DXGI_ERROR_DEVICE_REMOVED);
    }

    #[test]
    fn device_loss_does_not_retry_a_cached_pso() {
        use std::cell::RefCell;

        let blob_a = b"cached-pso-blob-a";
        let record_a = build_record(blob_a);
        let key = key_for(0x4682);
        for code in [
            DXGI_ERROR_DEVICE_REMOVED,
            DXGI_ERROR_DEVICE_RESET,
            DXGI_ERROR_DEVICE_HUNG,
            DXGI_ERROR_DRIVER_INTERNAL_ERROR,
        ] {
            let calls = RefCell::new(Vec::new());
            let persisted = RefCell::new(false);
            let result = pipeline_inner(
                Some(key),
                "graphics",
                || Found::Disk(record_a.to_vec()),
                |cached| -> windows::core::Result<()> {
                    calls.borrow_mut().push(cached.is_some());
                    Err(code.into())
                },
                |_, _, _| {
                    *persisted.borrow_mut() = true;
                    panic!("a failed PSO has no blob to persist");
                },
            );
            assert_eq!(result.unwrap_err().code(), code);
            assert!(!*persisted.borrow());
            assert_eq!(calls.into_inner(), [true], "cached vs fresh attempts for {code:?}");
        }
    }

    /// A compiler crash the AMD guard caught parks its thread inside the
    /// creation. A twin (the same blob) must be refused, not wait for ever.
    #[test]
    fn a_creation_whose_thread_is_parked_refuses_its_twins() {
        use std::sync::mpsc::channel;

        let key = key_for(0x4690);
        let make = move |create: &dyn Fn() -> windows::core::Result<u32>| {
            pipeline_inner(Some(key), "graphics", || Found::Absent, |_| create(), |_, _, _| {})
                .map_err(|e| e.code())
        };
        let (inside, is_inside) = channel::<u32>();
        let (release, released) = channel::<()>();
        let parked = std::thread::spawn(move || {
            make(&|| {
                inside.send(crate::host::thread_id()).unwrap();
                released.recv().unwrap();
                Ok(1)
            })
        });
        let owner = is_inside.recv().unwrap();

        let (done, twin) = channel();
        std::thread::spawn(move || done.send(make(&|| Ok(2))).unwrap());
        assert!(twin.recv_timeout(Duration::from_millis(100)).is_err(), "it waits while the first is made");
        // Another thread's crash is not this creation's.
        abandon_flights_of(u32::MAX);
        assert!(twin.recv_timeout(Duration::from_millis(100)).is_err());

        abandon_flights_of(owner);
        let refused = twin.recv_timeout(Duration::from_secs(10)).expect("the twin is let go");
        assert_eq!(refused, Err(TWIN_LOST));
        // One that asks later is not made either: the driver would crash again.
        assert_eq!(make(&|| Ok(3)), Err(TWIN_LOST));

        // (A parked thread never gets here; the test's own ends cleanly.)
        release.send(()).unwrap();
        assert_eq!(parked.join().unwrap(), Ok(1));
        assert_eq!(make(&|| Ok(4)), Ok(4));
    }

    pub(in crate::pipeline) fn reset_after_cached_creation() -> windows::core::Result<()> {
        use windows::Win32::Foundation::E_INVALIDARG;

        let blob_a = b"cached-pso-blob-reset";
        let record_a = build_record(blob_a);
        let key = key_for(0x4683);
        pipeline_inner(
            Some(key),
            "graphics",
            || Found::Disk(record_a.to_vec()),
            |cached| -> windows::core::Result<()> {
                assert_eq!(cached, Some(blob_a.as_slice()), "must not retry on the reset device");
                Err(creation_failure(E_INVALIDARG.into(), || Err(DXGI_ERROR_DEVICE_RESET.into())))
            },
            |_, _, _| panic!("a failed PSO has no blob to persist"),
        )
    }

    #[test]
    fn cached_oom_on_a_healthy_device_retries_without_the_blob() {
        use std::cell::RefCell;
        use windows::Win32::Foundation::E_OUTOFMEMORY;

        let blob_a = b"cached-pso-blob-oom-a";
        let record_a = build_record(blob_a);
        let key = key_for(0x4684);
        let calls = RefCell::new(Vec::new());
        let saved = RefCell::new(None);
        let result = pipeline_inner(
            Some(key),
            "graphics",
            || Found::Disk(record_a.to_vec()),
            |cached| {
                calls.borrow_mut().push(cached.is_some());
                if cached.is_some() {
                    return Err(creation_failure(E_OUTOFMEMORY.into(), || Ok(())));
                }
                Ok(7u32)
            },
            |val, saved_key, replace| {
                *saved.borrow_mut() = Some((*val, saved_key, replace));
            },
        );
        assert_eq!(calls.into_inner(), [true, false]);
        assert_eq!(result.unwrap(), 7);
        assert_eq!(saved.into_inner(), Some((7, key, true)));
    }

    #[test]
    fn names_are_carried_only_where_a_list_keeps_the_shaders() {
        assert!(carry_wanted(true, || true));
        assert!(!carry_wanted(true, || false), "each name would be translated during the load");
        assert!(!carry_wanted(false, || unreachable!("no list is read for a switch that is off")));
        let src = include_str!("blobs.rs");
        let body = src
            .split_once("\nfn warm_map()")
            .and_then(|(_, rest)| rest.split_once("\n}"))
            .map(|(body, _)| body)
            .expect("warm_map body");
        let at = |what: &str| body.find(what).unwrap_or_else(|| panic!("no `{what}` in warm_map"));
        assert!(at("warm_map_fingerprint()") < at("carry_wanted("), "the device comes first");
    }

    #[test]
    fn warm_map_carry_picks_newest_previous_as_hint_without_trusting_stale_blobs() {
        let dir = unique_temp_dir("warm-map-carry");
        let _space_bypass = crate::cache_space::bypass_for_test_dir(&dir);
        let fp_old = *blake3::hash(b"build-old").as_bytes();
        let fp_prev = *blake3::hash(b"build-prev").as_bytes();
        let fp_new = *blake3::hash(b"build-new").as_bytes();
        let fp_corrupt = *blake3::hash(b"build-corrupt").as_bytes();
        let fp_empty = *blake3::hash(b"build-empty").as_bytes();

        let (pk_old, bk_old) = (key_for(11), key_for(111));
        let (pk_keep, bk_keep) = (key_for(12), key_for(112));
        let (pk_changed, bk_changed_old) = (key_for(13), key_for(113));

        let m_old = WarmMap::load_for_dir(&dir, fp_old, true);
        m_old.note(pk_old, bk_old);
        m_old.save().expect("save old warm map");
        let old_path = warm_map_identity_path(&dir, &fp_old);

        let m_prev = WarmMap::load_for_dir(&dir, fp_prev, true);
        m_prev.note(pk_keep, bk_keep);
        m_prev.note(pk_changed, bk_changed_old);
        m_prev.save().expect("save prev warm map");
        let prev_path = warm_map_identity_path(&dir, &fp_prev);

        // Even newer corrupt and header-only manifests must be skipped cleanly.
        let corrupt_path = warm_map_identity_path(&dir, &fp_corrupt);
        std::fs::write(&corrupt_path, [b'B'; WARM_MAP_HEADER + WARM_MAP_REC_SIZE]).unwrap();
        let empty_path = warm_map_identity_path(&dir, &fp_empty);
        let mut empty_hdr = Vec::with_capacity(WARM_MAP_HEADER);
        empty_hdr.extend_from_slice(WARM_MAP_TAG);
        empty_hdr.extend_from_slice(&fp_empty);
        std::fs::write(&empty_path, &empty_hdr).unwrap();

        let base_time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let set_mtime = |p: &Path, secs: u64| {
            std::fs::OpenOptions::new()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(base_time + Duration::from_secs(secs))
                .unwrap();
        };
        set_mtime(&old_path, 10);
        set_mtime(&prev_path, 20);
        set_mtime(&corrupt_path, 30);
        set_mtime(&empty_path, 40);

        // Switch OFF: no carry hints, empty active map.
        let (wm_off, carry_off) = WarmMap::load_for_dir_with_carry(&dir, fp_new, true, false);
        assert!(carry_off.is_none());
        assert_eq!(wm_off.lookup(&pk_keep), None);

        // Driver changed (accept_existing=false): no carry hints even when switch is ON.
        let (wm_drv, carry_drv) = WarmMap::load_for_dir_with_carry(&dir, fp_new, false, true);
        assert!(carry_drv.is_none());
        assert_eq!(wm_drv.lookup(&pk_keep), None);

        // Switch ON + current map missing + driver unchanged: carries newest valid prev as hints.
        let (wm_new, carry_new) = WarmMap::load_for_dir_with_carry(&dir, fp_new, true, true);
        let hints = carry_new.expect("expected carry hints from newest valid previous warm map");
        assert_eq!(hints.source, prev_path);
        assert_eq!(hints.keys.len(), 2);
        assert!(hints.keys.contains(&pk_keep));
        assert!(hints.keys.contains(&pk_changed));
        assert!(!hints.keys.contains(&pk_old));
        // Critical safety invariant: active map starts EMPTY (stale blob keys never trusted).
        assert_eq!(wm_new.lookup(&pk_keep), None);
        assert_eq!(wm_new.lookup(&pk_changed), None);
        assert!(!wm_new.is_dirty());

        // Simulate content-keyed re-resolution: pk_keep hits blobs-*.pak, pk_changed misses.
        wm_new.note(pk_keep, bk_keep);
        assert_eq!(wm_new.lookup(&pk_keep), Some(bk_keep));
        assert_eq!(wm_new.lookup(&pk_changed), None);
        wm_new.save().expect("save verified new warm map");

        // Next start with fp_new finds its own warm map directly and does NOT carry over.
        let (wm_reload, carry_reload) = WarmMap::load_for_dir_with_carry(&dir, fp_new, true, true);
        assert!(carry_reload.is_none());
        assert_eq!(wm_reload.lookup(&pk_keep), Some(bk_keep));
        assert_eq!(wm_reload.lookup(&pk_changed), None);

        // Reusing the already-newest warm-map must not dirty its mtime; loading
        // an older one refreshes its mtime so pruning order stays accurate.
        let new_path = warm_map_identity_path(&dir, &fp_new);
        set_mtime(&new_path, 50);
        let newest_before = std::fs::metadata(&new_path).unwrap().modified().unwrap();
        let _ = WarmMap::load_for_dir_with_carry(&dir, fp_new, true, false);
        assert_eq!(std::fs::metadata(&new_path).unwrap().modified().unwrap(), newest_before);
        let old_before = std::fs::metadata(&old_path).unwrap().modified().unwrap();
        let _ = WarmMap::load_for_dir_with_carry(&dir, fp_old, true, false);
        assert!(std::fs::metadata(&old_path).unwrap().modified().unwrap() > old_before);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_panic_ends_the_blob_only_mode() {
        let caught = std::panic::catch_unwind(|| {
            run_with_mode(true, true, true, true, || -> u32 { panic!("a translation that fails (test)") })
        });
        assert!(caught.is_err());
        assert!(!is_warming());
        // The next pipeline of this thread is compiled, not refused for its missing blob.
        let made = pipeline_inner(Some(key_for(0x5503)), "compute", || Found::Absent, |_| Ok(7u32), |_, _, _| {});
        assert_eq!(made.unwrap(), 7);
    }

    #[test]
    fn a_parked_worker_leaves_nothing_running() {
        use xiaohu_core::host_call::{HOST_CALLS, HostCall};
        use xiaohu_core::pipeline_in_flight::{IN_FLIGHT, Kind};
        let (said, parked) = std::sync::mpsc::channel();
        let (go, gone) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let me = crate::host::thread_id();
            // Never dropped, as those of a thread parked in the driver.
            std::mem::forget(xiaohu_core::host_call::enter(HostCall::CreatePipelineState));
            std::mem::forget(IN_FLIGHT.enter(me, Kind::Pipeline, &[], 1));
            std::mem::forget(call(CALL_MAKE, &key_for(0x5504)));
            said.send(me).unwrap();
            let _ = gone.recv();
        });
        let owner = parked.recv().unwrap();
        let shown = || {
            let mut n = 0;
            IN_FLIGHT.for_each_active(|e| n += usize::from(e.thread_id == owner));
            n += HOST_CALLS.snapshot(None).iter().filter(|c| c.0 == owner).count();
            n + usize::from(removal_note().contains(&format!("on thread {owner}")))
        };
        assert_eq!(shown(), 3);
        thread_parked(owner);
        assert_eq!(shown(), 0);
        drop(go);
        worker.join().unwrap();
    }

    /// Its twin queued the blob between the look on disk and the claim.
    #[test]
    fn a_blob_a_twin_queued_counts_as_one_from_disk() {
        let key = key_for(0x5505);
        let record = build_record(b"queued-by-a-twin");
        queued_shard(&key).write().unwrap().insert(key, (record, 0));
        let (made, outcome) = run_with_mode(false, false, false, false, || {
            pipeline_inner(
                Some(key),
                "graphics",
                || Found::Absent,
                |cached| Ok(cached.map(<[u8]>::to_vec)),
                |_, _, _| panic!("it is there already"),
            )
        });
        queued_shard(&key).write().unwrap().remove(&key);
        assert_eq!(made.unwrap().as_deref(), Some(&b"queued-by-a-twin"[..]));
        assert!(outcome.from_blob && !outcome.passed);
    }

    #[test]
    fn blob_only_mode_resolves_hits_and_skips_cold_compile_on_miss() {
        use std::cell::RefCell;
        use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};

        let blob_a = b"carried-pso-blob-hit";
        let record_a = build_record(blob_a);
        let key_hit = key_for(0x5501);
        let key_miss = key_for(0x5502);

        // 1) Content-keyed hit: loads from blob, sets from_blob=true, never calls create(None).
        let calls_hit = RefCell::new(Vec::new());
        let persisted_hit = RefCell::new(false);
        let (res_hit, out_hit) = run_with_mode(false, true, true, true, || {
            pipeline_inner(
                Some(key_hit),
                "graphics",
                || Found::Disk(record_a.to_vec()),
                |cached| {
                    calls_hit.borrow_mut().push(cached.is_some());
                    assert_eq!(cached, Some(blob_a.as_slice()));
                    Ok(42u32)
                },
                |_, _, _| *persisted_hit.borrow_mut() = true,
            )
        });
        assert_eq!(res_hit.unwrap(), 42);
        assert_eq!(calls_hit.into_inner(), [true]);
        assert!(!*persisted_hit.borrow());
        assert!(out_hit.from_blob);
        assert!(!out_hit.blob_missed);
        assert!(!out_hit.passed);

        // 2) Content-keyed miss (DXIL changed): aborts cleanly without invoking cold compile.
        let calls_miss = RefCell::new(Vec::new());
        let persisted_miss = RefCell::new(false);
        let (res_miss, out_miss) = run_with_mode(false, true, true, true, || {
            pipeline_inner(
                Some(key_miss),
                "graphics",
                || Found::Absent,
                |cached| -> windows::core::Result<u32> {
                    calls_miss.borrow_mut().push(cached.is_some());
                    Ok(99)
                },
                |_, _, _| *persisted_miss.borrow_mut() = true,
            )
        });
        assert_eq!(res_miss.unwrap_err().code(), E_ABORT);
        assert!(calls_miss.into_inner().is_empty(), "blob_only miss must never call create()");
        assert!(!*persisted_miss.borrow());
        assert!(out_miss.blob_missed);
        assert!(!out_miss.from_blob);
        assert!(!out_miss.passed);

        // 3) Driver refusal of cached blob: aborts cleanly without cold compile fallback.
        let calls_refuse = RefCell::new(Vec::new());
        let (res_refuse, out_refuse) = run_with_mode(false, true, true, true, || {
            pipeline_inner(
                Some(key_hit),
                "graphics",
                || Found::Disk(record_a.to_vec()),
                |cached| -> windows::core::Result<u32> {
                    calls_refuse.borrow_mut().push(cached.is_some());
                    Err(creation_failure(E_INVALIDARG.into(), || Ok(())))
                },
                |_, _, _| panic!("refused blob_only must not persist"),
            )
        });
        assert_eq!(res_refuse.unwrap_err().code(), E_ABORT);
        assert_eq!(calls_refuse.into_inner(), [true], "must not retry create(None)");
        assert!(out_refuse.blob_missed);
        assert!(!out_refuse.from_blob);
    }

    #[test]
    fn scoped_warm_sources_digest_tracks_translator_descriptor_and_lock_closure_only() {
        let legacy_paths: HashSet<&str> = PIPELINE_SOURCES.iter().map(|&(p, _)| p).collect();
        let scoped_paths: HashSet<&str> = SCOPED_PIPELINE_SOURCES.iter().map(|&(p, _)| p).collect();
        assert!(
            scoped_paths.is_subset(&legacy_paths),
            "every scoped source must also exist in PIPELINE_SOURCES"
        );
        for required in ["pipeline/samplers.rs", "sampler.rs"] {
            assert!(
                scoped_paths.contains(required),
                "static-sampler root-sig source `{required}` must be in SCOPED_PIPELINE_SOURCES"
            );
        }
        for excluded in [
            "draw.rs",
            "rt.rs",
            "resource.rs",
            "indirect.rs",
            "descriptor/stage.rs",
            "pipeline/make.rs",
            "pipeline/blobs.rs",
            "pipeline/first_use.rs",
            "pipeline/permits.rs",
            "pipeline/hitch_detail.rs",
        ] {
            assert!(
                !scoped_paths.contains(excluded),
                "runtime-only module `{excluded}` must not enter SCOPED_PIPELINE_SOURCES"
            );
        }

        let lock_a = [0x10u8; 32];
        let lock_b = [0x20u8; 32];
        let base_shader = ["fn emit() {}"];
        let edit_shader = ["fn emit() { /* changed dxil */ }"];
        let base_pipe = [("pipeline/host.rs", "fn root() {}")];
        let edit_pipe = [("pipeline/host.rs", "fn root() { /* changed root */ }")];

        let base = compute_scoped_warm_sources_digest(
            &base_shader,
            &base_pipe,
            &lock_a,
            "rustc 1.98.0",
            "diagnostics=0;target=x86_64;profile=release;opt-level=3;target-features=",
        );
        // Any translator source edit changes the key.
        assert_ne!(
            base,
            compute_scoped_warm_sources_digest(
                &edit_shader,
                &base_pipe,
                &lock_a,
                "rustc 1.98.0",
                "diagnostics=0;target=x86_64;profile=release;opt-level=3;target-features=",
            )
        );
        // Any descriptor-affecting pipeline source edit changes the key.
        assert_ne!(
            base,
            compute_scoped_warm_sources_digest(
                &base_shader,
                &edit_pipe,
                &lock_a,
                "rustc 1.98.0",
                "diagnostics=0;target=x86_64;profile=release;opt-level=3;target-features=",
            )
        );
        // Any xiaohu-shader Cargo.lock dependency closure change changes the key.
        assert_ne!(
            base,
            compute_scoped_warm_sources_digest(
                &base_shader,
                &base_pipe,
                &lock_b,
                "rustc 1.98.0",
                "diagnostics=0;target=x86_64;profile=release;opt-level=3;target-features=",
            )
        );
        // Toolchain / diagnostics build-config change changes the key.
        assert_ne!(
            base,
            compute_scoped_warm_sources_digest(
                &base_shader,
                &base_pipe,
                &lock_a,
                "rustc 1.99.0",
                "diagnostics=0;target=x86_64;profile=release;opt-level=3;target-features=",
            )
        );
        assert_ne!(
            base,
            compute_scoped_warm_sources_digest(
                &base_shader,
                &base_pipe,
                &lock_a,
                "rustc 1.98.0",
                "diagnostics=1;target=x86_64;profile=release;opt-level=3;target-features=",
            )
        );
        // Live scoped build config omits rustflags path hash and unrelated features.
        assert!(!SCOPED_BUILD_CONFIG.contains("rustflags="));
        assert!(!SCOPED_BUILD_CONFIG.contains("aftermath"));
        assert!(SCOPED_BUILD_CONFIG.contains("diagnostics="));
    }

    /// Drift guard for `XIAOHU_CACHE_KEY_SCOPED`: `PIPELINE_SOURCES` is kept
    /// complete by `tests/pipeline_sources.rs`; every entry of it must be either
    /// in the scoped key or excluded with a reason, so a new or split-out source
    /// never silently drops out of the scoped warm-manifest key.
    #[test]
    fn scoped_pipeline_sources_classify_every_pipeline_source() {
        let scoped: HashSet<&str> = SCOPED_PIPELINE_SOURCES.iter().map(|&(p, _)| p).collect();
        let excluded: HashSet<&str> = SCOPED_EXCLUDED.iter().map(|&(p, _)| p).collect();
        assert_eq!(scoped.len(), SCOPED_PIPELINE_SOURCES.len(), "duplicate in SCOPED_PIPELINE_SOURCES");
        assert_eq!(excluded.len(), SCOPED_EXCLUDED.len(), "duplicate in SCOPED_EXCLUDED");
        for &(path, why) in SCOPED_EXCLUDED {
            assert!(!why.trim().is_empty(), "{path}: no reason given");
            assert!(!scoped.contains(path), "{path}: both scoped and excluded");
        }
        let all: HashSet<&str> = PIPELINE_SOURCES.iter().map(|&(p, _)| p).collect();
        let mut unclassified: Vec<&str> = all
            .iter()
            .copied()
            .filter(|p| !scoped.contains(p) && !excluded.contains(p))
            .collect();
        unclassified.sort_unstable();
        assert!(
            unclassified.is_empty(),
            "pipeline sources neither in SCOPED_PIPELINE_SOURCES nor in SCOPED_EXCLUDED: {unclassified:?}"
        );
        let mut stale: Vec<&str> = excluded.iter().copied().filter(|p| !all.contains(p)).collect();
        stale.sort_unstable();
        assert!(stale.is_empty(), "SCOPED_EXCLUDED names files not in PIPELINE_SOURCES: {stale:?}");
        // Scoped entries embed the same bytes as the legacy list.
        let legacy: HashMap<&str, &str> = PIPELINE_SOURCES.iter().copied().collect();
        for &(path, text) in SCOPED_PIPELINE_SOURCES {
            assert_eq!(legacy.get(path).copied(), Some(text), "{path}: scoped and legacy bytes differ");
        }
    }

    /// `BLOB_KEY_FORMAT_TAG` stands in for this file's source in the scoped
    /// key: a change to how blob keys are framed must bump the tag, or warm
    /// maps of the old framing would still point at old blobs on disk (stale
    /// warm-skips, then compile hitches at first use).
    #[test]
    fn blob_key_framing_is_pinned() {
        let key = name_key("graphics", b"root", &[b"vs", b"ps"], "state");
        assert_eq!(
            (format_hex16(&key).as_str(), BLOB_KEY_FORMAT_TAG),
            ("9402d2bc73e94e1548e2a550a55f878f", b"xiaohu-blob-key-v1".as_slice()),
            "blob key framing changed: bump BLOB_KEY_FORMAT_TAG and update this pin"
        );
    }

    #[cfg(windows)]
    #[test]
    fn pak_writer_allows_concurrent_readers_and_blocks_second_writer() {
        let dir = unique_temp_dir("pak-share");
        let pak_path = dir.join("blobs-0.pak");
        std::fs::write(&pak_path, b"seed").unwrap();

        // 1. Reader opened first, writer opened second -> allowed, and a second
        //    writer is refused with ERROR_SHARING_VIOLATION (32).
        {
            let _reader = open_pak_reader(&pak_path).expect("reader opens first");
            let _writer = open_pak_writer(&pak_path).expect("writer opens alongside reader");
            let second = open_pak_writer(&pak_path).expect_err("second writer must be refused");
            assert_eq!(second.raw_os_error(), Some(32));
            let _reader2 = open_pak_reader(&pak_path).expect("second reader opens alongside writer");
        }

        // 2. Writer opened first, reader opened second -> allowed, second writer refused.
        {
            let _writer = open_pak_writer(&pak_path).expect("writer opens first");
            let _reader = open_pak_reader(&pak_path).expect("reader opens alongside writer");
            let second = open_pak_writer(&pak_path).expect_err("second writer must be refused");
            assert_eq!(second.raw_os_error(), Some(32));
        }

        // 3. Empty/corrupt idx/pak and failed write_atomic degrade cleanly without leftovers.
        std::fs::write(dir.join("blobs-0.pak"), b"").unwrap();
        std::fs::write(dir.join("blobs-0.idx"), b"BAD").unwrap();
        let store = PackStore::open(dir.clone());
        assert!(!store.contains(&key_for(1)));

        let blocked = dir.join("blocked-warm-map.bin");
        std::fs::create_dir(&blocked).unwrap();
        assert!(write_atomic(&blocked, b"data").is_err());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
