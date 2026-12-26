//! Archive-backed pipeline precompilation (`XIAOHU_ARCHIVE_PRECOMPILE`,
//! default OFF).
//!
//! On a fresh install or cleared cache (`created-pipelines.bin` /
//! `created-shaders.bin` absent) or after a partial earlier run, startup
//! warmup (`make::listed`) and offline `preload` normally have no saved
//! pipeline catalog to build from until the title creates its pipelines on
//! the fly (and creates ~23,500 world mesh pipelines only ~23 s before world
//! entry).
//!
//! When `XIAOHU_ARCHIVE_PRECOMPILE=1` (or `=<path>`):
//! - Loads a compact, deduplicated recipe table (`XHARC001`, shipped at
//!   `shaders/archive-pipelines.bin` or supplied explicitly). Recipes contain
//!   **only** 8-byte BLAKE3 shader container hashes and standard D3D12
//!   `GraphicsState` subobjects (zero shader code, zero game paths/names).
//! - Memory-maps the title's own `shaders.rpf` read-only (via [`super::catalog::Catalog`])
//!   and inflates **only** the DXBC shader containers whose BLAKE3 short hash
//!   is needed by the selected Tier-1/first-use/common recipes (with a
//!   read-only fallback scan of title binaries for the few embedded DXBC
//!   containers not stored in `shaders.rpf`).
//! - Inserts each resolved container into `SHADERS` (by full BLAKE3) and each
//!   reconstructed `Pending` pipeline (plus its quad-mask variant when listed)
//!   into `SHARED` under the exact same pipeline key `make::key_of` computes
//!   at runtime, so when the title later calls `CreatePipelineState`, it links
//!   to the already-precompiled host pipeline in O(1) without stalling play.
//!
//! When `XIAOHU_ARCHIVE_PRECOMPILE` is off (default), `shaders/archive-pipelines.bin`
//! is never decompressed, `shaders.rpf` is never opened, and zero heap memory
//! is allocated.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once, OnceLock};

use crate::perf_flags::ArchivePrecompileMode;

use super::Shader;
use super::catalog::Catalog;
use super::created::{self, Listed, STAGES, ShaderList};

const MAGIC: &[u8; 8] = b"XHARC001";
const NO_STATE: u32 = u32::MAX;
/// Maximum accepted uncompressed recipe payload (64 MiB guard against corrupt files).
const MAX_UNCOMPRESSED_RECIPES: usize = 64 << 20;
/// Maximum single inflated DXBC container accepted from the shader archive (16 MiB).
const MAX_CONTAINER_BYTES: usize = 16 << 20;
/// Archive entry tag preceding `(stored_len, inflated_len, raw_deflate_bytes)`.
const ARCHIVE_CONTAINER_TAG: [u8; 4] = [0xe7, 0xdc, 0x0d, 0x00];
/// Relative path for an external override of the shipped archive recipe table.
const ARCHIVE_RECIPES_REL: &str = "shaders/archive-pipelines.bin";
/// Title binaries that embed the small set of DXBC shaders not inside `shaders.rpf`.
const EMBEDDED_BINARIES: [&str; 2] = [
    "game_scarlett_master.exe",
    "amd_fidelityfx_upscaler_xbox.dll",
];

const BUILTIN_ARCHIVE_RECIPES: &[u8] =
    include_bytes!("../../../../shaders/archive-pipelines.bin");

static GAME_DIR: OnceLock<PathBuf> = OnceLock::new();
static LOGGED_SUMMARY: Once = Once::new();

/// Registers the active title directory so archive-backed precompile can locate
/// `shaders.rpf` without re-reading configuration files.
pub fn set_game_dir(dir: PathBuf) {
    if dir.is_dir() {
        let _ = GAME_DIR.set(dir);
    }
}

/// The directory given to [`set_game_dir`].
pub(super) fn given_game_dir() -> Option<&'static PathBuf> {
    GAME_DIR.get()
}

/// Resolves the title directory containing `shaders.rpf`.
pub(super) fn resolve_game_dir() -> Option<PathBuf> {
    if let Some(dir) = GAME_DIR.get()
        && dir.join("shaders.rpf").is_file()
    {
        return Some(dir.clone());
    }
    for var in ["XIAOHU_GAME_DIR", "VICTORY_GAME_DIR"] {
        if let Some(val) = std::env::var_os(var).filter(|s| !s.is_empty()) {
            let p = PathBuf::from(val);
            if p.join("shaders.rpf").is_file() {
                return Some(p);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && dir.join("shaders.rpf").is_file()
    {
        return Some(dir.to_path_buf());
    }
    if let Ok(cwd) = std::env::current_dir()
        && cwd.join("shaders.rpf").is_file()
    {
        return Some(cwd);
    }
    None
}

/// One archive pipeline recipe referencing interned shader hashes and an
/// optional interned `GraphicsState` subobject slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ArchiveRecipe {
    /// `(stage_id in 0..STAGES.len(), index into ArchiveRecipes::hashes)`.
    pub(super) stages: Vec<(u8, u32)>,
    /// `None` for compute pipelines, `Some(idx)` into `ArchiveRecipes::states`.
    pub(super) state_idx: Option<u32>,
}

/// Decoded `XHARC001` recipe table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ArchiveRecipes {
    pub(super) source: &'static str,
    pub(super) hashes: Vec<u64>,
    pub(super) states: Vec<Vec<u8>>,
    pub(super) recipes: Vec<ArchiveRecipe>,
}

impl ArchiveRecipes {
    /// Constructs a zero-copy [`Listed`] view of recipe `idx` so callers can
    /// reuse `created::GraphicsStates`, `Listed::key_with`, and Tier-1 rules
    /// byte-for-byte identically to `created-pipelines.bin`.
    pub(super) fn listed(&self, idx: usize) -> Option<Listed<'_>> {
        let rec = self.recipes.get(idx)?;
        let mut shaders = ShaderList::new();
        for &(stage_id, hash_idx) in &rec.stages {
            let stage = *STAGES.get(usize::from(stage_id))?;
            let short = *self.hashes.get(hash_idx as usize)?;
            shaders.push((stage, short));
        }
        let state = match rec.state_idx {
            Some(sidx) => Some(self.states.get(sidx as usize)?.as_slice()),
            None => None,
        };
        Some(Listed::from_archive_parts(shaders, state))
    }
}

/// Export summary returned by [`export_archive_recipes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArchiveExportStats {
    pub recipes: usize,
    pub states: usize,
    pub shaders: usize,
    pub raw_bytes: usize,
    pub compressed_bytes: usize,
}

/// Per-run archive precompile summary emitted once via INFO log.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ArchiveRunStats {
    pub(super) source: &'static str,
    pub(super) recipes_total: u64,
    pub(super) recipes_missing_catalog: u64,
    pub(super) recipes_selected: u64,
    pub(super) quad_variants: u64,
    pub(super) shaders_wanted: u64,
    pub(super) shaders_from_rpf: u64,
    pub(super) shaders_from_bins: u64,
    pub(super) shaders_missing: u64,
    pub(super) queued: u64,
    pub(super) scan_ms: u64,
}

/// Logs the single per-run INFO proof line for `XIAOHU_ARCHIVE_PRECOMPILE`.
pub(super) fn log_once(stats: &ArchiveRunStats) {
    LOGGED_SUMMARY.call_once(|| {
        tracing::info!(
            source = stats.source,
            recipes_total = stats.recipes_total,
            recipes_missing_catalog = stats.recipes_missing_catalog,
            recipes_selected = stats.recipes_selected,
            quad_variants = stats.quad_variants,
            shaders_wanted = stats.shaders_wanted,
            shaders_from_rpf = stats.shaders_from_rpf,
            shaders_from_bins = stats.shaders_from_bins,
            shaders_missing = stats.shaders_missing,
            queued = stats.queued,
            scan_ms = stats.scan_ms,
            "pipelines (XIAOHU_ARCHIVE_PRECOMPILE): archive-backed precompile summary"
        );
    });
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Option<u32> {
    let end = pos.checked_add(4)?;
    let val = u32::from_le_bytes(buf.get(*pos..end)?.try_into().ok()?);
    *pos = end;
    Some(val)
}

fn read_u64(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let end = pos.checked_add(8)?;
    let val = u64::from_le_bytes(buf.get(*pos..end)?.try_into().ok()?);
    *pos = end;
    Some(val)
}

fn read_u8(buf: &[u8], pos: &mut usize) -> Option<u8> {
    let val = *buf.get(*pos)?;
    *pos += 1;
    Some(val)
}

/// Encodes deduplicated recipe data into a zlib-compressed `XHARC001` blob.
pub(super) fn encode_recipes(
    hashes: &[u64],
    states: &[Vec<u8>],
    recipes: &[ArchiveRecipe],
) -> Result<Vec<u8>, String> {
    let mut raw = Vec::with_capacity(
        12 + hashes.len() * 8
            + states.iter().map(|s| 4 + s.len()).sum::<usize>()
            + recipes.len() * 16,
    );
    raw.extend_from_slice(&(u32::try_from(hashes.len()).map_err(|_| "too many shader hashes")?).to_le_bytes());
    for &h in hashes {
        raw.extend_from_slice(&h.to_le_bytes());
    }
    raw.extend_from_slice(&(u32::try_from(states.len()).map_err(|_| "too many graphics states")?).to_le_bytes());
    for s in states {
        let slen = u32::try_from(s.len()).map_err(|_| "graphics state too large")?;
        raw.extend_from_slice(&slen.to_le_bytes());
        raw.extend_from_slice(s);
    }
    raw.extend_from_slice(&(u32::try_from(recipes.len()).map_err(|_| "too many recipes")?).to_le_bytes());
    for r in recipes {
        let sc = u8::try_from(r.stages.len()).map_err(|_| "too many stages in recipe")?;
        raw.push(sc);
        for &(stage_id, hash_idx) in &r.stages {
            raw.push(stage_id);
            raw.extend_from_slice(&hash_idx.to_le_bytes());
        }
        raw.extend_from_slice(&r.state_idx.unwrap_or(NO_STATE).to_le_bytes());
    }

    let raw_len = u32::try_from(raw.len()).map_err(|_| "uncompressed recipe payload exceeds u32")?;
    let mut packed_buf = vec![0u8; zlib_rs::compress_bound(raw.len())];
    let (packed, rc) = zlib_rs::compress_slice(&mut packed_buf, &raw, zlib_rs::DeflateConfig::new(9));
    if rc != zlib_rs::ReturnCode::Ok {
        return Err(format!("zlib compress failed: {rc:?}"));
    }
    let mut out = Vec::with_capacity(12 + packed.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&raw_len.to_le_bytes());
    out.extend_from_slice(packed);
    Ok(out)
}

/// Decodes and validates a zlib-compressed `XHARC001` recipe blob.
pub(super) fn decode_recipes(bytes: &[u8], source: &'static str) -> Result<ArchiveRecipes, String> {
    if bytes.len() < 12 || &bytes[..8] != MAGIC {
        return Err("invalid archive recipe header".to_owned());
    }
    let raw_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    if raw_len == 0 || raw_len > MAX_UNCOMPRESSED_RECIPES {
        return Err(format!("invalid archive recipe payload size: {raw_len}"));
    }
    let mut raw = vec![0u8; raw_len];
    let mut inf = zlib_rs::Inflate::new(true, 15);
    let status = inf
        .decompress(&bytes[12..], &mut raw, zlib_rs::InflateFlush::Finish)
        .map_err(|e| format!("archive recipe inflate error: {e:?}"))?;
    if status != zlib_rs::Status::StreamEnd || inf.total_out() as usize != raw_len {
        return Err(format!(
            "archive recipe inflate incomplete: status={status:?} got={} want={raw_len}",
            inf.total_out()
        ));
    }

    let mut pos = 0usize;
    let hash_count = read_u32(&raw, &mut pos).ok_or("truncated hash count")? as usize;
    if hash_count > raw.len() / 8 {
        return Err("invalid hash count".to_owned());
    }
    let mut hashes = Vec::with_capacity(hash_count);
    for _ in 0..hash_count {
        hashes.push(read_u64(&raw, &mut pos).ok_or("truncated hash table")?);
    }

    let state_count = read_u32(&raw, &mut pos).ok_or("truncated state count")? as usize;
    if state_count > raw.len() / 4 {
        return Err("invalid state count".to_owned());
    }
    let mut states = Vec::with_capacity(state_count);
    for _ in 0..state_count {
        let slen = read_u32(&raw, &mut pos).ok_or("truncated state length")? as usize;
        let end = pos.checked_add(slen).ok_or("state slice overflow")?;
        let slice = raw.get(pos..end).ok_or("truncated state bytes")?;
        if !created::validate_state_bytes(slice) {
            return Err("malformed graphics state subobject stream".to_owned());
        }
        states.push(slice.to_vec());
        pos = end;
    }

    let recipe_count = read_u32(&raw, &mut pos).ok_or("truncated recipe count")? as usize;
    if recipe_count > raw.len() / 5 {
        return Err("invalid recipe count".to_owned());
    }
    let mut recipes = Vec::with_capacity(recipe_count);
    for _ in 0..recipe_count {
        let sc = usize::from(read_u8(&raw, &mut pos).ok_or("truncated recipe stage count")?);
        if sc == 0 || sc > STAGES.len() {
            return Err(format!("invalid stage count {sc}"));
        }
        let mut stages = Vec::with_capacity(sc);
        for _ in 0..sc {
            let stage_id = read_u8(&raw, &mut pos).ok_or("truncated stage id")?;
            if usize::from(stage_id) >= STAGES.len() {
                return Err(format!("invalid stage id {stage_id}"));
            }
            let hash_idx = read_u32(&raw, &mut pos).ok_or("truncated hash index")?;
            if hash_idx as usize >= hash_count {
                return Err(format!("hash index {hash_idx} out of bounds ({hash_count})"));
            }
            stages.push((stage_id, hash_idx));
        }
        let raw_sidx = read_u32(&raw, &mut pos).ok_or("truncated state index")?;
        let state_idx = if raw_sidx == NO_STATE {
            None
        } else if (raw_sidx as usize) < state_count {
            Some(raw_sidx)
        } else {
            return Err(format!("state index {raw_sidx} out of bounds ({state_count})"));
        };
        recipes.push(ArchiveRecipe { stages, state_idx });
    }
    if pos != raw.len() {
        return Err(format!("trailing bytes in archive recipe table: {}", raw.len() - pos));
    }

    Ok(ArchiveRecipes {
        source,
        hashes,
        states,
        recipes,
    })
}

fn find_external_recipes_file() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(ARCHIVE_RECIPES_REL));
        candidates.push(dir.join("archive-pipelines.bin"));
        if let Some(p1) = dir.parent() {
            candidates.push(p1.join(ARCHIVE_RECIPES_REL));
            if let Some(p2) = p1.parent() {
                candidates.push(p2.join(ARCHIVE_RECIPES_REL));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(ARCHIVE_RECIPES_REL));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Loads the archive pipeline recipe table when `XIAOHU_ARCHIVE_PRECOMPILE` is
/// (or `XIAOHU_FIRST_START`) is enabled. Returns `None` when off (zero
/// decompression, zero allocations).
pub(super) fn load_recipes() -> Option<ArchiveRecipes> {
    match crate::perf_flags::archive_precompile_mode() {
        ArchivePrecompileMode::Off
            if !crate::perf_flags::first_start() || crate::perf_flags::archive_precompile_ruled_out() =>
        {
            None
        }
        ArchivePrecompileMode::File(path) => match std::fs::read(path) {
            Ok(bytes) => match decode_recipes(&bytes, "file") {
                Ok(table) => Some(table),
                Err(error) => {
                    tracing::warn!(
                        path = %path.display(),
                        %error,
                        "pipelines (XIAOHU_ARCHIVE_PRECOMPILE): explicit recipe file invalid; falling back to built-in"
                    );
                    decode_recipes(BUILTIN_ARCHIVE_RECIPES, "builtin").ok()
                }
            },
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "pipelines (XIAOHU_ARCHIVE_PRECOMPILE): explicit recipe file unreadable; falling back to built-in"
                );
                decode_recipes(BUILTIN_ARCHIVE_RECIPES, "builtin").ok()
            }
        },
        ArchivePrecompileMode::Default | ArchivePrecompileMode::Off => {
            if let Some(ext) = find_external_recipes_file()
                && let Ok(bytes) = std::fs::read(&ext)
                && let Ok(table) = decode_recipes(&bytes, "external")
            {
                return Some(table);
            }
            match decode_recipes(BUILTIN_ARCHIVE_RECIPES, "builtin") {
                Ok(table) => Some(table),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "pipelines (XIAOHU_ARCHIVE_PRECOMPILE): built-in recipe table invalid"
                    );
                    None
                }
            }
        }
    }
}

/// Builds a compact, deduplicated `XHARC001` recipe file from one or more
/// session cache folders' `created-pipelines.bin` files (containing zero game
/// shader bytes, paths, or names).
pub fn export_archive_recipes(
    cache_dirs: &[PathBuf],
    out: &Path,
) -> Result<ArchiveExportStats, String> {
    let mut hash_map: HashMap<u64, u32> = HashMap::new();
    let mut hashes: Vec<u64> = Vec::new();
    let mut state_map: HashMap<Vec<u8>, u32> = HashMap::new();
    let mut states: Vec<Vec<u8>> = Vec::new();
    let mut seen_recipes: HashSet<(Vec<(u8, u32)>, Option<u32>)> = HashSet::new();
    let mut recipes: Vec<ArchiveRecipe> = Vec::new();

    for root in cache_dirs {
        let pdir = if root.join("pipelines").is_dir() {
            root.join("pipelines")
        } else {
            root.clone()
        };
        let path = pdir.join("created-pipelines.bin");
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        created::visit_listed(&bytes, |item| {
            if item.shaders().is_empty() {
                return;
            }
            let mut stages = Vec::with_capacity(item.shaders().len());
            for &(stage_name, short) in item.shaders() {
                let Some(stage_id) = STAGES.iter().position(|&s| s == stage_name) else {
                    return;
                };
                let hidx = *hash_map.entry(short).or_insert_with(|| {
                    let next = hashes.len() as u32;
                    hashes.push(short);
                    next
                });
                stages.push((stage_id as u8, hidx));
            }
            let state_idx = item.state_bytes().map(|raw| {
                if let Some(&idx) = state_map.get(raw) {
                    idx
                } else {
                    let next = states.len() as u32;
                    let owned = raw.to_vec();
                    state_map.insert(owned.clone(), next);
                    states.push(owned);
                    next
                }
            });
            if seen_recipes.insert((stages.clone(), state_idx)) {
                recipes.push(ArchiveRecipe { stages, state_idx });
            }
        });
    }

    let encoded = encode_recipes(&hashes, &states, &recipes)?;
    let raw_bytes = u32::from_le_bytes(encoded[8..12].try_into().unwrap()) as usize;
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    std::fs::write(out, &encoded)
        .map_err(|e| format!("could not write {}: {e}", out.display()))?;
    Ok(ArchiveExportStats {
        recipes: recipes.len(),
        states: states.len(),
        shaders: hashes.len(),
        raw_bytes,
        compressed_bytes: encoded.len(),
    })
}

/// Candidate compressed shader container span inside `shaders.rpf`.
#[derive(Clone, Copy)]
struct ArchiveSpan {
    data_start: usize,
    data_end: usize,
    inflated: usize,
}

/// Scans `archive` once for valid compressed shader container spans without
/// decompressing or allocating per-entry buffers.
fn scan_archive_spans(archive: &[u8]) -> Vec<ArchiveSpan> {
    let mut spans = Vec::new();
    let len = archive.len();
    if len < 17 {
        return spans;
    }
    let mut from = 5usize;
    while from + 12 <= len {
        let Some(rel) = archive[from..len - 8]
            .windows(4)
            .position(|w| w == ARCHIVE_CONTAINER_TAG)
        else {
            break;
        };
        let at = from + rel;
        from = at + 4;
        let stored = u32::from_le_bytes(archive[at - 4..at].try_into().unwrap()) as usize;
        let stored2 = u32::from_le_bytes(archive[at + 4..at + 8].try_into().unwrap()) as usize;
        let inflated = u32::from_le_bytes(archive[at + 8..at + 12].try_into().unwrap()) as usize;
        if stored == 0 || stored != stored2 || inflated < 32 || inflated > MAX_CONTAINER_BYTES {
            continue;
        }
        let data_start = at + 12;
        let Some(data_end) = data_start.checked_add(stored) else {
            continue;
        };
        if data_end > len {
            continue;
        }
        spans.push(ArchiveSpan {
            data_start,
            data_end,
            inflated,
        });
    }
    spans
}

/// Inflates only the DXBC containers in `archive` whose BLAKE3 short hash is
/// listed in `wanted`, parallelized across `threads` workers.
fn extract_from_archive_bytes(
    archive: &[u8],
    wanted: &HashSet<u64>,
    threads: usize,
) -> HashMap<u64, (blake3::Hash, Vec<u8>)> {
    if wanted.is_empty() || archive.len() < 17 {
        return HashMap::new();
    }
    let spans = scan_archive_spans(archive);
    if spans.is_empty() {
        return HashMap::new();
    }
    let worker_count = threads.clamp(1, 16).min(spans.len());
    let chunk_size = spans.len().div_ceil(worker_count);
    let partials: Vec<HashMap<u64, (blake3::Hash, Vec<u8>)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for chunk in spans.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                let mut inf = zlib_rs::Inflate::new(false, 15);
                let mut scratch: Vec<u8> = Vec::with_capacity(64 * 1024);
                let mut found: HashMap<u64, (blake3::Hash, Vec<u8>)> = HashMap::new();
                for span in chunk {
                    scratch.clear();
                    scratch.resize(span.inflated, 0);
                    inf.reset(false);
                    let input = &archive[span.data_start..span.data_end];
                    let ok = inf
                        .decompress(input, &mut scratch, zlib_rs::InflateFlush::Finish)
                        .is_ok_and(|s| s == zlib_rs::Status::StreamEnd)
                        && inf.total_out() as usize == span.inflated;
                    if !ok || scratch.get(..4) != Some(b"DXBC") {
                        continue;
                    }
                    let full = blake3::hash(&scratch);
                    let short = created::short_hash(full);
                    if wanted.contains(&short) && !found.contains_key(&short) {
                        found.insert(short, (full, scratch.clone()));
                    }
                }
                found
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let mut merged = HashMap::with_capacity(wanted.len());
    for part in partials {
        for (short, entry) in part {
            merged.entry(short).or_insert(entry);
        }
    }
    merged
}

/// Scans an uncompressed title binary for embedded `DXBC` containers whose
/// BLAKE3 short hash is in `wanted`.
fn extract_from_binary_bytes(
    bytes: &[u8],
    wanted: &HashSet<u64>,
    out: &mut HashMap<u64, (blake3::Hash, Vec<u8>)>,
) -> usize {
    if wanted.is_empty() || bytes.len() < 32 {
        return 0;
    }
    let mut added = 0usize;
    let mut from = 0usize;
    while from + 32 <= bytes.len() && added < wanted.len() {
        let Some(rel) = bytes[from..].windows(4).position(|w| w == b"DXBC") else {
            break;
        };
        let at = from + rel;
        from = at + 4;
        let Some(sz_bytes) = bytes.get(at + 24..at + 28) else {
            break;
        };
        let size = u32::from_le_bytes(sz_bytes.try_into().unwrap()) as usize;
        if !(32..=MAX_CONTAINER_BYTES).contains(&size) {
            continue;
        }
        let Some(slice) = bytes.get(at..at.saturating_add(size)) else {
            continue;
        };
        let full = blake3::hash(slice);
        let short = created::short_hash(full);
        if wanted.contains(&short) && !out.contains_key(&short) {
            out.insert(short, (full, slice.to_vec()));
            added += 1;
            from = at + size;
        }
    }
    added
}

/// Extracted DXBC containers from the title's shader archive and binaries,
/// ready to resolve into permanent `SHADERS`.
pub(super) struct ExtractedArchiveShaders {
    entries: HashMap<u64, (blake3::Hash, Vec<u8>, Option<Arc<Shader>>)>,
    pub(super) from_rpf: usize,
    pub(super) from_bins: usize,
}

impl ExtractedArchiveShaders {
    /// Extracts all containers in `wanted` from `<game_dir>/shaders.rpf` (using
    /// a read-only memory mapping) and, if any remain missing, from embedded
    /// title binaries.
    pub(super) fn extract(game_dir: &Path, wanted: &HashSet<u64>, threads: usize) -> Self {
        if wanted.is_empty() {
            return Self {
                entries: HashMap::new(),
                from_rpf: 0,
                from_bins: 0,
            };
        }
        let rpf_path = game_dir.join("shaders.rpf");
        let mut raw_map = match Catalog::open_with(&rpf_path, true, |b| b.len() as u64) {
            Ok(catalog) if catalog.len() > 0 => {
                extract_from_archive_bytes(catalog.bytes(), wanted, threads)
            }
            Ok(_) => HashMap::new(),
            Err(error) => {
                tracing::warn!(
                    path = %rpf_path.display(),
                    %error,
                    "pipelines (XIAOHU_ARCHIVE_PRECOMPILE): could not open shaders.rpf"
                );
                HashMap::new()
            }
        };
        let from_rpf = raw_map.len();
        let mut from_bins = 0usize;
        if from_rpf < wanted.len() {
            let mut remaining: HashSet<u64> = wanted
                .iter()
                .copied()
                .filter(|h| !raw_map.contains_key(h))
                .collect();
            for bin_name in EMBEDDED_BINARIES {
                if remaining.is_empty() {
                    break;
                }
                let bin_path = game_dir.join(bin_name);
                if let Ok(cat) = Catalog::open_with(&bin_path, true, |b| b.len() as u64)
                    && cat.len() > 0
                {
                    let added = extract_from_binary_bytes(cat.bytes(), &remaining, &mut raw_map);
                    if added > 0 {
                        from_bins += added;
                        remaining.retain(|h| !raw_map.contains_key(h));
                    }
                }
            }
        }
        let entries = raw_map
            .into_iter()
            .map(|(short, (full, bytes))| (short, (full, bytes, None)))
            .collect();
        Self {
            entries,
            from_rpf,
            from_bins,
        }
    }

    /// Resolves `short` into a shared `Arc<Shader>` registered in `SHADERS`
    /// under its full BLAKE3 hash (so runtime `CreatePipelineState` hits the
    /// exact same `Arc<Shader>` and cached DXIL translation).
    pub(super) fn resolve(&mut self, stage: &'static str, short: u64) -> Option<Arc<Shader>> {
        let (full, bytes, cached) = self.entries.get_mut(&short)?;
        Some(
            cached
                .get_or_insert_with(|| {
                    let s = super::shader_hashed(stage, bytes, *full);
                    // Drop our temporary copy once `SHADERS` holds its own `Arc<Shader>`.
                    bytes.clear();
                    bytes.shrink_to_fit();
                    s
                })
                .clone(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_dxbc(seed: u8, payload_len: usize) -> Vec<u8> {
        let total = (32 + payload_len).max(32);
        let mut out = vec![0u8; total];
        out[0..4].copy_from_slice(b"DXBC");
        out[24..28].copy_from_slice(&(total as u32).to_le_bytes());
        for (i, b) in out[32..].iter_mut().enumerate() {
            *b = seed.wrapping_add((i as u8).wrapping_mul(13));
        }
        out
    }

    fn make_archive_entry(name: &str, raw: &[u8]) -> Vec<u8> {
        let mut packed_buf = vec![0u8; zlib_rs::compress_bound(raw.len()) + 16];
        let cfg = zlib_rs::DeflateConfig {
            level: 6,
            window_bits: -15,
            ..zlib_rs::DeflateConfig::default()
        };
        let (packed, rc) = zlib_rs::compress_slice(&mut packed_buf, raw, cfg);
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        let stored = packed.len() as u32;
        let inflated = raw.len() as u32;
        let mut out = Vec::new();
        out.push((name.len() + 1) as u8);
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.push(0);
        out.extend_from_slice(&stored.to_le_bytes());
        out.extend_from_slice(&ARCHIVE_CONTAINER_TAG);
        out.extend_from_slice(&stored.to_le_bytes());
        out.extend_from_slice(&inflated.to_le_bytes());
        out.extend_from_slice(packed);
        out
    }

    #[test]
    fn recipe_table_roundtrips_and_rejects_corrupt_inputs() {
        let hashes = vec![0x1122_3344_5566_7788u64, 0x99aa_bbcc_ddee_ff00u64];
        // One valid subobject: kind=14 (strip cut), len=4, data=0u32.
        let mut state = Vec::new();
        state.extend_from_slice(&14u32.to_le_bytes());
        state.extend_from_slice(&4u32.to_le_bytes());
        state.extend_from_slice(&0u32.to_le_bytes());
        let states = vec![state];
        let recipes = vec![
            ArchiveRecipe {
                stages: vec![(0, 0), (1, 1)],
                state_idx: Some(0),
            },
            ArchiveRecipe {
                stages: vec![(5, 0)],
                state_idx: None,
            },
        ];
        let encoded = encode_recipes(&hashes, &states, &recipes).expect("encode");
        let decoded = decode_recipes(&encoded, "test").expect("decode");
        assert_eq!(decoded.source, "test");
        assert_eq!(decoded.hashes, hashes);
        assert_eq!(decoded.states, states);
        assert_eq!(decoded.recipes, recipes);

        // Listed view matches expected stages and graphics presence.
        let l0 = decoded.listed(0).unwrap();
        assert_eq!(l0.shaders(), &[("vertex", hashes[0]), ("pixel", hashes[1])]);
        assert!(l0.has_graphics());
        let l1 = decoded.listed(1).unwrap();
        assert_eq!(l1.shaders(), &[("compute", hashes[0])]);
        assert!(!l1.has_graphics());

        // Corrupt magic and truncated payloads must error cleanly.
        assert!(decode_recipes(b"BADMAGIC\x00\x00\x00\x00", "bad").is_err());
        assert!(decode_recipes(&encoded[..encoded.len() - 4], "trunc").is_err());
    }

    #[test]
    fn archive_scanner_extracts_only_wanted_dxbc_containers() {
        let want_a = fake_dxbc(0x11, 200);
        let skip_b = fake_dxbc(0x22, 180);
        let want_c = fake_dxbc(0x33, 300);
        let not_dxbc = b"NOT_A_DXBC_CONTAINER_PAYLOAD_0123456789".to_vec();

        let short_a = created::short_hash(blake3::hash(&want_a));
        let short_b = created::short_hash(blake3::hash(&skip_b));
        let short_c = created::short_hash(blake3::hash(&want_c));

        let mut archive = vec![0u8; 64];
        archive.extend_from_slice(&make_archive_entry("VS_One", &want_a));
        archive.extend_from_slice(&make_archive_entry("PS_Skip", &skip_b));
        archive.extend_from_slice(&make_archive_entry("BadBlob", &not_dxbc));
        archive.extend_from_slice(&make_archive_entry("MS_Two", &want_c));
        archive.extend_from_slice(&[0u8; 32]);

        let wanted: HashSet<u64> = [short_a, short_c].into_iter().collect();
        let extracted = extract_from_archive_bytes(&archive, &wanted, 4);
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted.get(&short_a).map(|e| e.1.as_slice()), Some(want_a.as_slice()));
        assert_eq!(extracted.get(&short_c).map(|e| e.1.as_slice()), Some(want_c.as_slice()));
        assert!(!extracted.contains_key(&short_b));
    }

    #[test]
    fn embedded_binary_scanner_recovers_missing_dxbc_containers() {
        let emb = fake_dxbc(0x77, 128);
        let short = created::short_hash(blake3::hash(&emb));
        let mut fake_exe = vec![0x90u8; 96];
        fake_exe.extend_from_slice(&emb);
        fake_exe.extend_from_slice(&[0xccu8; 64]);

        let wanted: HashSet<u64> = [short].into_iter().collect();
        let mut out = HashMap::new();
        let added = extract_from_binary_bytes(&fake_exe, &wanted, &mut out);
        assert_eq!(added, 1);
        assert_eq!(out.get(&short).map(|e| e.1.as_slice()), Some(emb.as_slice()));
    }

    #[test]
    fn builtin_archive_recipes_decode_and_produce_valid_keys() {
        let table = decode_recipes(BUILTIN_ARCHIVE_RECIPES, "builtin")
            .expect("shipped shaders/archive-pipelines.bin must decode cleanly");
        assert!(
            table.recipes.len() > 1000,
            "expected shipped recipes, got {}",
            table.recipes.len()
        );
        assert!(!table.states.is_empty());
        assert!(!table.hashes.is_empty());

        let mut states = created::GraphicsStates::default();
        let mut checked_gfx = 0usize;
        let mut checked_cs = 0usize;
        for idx in 0..table.recipes.len().min(512) {
            let item = table.listed(idx).expect("valid listed item");
            let key = item.key_cached(&mut states);
            assert_eq!(key.len(), 32);
            if item.has_graphics() {
                checked_gfx += 1;
            } else {
                checked_cs += 1;
            }
        }
        assert!(checked_gfx + checked_cs > 0);
    }

    /// The shipped list itself: every recipe has one key, whatever the card makes of 16-bit depth.
    /// Before, the key held the format the card is given, and on a card that makes such depth 32
    /// bits wide 1,662 of the 6,785 common pipelines had a name no list knows.
    #[test]
    fn the_shipped_common_list_finds_its_16_bit_depth_pipelines_on_every_card() {
        use super::super::make::Described;

        let common: HashSet<&str> = include_str!("../../../../shaders/common-pipelines.txt")
            .lines()
            .map(str::trim)
            .filter(|l| l.len() == 32 && l.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect();
        let table = decode_recipes(BUILTIN_ARCHIVE_RECIPES, "builtin").expect("the shipped recipes");
        let texts: Vec<[Described; 3]> = table
            .states
            .iter()
            .map(|raw| {
                let mut kept = created::decode_graphics_state(raw);
                kept.make_depth16(false);
                assert_eq!(kept.key_str(), kept.describe_str());
                assert_eq!(kept.earlier_key_str(), None);
                let mut wide = created::decode_graphics_state(raw);
                wide.make_depth16(true);
                [kept.key_str(), wide.key_str(), wide.describe_str()].map(|t| Described::new(t.to_owned()))
            })
            .collect();

        let (mut found, mut lost_before) = (HashSet::new(), HashSet::new());
        for (idx, recipe) in table.recipes.iter().enumerate() {
            let Some(state) = recipe.state_idx else { continue };
            let item = table.listed(idx).expect("valid listed item");
            let [kept, wide, given] = &texts[state as usize];
            let key = item.key_with(Ok(kept));
            assert_eq!(item.key_with(Ok(wide)), key, "recipe {idx}");
            if common.contains(key.as_str()) {
                if item.key_with(Ok(given)) != key {
                    lost_before.insert(key.clone());
                }
                found.insert(key);
            }
        }
        assert!(found.len() > 5_000, "{} of {} common keys", found.len(), common.len());
        assert!(lost_before.len() > 1_500, "{} with 16-bit depth", lost_before.len());
    }

    /// The lists a card of that kind wrote itself before hold the other key.
    #[test]
    fn a_recipe_with_16_bit_depth_still_answers_to_its_earlier_key() {
        let table = decode_recipes(BUILTIN_ARCHIVE_RECIPES, "builtin").expect("the shipped recipes");
        let (item, raw) = (0..table.recipes.len())
            .find_map(|idx| {
                let raw = &table.states[table.recipes[idx].state_idx? as usize];
                let mut g = created::decode_graphics_state(raw);
                g.make_depth16(true);
                g.earlier_key_str()?;
                Some((table.listed(idx)?, raw))
            })
            .expect("a recipe with 16-bit depth");
        let mut kept = created::decode_graphics_state(raw);
        kept.make_depth16(false);
        let mut wide = created::decode_graphics_state(raw);
        wide.make_depth16(true);
        assert_eq!(item.earlier_key(Some(&kept)), None);
        assert_eq!(item.earlier_key(None), None);
        let earlier = item.earlier_key(Some(&wide)).expect("another key before");
        assert_eq!(earlier, item.key_with(Err(wide.describe_str())));
        assert_ne!(earlier, item.key_with(Err(kept.key_str())));
    }

    #[test]
    fn export_archive_recipes_matches_created_pipeline_keys_exactly() {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-archive-export-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let pdir = dir.join("pipelines");
        std::fs::create_dir_all(&pdir).unwrap();

        // Write a synthetic `created-pipelines.bin` with 1 graphics + 1 compute record.
        let mut state = Vec::new();
        state.extend_from_slice(&14u32.to_le_bytes()); // strip cut
        state.extend_from_slice(&4u32.to_le_bytes());
        state.extend_from_slice(&1u32.to_le_bytes());

        let mut gfx_body = vec![2u8]; // 2 stages
        gfx_body.push(0); // vertex
        gfx_body.extend_from_slice(&0x0123_4567_89ab_cdefu64.to_le_bytes());
        gfx_body.push(1); // pixel
        gfx_body.extend_from_slice(&0xfedc_ba98_7654_3210u64.to_le_bytes());
        gfx_body.push(1); // has_state = true
        gfx_body.extend_from_slice(&state);

        let mut cs_body = vec![1u8]; // 1 stage
        cs_body.push(5); // compute
        cs_body.extend_from_slice(&0xaaaa_bbbb_cccc_ddddu64.to_le_bytes());
        cs_body.push(0); // has_state = false

        let mut cat = Vec::new();
        cat.extend_from_slice(b"VICPSOS1");
        cat.extend_from_slice(&(gfx_body.len() as u32).to_le_bytes());
        cat.extend_from_slice(&gfx_body);
        cat.extend_from_slice(&(cs_body.len() as u32).to_le_bytes());
        cat.extend_from_slice(&cs_body);
        // Duplicate graphics record to verify deduplication.
        cat.extend_from_slice(&(gfx_body.len() as u32).to_le_bytes());
        cat.extend_from_slice(&gfx_body);
        std::fs::write(pdir.join("created-pipelines.bin"), &cat).unwrap();

        let out_file = dir.join("archive-pipelines.bin");
        let stats = export_archive_recipes(&[dir.clone()], &out_file).expect("export");
        assert_eq!(stats.recipes, 2);
        assert_eq!(stats.states, 1);
        assert_eq!(stats.shaders, 3);

        // Compare keys computed from `created::visit_listed` vs `decode_recipes`.
        let mut expected_keys = Vec::new();
        let mut cstates = created::GraphicsStates::default();
        created::visit_listed(&cat, |item| {
            let k = item.key_cached(&mut cstates);
            if !expected_keys.contains(&k) {
                expected_keys.push(k);
            }
        });
        let decoded = decode_recipes(&std::fs::read(&out_file).unwrap(), "test").expect("decode");
        let mut astates = created::GraphicsStates::default();
        let actual_keys: Vec<String> = (0..decoded.recipes.len())
            .map(|i| decoded.listed(i).unwrap().key_cached(&mut astates))
            .collect();
        assert_eq!(actual_keys, expected_keys);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
