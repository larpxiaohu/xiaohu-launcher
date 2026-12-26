//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`xiaohu_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. Entries go through
//! `xiaohu-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

pub mod digest_manifest;
mod reuse;
pub use digest_manifest::{
    HostCard, ManifestBuildStats, ManifestMergeStats, build_manifest_from_shaders_file,
    current_shader_sources_digest_hex, merge_manifest_files, parse_hex32, sources_digest_of_tree,
    verified_manifest_corpus_digest,
};
pub use reuse::reuse_preload_entries;

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use xiaohu_pipeline::{Cache, CacheKey, ReadResult};
use xiaohu_shader::emit::{HostShader, PromotedCbv, PromotedSrv, StaticSampler, UserData};
use xiaohu_shader::resource::RootIndexedView;
use xiaohu_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static PENDING_WRITES: AtomicU64 = AtomicU64::new(0);

/// Number of background writer shards for translated shader cache files.
const SHADER_WRITER_SHARDS: usize = 4;

struct WriteJob {
    cache: Cache,
    key: CacheKey,
    bytes: Vec<u8>,
    replace: bool,
    /// Files of older releases this entry replaces ([`sweep_later`]).
    old: Vec<CacheKey>,
}

/// Scales the per-shard translated shader writer channel bound by host
/// physical RAM: `64` on `<20 GiB` hosts, `256` otherwise.
fn resolve_shader_writer_channel_bound(total_phys: Option<u64>) -> usize {
    match total_phys {
        Some(total) if total > 0 && total < (20 << 30) => 64,
        _ => 256,
    }
}

fn shader_writers() -> &'static [Option<Mutex<SyncSender<WriteJob>>>; SHADER_WRITER_SHARDS] {
    static WRITERS: OnceLock<[Option<Mutex<SyncSender<WriteJob>>>; SHADER_WRITER_SHARDS]> =
        OnceLock::new();
    WRITERS.get_or_init(|| {
        let bound = resolve_shader_writer_channel_bound(
            crate::pipeline::host_memory_status().map(|(total, _, _)| total),
        );
        std::array::from_fn(|shard| {
            // Bounded queue prevents unbounded RAM buildup during cold preloads.
            let (tx, rx) = sync_channel::<WriteJob>(bound);
            let spawned = std::thread::Builder::new()
                .name(format!("xiaohu-shader-cache-{shard}"))
                .spawn(move || {
                    for job in rx {
                        if !crate::cache_space::allow_write(
                            job.cache.root(),
                            job.bytes.len() as u64,
                        ) {
                            job.cache.note_dropped_write("cache drive low on free space", job.bytes.len());
                        } else {
                            let res = if job.replace {
                                job.cache.write_bytes_replace(&job.key, &job.bytes)
                            } else {
                                job.cache.write_bytes(&job.key, &job.bytes)
                            };
                            if let Err(e) = res {
                                job.cache.note_dropped_write("background write failed", job.bytes.len());
                                tracing::debug!(error = %e, "shader cache: background write failed");
                            } else {
                                sweep_later(&job.cache, job.old);
                            }
                        }
                        PENDING_WRITES.fetch_sub(1, Ordering::Relaxed);
                    }
                });
            match spawned {
                Ok(_) => Some(Mutex::new(tx)),
                Err(e) => {
                    tracing::warn!(error = %e, shard, "shader cache: writer thread not started");
                    None
                }
            }
        })
    })
}

fn enqueue_write(cache: &Cache, key: CacheKey, bytes: Vec<u8>, replace: bool) {
    enqueue_write_over(cache, key, bytes, replace, Vec::new());
}

/// [`enqueue_write`], and once the entry is on disk the files of `old` go.
fn enqueue_write_over(cache: &Cache, key: CacheKey, bytes: Vec<u8>, replace: bool, old: Vec<CacheKey>) {
    if !crate::cache_space::allow_enqueue(cache.root()) {
        cache.note_dropped_write("cache drive low on free space", bytes.len());
        return;
    }
    let hex_first = key.to_hex().as_bytes().first().copied().unwrap_or(0) as usize;
    let shard = hex_first % SHADER_WRITER_SHARDS;
    if let Some(sender) = &shader_writers()[shard] {
        let len = bytes.len();
        PENDING_WRITES.fetch_add(1, Ordering::Relaxed);
        let sent = sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(WriteJob {
                cache: cache.clone(),
                key,
                bytes,
                replace,
                old,
            })
            .is_ok();
        if sent {
            return;
        }
        PENDING_WRITES.fetch_sub(1, Ordering::Relaxed);
        cache.note_dropped_write("background writer channel disconnected", len);
    } else if !crate::cache_space::allow_write(cache.root(), bytes.len() as u64) {
        cache.note_dropped_write("cache drive low on free space", bytes.len());
    } else {
        let res = if replace {
            cache.write_bytes_replace(&key, &bytes)
        } else {
            cache.write_bytes(&key, &bytes)
        };
        if let Err(e) = res {
            cache.note_dropped_write("direct write failed", bytes.len());
            tracing::debug!(error = %e, "shader cache: direct write failed");
        } else {
            sweep_later(cache, old);
        }
    }
}

/// Files of older releases removed per start at most: about two releases' worth.
const SWEEP_BUDGET: u64 = 60_000;
/// Nothing is removed before this long after the first replaced entry: the
/// start and the world's load have the disk to themselves.
const SWEEP_DELAY: Duration = Duration::from_secs(90);

/// Queues the files of `keys` for removal by an idle-priority thread. The keys
/// are made from the older releases the manifest names, never read from the
/// folder, so a file nothing here can name stays.
fn sweep_later(cache: &Cache, keys: Vec<CacheKey>) {
    type Jobs = Mutex<std::sync::mpsc::Sender<(Cache, Vec<CacheKey>)>>;
    if keys.is_empty() {
        return;
    }
    static SWEEPER: OnceLock<Option<Jobs>> = OnceLock::new();
    let sweeper = SWEEPER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(Cache, Vec<CacheKey>)>();
        std::thread::Builder::new()
            .name("xiaohu-shader-sweep".to_owned())
            .spawn(move || {
                use windows::Win32::System::Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE,
                };
                // SAFETY: the pseudo-handle of the calling thread and a documented priority.
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
                }
                std::thread::sleep(SWEEP_DELAY);
                let (mut left, mut said) = (SWEEP_BUDGET, SWEEP_BUDGET);
                while left > 0 {
                    match rx.recv_timeout(Duration::from_secs(20)) {
                        Ok((cache, keys)) => {
                            sweep(&cache, &keys, &mut left);
                            // At most about 2,000 names a second.
                            std::thread::sleep(Duration::from_millis(keys.len() as u64 / 2));
                        }
                        Err(error) => {
                            if left != said {
                                tracing::info!(
                                    removed = SWEEP_BUDGET - left,
                                    "shader cache: files of older releases removed (XIAOHU_SHADER_OLD_CLEAN)"
                                );
                                said = left;
                            }
                            if error == std::sync::mpsc::RecvTimeoutError::Disconnected {
                                return;
                            }
                        }
                    }
                }
                tracing::info!(
                    removed = SWEEP_BUDGET,
                    "shader cache: files of older releases removed, the most for one start (XIAOHU_SHADER_OLD_CLEAN)"
                );
            })
            .map_err(|e| tracing::debug!(error = %e, "shader cache: no thread to remove old files"))
            .ok()
            .map(|_| Mutex::new(tx))
    });
    if let Some(sender) = sweeper {
        let _ = sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send((cache.clone(), keys));
    }
}

/// Removes the files of `keys` in `cache`, `left` of them at most.
fn sweep(cache: &Cache, keys: &[CacheKey], left: &mut u64) {
    for key in keys {
        if *left == 0 {
            return;
        }
        if std::fs::remove_file(cache.path_for(key)).is_ok() {
            *left -= 1;
        }
    }
}

/// Waits up to `max_wait` for `pending` to drop to zero. Returns `true` when
/// drained, `false` if entries remain after `max_wait`.
fn wait_pending_bounded(pending: &AtomicU64, max_wait: Duration) -> bool {
    if pending.load(Ordering::Relaxed) == 0 {
        return true;
    }
    if max_wait.is_zero() {
        return false;
    }
    let began = std::time::Instant::now();
    while pending.load(Ordering::Relaxed) > 0 {
        if began.elapsed() >= max_wait {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Waits until all queued translated shader cache writes have completed.
pub(crate) fn flush_writer() {
    flush_writer_bounded(Duration::MAX);
}

/// Waits up to `max_wait` for queued translated shader cache writes to
/// complete, so process exit never hangs on slow disk I/O while leaving any
/// already-published cache files intact (each entry is written atomically).
pub(crate) fn flush_writer_bounded(max_wait: Duration) {
    let _ = wait_pending_bounded(&PENDING_WRITES, max_wait);
    if let Some(cache) = CACHE.get() {
        let dropped = cache.dropped_writes();
        let corrupt = cache.corrupt_reads();
        if dropped > 0 || corrupt > 0 {
            tracing::warn!(
                dropped,
                corrupt,
                "shader cache: {dropped} entries dropped this run (expected 0), {corrupt} corrupt reads healed"
            );
        }
        if crate::perf_flags::shader_digest_keep() && !PRELOAD_READ_ONLY.load(Ordering::Relaxed) {
            record_recent_source(cache.root(), sources_digest());
        }
    }
    digest_manifest::log_summary_once();
}

static PRELOAD_READ_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn preload_reader(dir: PathBuf) {
    PRELOAD_READ_ONLY.store(true, Ordering::Relaxed);
    use_shader_cache(dir);
}

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// Explicit encoding-format version tag hashed into [`build`] instead of
/// `include_str!("shader_cache.rs")` so I/O-only edits to this file never
/// invalidate every cached shader translation on disk.
const SHADER_CACHE_FORMAT_TAG: &[u8] = b"xiaohu-vsh1-format-v4";
const BUILD_KEY_DOMAIN: &[u8] = b"xiaohu-shader-cache-build-v2";
const SETTINGS_KEY_DOMAIN: &[u8] = b"xiaohu-shader-cache-settings-v1";

/// Normalized boolean helper matching `apps/xiaohu/src/preload.rs` so unset
/// and explicit default values (`"0"` / `"1"`) produce identical shader cache
/// keys instead of triggering spurious full re-translations.
fn normalized_bool(xiaohu: &str, victory: &str, default_on: bool) -> bool {
    let raw = std::env::var(xiaohu)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var(victory).ok().filter(|s| !s.trim().is_empty()));
    match raw.as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => default_on,
    }
}

/// Canonical effective translation settings shared by [`build_digest`] and
/// [`settings_digest`]: every setting that changes emitted [`HostShader`]s,
/// independent of the translator sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SettingsKeyInputs<'a> {
    loop_limit: u32,
    view_heap_limit: u32,
    view_title_limit: u32,
    host_uses_wave32: bool,
    host_float_bits: u32,
    nvidia_user_zero: bool,
    hw_rt: bool,
    hw_rt_lift: bool,
    hwrt_min_t: bool,
    bvh_miss: bool,
    amd_heap_index_split: bool,
    amd_heap_first_lane: bool,
    amd_coherent_views: bool,
    amd_bvh_fences: bool,
    amd_wave32_fallback: bool,
    amd_wave32_lane_mask: bool,
    amd_loop_exit: bool,
    amd_join_edges: bool,
    amd_scalar_clamp: bool,
    amd_rq_lane_guard: bool,
    shader_cfg_simplify: bool,
    shader_float_bitcast_opt: bool,
    shader_known_bits: bool,
    shader_fp_clean: bool,
    shader_fp_class: bool,
    shader_wave_mem_opt: bool,
    shader_wave_uniform: bool,
    shader_plain_branch: bool,
    defer_pixel_discards: bool,
    amd_no_live_quads: Option<&'a str>,
    intel_forms: u8,
    table_atomics_scope: Option<&'a str>,
    shader_opt: u32,
    shader_d2: bool,
    loop_report: bool,
    mesh_edge_flags: bool,
    ps_keep_waterfall_enabled: bool,
    /// Whether 16-bit float code is native `half` code (`xiaohu_shader::emit::native_f16`).
    native_f16: bool,
    /// Whether f32 values narrowed toward zero to f16 use the host's conversion
    /// (`xiaohu_shader::emit::host_f32tof16`).
    host_f32tof16: bool,
    /// Whether pixel programs read barycentrics from inputs of ours.
    barycentrics_emulated: bool,
    early_depth_recover: bool,
    extra_shader_fixes: bool,
    sun_tile_pack: bool,
    direct_bindings: u8,
    dxil_opt: Option<&'a str>,
    sampler_sec_bias: Option<&'a str>,
    /// Whether user data take the dense layout (`XIAOHU_USER_DATA_DENSE`), as
    /// `xiaohu_shader::emit::user_data_layout` answers it for the process.
    user_data_dense: bool,
    /// Whether list words go in the user data (`XIAOHU_USER_TABLE_WORDS`): only
    /// with [`SettingsKeyInputs::user_data_dense`].
    user_table_words: bool,
    /// Whether raw views' shifts come from the list words (`XIAOHU_SHIFT_WORDS`), as
    /// `xiaohu_shader::emit::shift_words_asked` answers it for the process.
    shift_words: bool,
    /// Whether the words go to the entries read most (`XIAOHU_USER_TABLE_HOT`): only
    /// with [`SettingsKeyInputs::user_table_words`].
    user_table_hot: bool,
    /// Opt-in NVIDIA/visual translator switches (each hashed into the cache key
    /// only when ON so default-OFF keys stay byte-identical).
    nvidia_promoted_zero: bool,
    quad_mask_zero: bool,
    deriv_lanes: bool,
    road_sample_grad: bool,
    mesh_fold: bool,
    mesh_flat: bool,
    extra_switches: &'a BTreeMap<&'a str, Vec<u8>>,
}

/// Canonical inputs to [`build_digest_from`]: the translator's source digest
/// and the effective translation settings ([`SettingsKeyInputs`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BuildKeyInputs<'a> {
    sources_digest: [u8; 32],
    settings: SettingsKeyInputs<'a>,
}

fn hash_bytes(hash: &mut blake3::Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn hash_tagged(hash: &mut blake3::Hasher, domain: &[u8], key: &[u8], value: &[u8]) {
    hash_bytes(hash, domain);
    hash_bytes(hash, key);
    hash_bytes(hash, value);
}

fn sources_digest() -> [u8; 32] {
    sources_digest_from(xiaohu_shader::sources().iter().copied())
}

fn sources_digest_from<'a>(sources: impl IntoIterator<Item = &'a str>) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    for source in sources {
        hash_bytes(&mut hash, source.as_bytes());
    }
    hash_bytes(&mut hash, SHADER_CACHE_FORMAT_TAG);
    *hash.finalize().as_bytes()
}

/// Switches already represented by typed fields in [`SettingsKeyInputs`].
const NORMALIZED_SWITCHES: &[&str] = &[
    "XIAOHU_SHADER_LOOP_LIMIT",
    "XIAOHU_SHADER_OPT",
    "XIAOHU_SHADER_D2",
    "VICTORY_SHADER_D2",
    "XIAOHU_LOOP_REPORT",
    "XIAOHU_MESH_EDGE_FLAGS",
    "XIAOHU_MESH_FOLD",
    "VICTORY_MESH_FOLD",
    "XIAOHU_MESH_FLAT",
    "XIAOHU_DEFER_DISCARDS",
    "VICTORY_DEFER_DISCARDS",
    "XIAOHU_DIRECT_BINDINGS",
    "VICTORY_DIRECT_BINDINGS",
    "XIAOHU_DXIL_OPT",
    "VICTORY_DXIL_OPT",
    "XIAOHU_EARLY_DEPTH_RECOVER",
    "VICTORY_EARLY_DEPTH_RECOVER",
    "XIAOHU_EXTRA_SHADER_FIXES",
    "VICTORY_EXTRA_SHADER_FIXES",
    "XIAOHU_SUN_TILE_PACK",
    "VICTORY_SUN_TILE_PACK",
    "XIAOHU_HW_RT",
    "XIAOHU_HW_RT_LIFT",
    "XIAOHU_HWRT_MIN_T",
    "XIAOHU_BVH_MISS",
    "XIAOHU_AMD_BVH_FENCES",
    "VICTORY_AMD_BVH_FENCES",
    "XIAOHU_AMD_COHERENT_VIEWS",
    "VICTORY_AMD_COHERENT_VIEWS",
    "XIAOHU_AMD_HEAP_FIRST_LANE",
    "VICTORY_AMD_HEAP_FIRST_LANE",
    "XIAOHU_AMD_HEAP_INDEX_SPLIT",
    "VICTORY_AMD_HEAP_INDEX_SPLIT",
    "XIAOHU_AMD_JOIN_EDGES",
    "VICTORY_AMD_JOIN_EDGES",
    "XIAOHU_AMD_LOOP_EXIT",
    "VICTORY_AMD_LOOP_EXIT",
    "XIAOHU_AMD_NO_LIVE_QUADS",
    "VICTORY_AMD_NO_LIVE_QUADS",
    "XIAOHU_AMD_RQ_LANE_GUARD",
    "VICTORY_AMD_RQ_LANE_GUARD",
    "XIAOHU_AMD_SCALAR_CLAMP",
    "VICTORY_AMD_SCALAR_CLAMP",
    "XIAOHU_AMD_WAVE32_FALLBACK",
    "VICTORY_AMD_WAVE32_FALLBACK",
    "XIAOHU_AMD_WAVE32_LANE_MASK",
    "VICTORY_AMD_WAVE32_LANE_MASK",
    "XIAOHU_NVIDIA_USER_ZERO",
    "VICTORY_NVIDIA_USER_ZERO",
    "XIAOHU_NVIDIA_PROMOTED_ZERO",
    "VICTORY_NVIDIA_PROMOTED_ZERO",
    "XIAOHU_QUAD_MASK_ZERO",
    "VICTORY_QUAD_MASK_ZERO",
    "XIAOHU_DERIV_LANES",
    "VICTORY_DERIV_LANES",
    "XIAOHU_ROAD_SAMPLE_GRAD",
    "VICTORY_ROAD_SAMPLE_GRAD",
    "XIAOHU_PS_KEEP_WATERFALL",
    "VICTORY_PS_KEEP_WATERFALL",
    "XIAOHU_SHADER_CFG_SIMPLIFY",
    "VICTORY_SHADER_CFG_SIMPLIFY",
    "XIAOHU_SHADER_FLOAT_BITCAST_OPT",
    "VICTORY_SHADER_FLOAT_BITCAST_OPT",
    "XIAOHU_SHADER_KNOWN_BITS",
    "VICTORY_SHADER_KNOWN_BITS",
    "XIAOHU_SHADER_FP_CLEAN",
    "VICTORY_SHADER_FP_CLEAN",
    "XIAOHU_SHADER_FP_CLASS",
    "VICTORY_SHADER_FP_CLASS",
    "XIAOHU_SHADER_WAVE_MEM_OPT",
    "VICTORY_SHADER_WAVE_MEM_OPT",
    "XIAOHU_SHADER_WAVE_UNIFORM",
    "VICTORY_SHADER_WAVE_UNIFORM",
    "XIAOHU_SHADER_PLAIN_BRANCH",
    "VICTORY_SHADER_PLAIN_BRANCH",
    "XIAOHU_HOST_NATIVE16",
    "XIAOHU_HOST_F32TOF16",
    "XIAOHU_USER_DATA_DENSE",
    "XIAOHU_USER_TABLE_WORDS",
    "XIAOHU_SHIFT_WORDS",
    "XIAOHU_USER_TABLE_HOT",
];

/// Canonicalizes `xiaohu_shader::SWITCHES` from `lookup`:
/// - Switches represented by typed [`SettingsKeyInputs`] fields are excluded
///   from raw string hashing.
/// - `XIAOHU_WIDE_JOINS_ANY_GROUP` is keyed per program by [`emit::by_hash::rules_for`]
///   only for the programs it affects.
/// - Any remaining switch is omitted when unset (`None`), and otherwise
///   included by name and raw bytes (including present-empty `Some("")`).
fn collect_extra_switches<'a>(
    names: &[&'a str],
    mut lookup: impl FnMut(&str) -> Option<OsString>,
) -> BTreeMap<&'a str, Vec<u8>> {
    let mut extra = BTreeMap::<&'a str, Vec<u8>>::new();
    for &name in names {
        if NORMALIZED_SWITCHES.contains(&name) || name == "XIAOHU_WIDE_JOINS_ANY_GROUP" {
            continue;
        }
        match lookup(name) {
            Some(value) => {
                extra.insert(name, value.as_encoded_bytes().to_vec());
            }
            None => {
                extra.remove(name);
            }
        }
    }
    extra
}

fn hash_settings(hash: &mut blake3::Hasher, settings: &SettingsKeyInputs<'_>) {
    hash_bytes(hash, &settings.loop_limit.to_le_bytes());
    hash_bytes(hash, &settings.view_heap_limit.to_le_bytes());
    hash_bytes(hash, &settings.view_title_limit.to_le_bytes());
    hash_bytes(hash, &[u8::from(settings.host_uses_wave32)]);
    hash_bytes(hash, &settings.host_float_bits.to_le_bytes());
    hash_bytes(hash, &[u8::from(settings.nvidia_user_zero)]);
    hash_bytes(
        hash,
        &[
            u8::from(settings.hw_rt),
            u8::from(settings.hw_rt_lift),
            u8::from(settings.hwrt_min_t),
            u8::from(settings.bvh_miss),
            u8::from(settings.amd_heap_index_split),
            u8::from(settings.amd_heap_first_lane),
            u8::from(settings.amd_coherent_views),
            u8::from(settings.amd_bvh_fences),
            u8::from(settings.amd_wave32_fallback),
            u8::from(settings.amd_wave32_lane_mask),
            u8::from(settings.amd_loop_exit),
            u8::from(settings.amd_join_edges),
            u8::from(settings.shader_cfg_simplify),
            u8::from(settings.shader_float_bitcast_opt),
            u8::from(settings.defer_pixel_discards),
        ],
    );
    if let Some(key) = settings.amd_no_live_quads {
        hash_tagged(hash, b"opt", b"amd_no_live_quads", key.as_bytes());
    }
    if settings.intel_forms != 0 {
        hash_tagged(hash, b"opt", b"intel_forms", &[settings.intel_forms]);
    }
    if let Some(scope) = settings.table_atomics_scope {
        hash_tagged(hash, b"opt", b"table_atomics_scope", scope.as_bytes());
    }
    hash_bytes(hash, &settings.shader_opt.to_le_bytes());
    if settings.shader_d2 {
        hash_tagged(hash, b"opt", b"shader_d2", &[1]);
    }
    if settings.loop_report {
        hash_tagged(hash, b"opt", b"loop_report", &[1]);
    }
    if settings.mesh_edge_flags {
        hash_tagged(hash, b"opt", b"mesh_edge_flags", &[1]);
    }
    if settings.ps_keep_waterfall_enabled {
        hash_tagged(hash, b"opt", b"ps_keep_waterfall", &[1]);
    }
    // Recorded only when on, so the keys of other hosts (NVIDIA) stay byte-identical.
    if settings.amd_scalar_clamp {
        hash_tagged(hash, b"opt", b"amd_scalar_clamp", &[1]);
    }
    if settings.amd_rq_lane_guard {
        hash_tagged(hash, b"opt", b"amd_rq_lane_guard", &[1]);
    }
    // Recorded only when on, so the keys of other hosts stay as they were.
    if settings.native_f16 {
        hash_tagged(hash, b"opt", b"native_f16", &[1]);
    }
    if settings.host_f32tof16 {
        hash_tagged(hash, b"opt", b"host_f32tof16", &[1]);
    }
    if settings.barycentrics_emulated {
        hash_tagged(hash, b"opt", b"barycentrics_emulated", &[1]);
    }
    if settings.early_depth_recover {
        hash_tagged(hash, b"opt", b"early_depth_recover", &[1]);
    }
    if settings.extra_shader_fixes {
        hash_tagged(hash, b"opt", b"extra_shader_fixes", &[1]);
    }
    if settings.sun_tile_pack {
        hash_tagged(hash, b"opt", b"sun_tile_pack", &[1]);
    }
    if settings.direct_bindings != 0 {
        hash_tagged(hash, b"opt", b"direct_bindings", &[settings.direct_bindings]);
    }
    if let Some(passes) = settings.dxil_opt {
        hash_tagged(hash, b"opt", b"dxil_opt", passes.as_bytes());
    }
    if settings.shader_known_bits {
        hash_tagged(hash, b"opt", b"shader_known_bits", &[1]);
    }
    if settings.shader_fp_clean {
        hash_tagged(hash, b"opt", b"shader_fp_clean", &[1]);
    }
    if settings.shader_fp_class {
        hash_tagged(hash, b"opt", b"shader_fp_class", &[1]);
    }
    if settings.shader_wave_mem_opt {
        hash_tagged(hash, b"opt", b"shader_wave_mem_opt", &[1]);
    }
    if settings.shader_wave_uniform {
        hash_tagged(hash, b"opt", b"shader_wave_uniform", &[1]);
    }
    if settings.shader_plain_branch {
        hash_tagged(hash, b"opt", b"shader_plain_branch", &[1]);
    }
    if let Some(mode) = settings.sampler_sec_bias {
        hash_tagged(hash, b"opt", b"sampler_sec_bias", mode.as_bytes());
    }
    // The layout's answers, not the switches' text: `0`, an empty value, or
    // list words without the dense layout keep the default key.
    if settings.user_data_dense {
        hash_tagged(hash, b"opt", b"user_data_dense", &[1]);
        if settings.user_table_words {
            hash_tagged(hash, b"opt", b"user_table_words", &[1]);
            if settings.user_table_hot {
                hash_tagged(hash, b"opt", b"user_table_hot", &[1]);
            }
        }
    }
    if settings.shift_words {
        hash_tagged(hash, b"opt", b"shift_words", &[1]);
    }
    if settings.nvidia_promoted_zero {
        hash_tagged(hash, b"opt", b"nvidia_promoted_zero", &[1]);
    }
    if settings.quad_mask_zero {
        hash_tagged(hash, b"opt", b"quad_mask_zero", &[1]);
    }
    if settings.deriv_lanes {
        hash_tagged(hash, b"opt", b"deriv_lanes", &[1]);
    }
    if settings.road_sample_grad {
        hash_tagged(hash, b"opt", b"road_sample_grad", &[1]);
    }
    if settings.mesh_fold {
        hash_tagged(hash, b"opt", b"mesh_fold", &[1]);
    }
    if settings.mesh_flat {
        hash_tagged(hash, b"opt", b"mesh_flat", &[1]);
    }

    for (&name, value) in settings.extra_switches {
        hash_tagged(hash, b"switch", name.as_bytes(), value.as_slice());
    }
}

fn settings_digest_from(settings: &SettingsKeyInputs<'_>) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash_bytes(&mut hash, SETTINGS_KEY_DOMAIN);
    hash_settings(&mut hash, settings);
    *hash.finalize().as_bytes()
}

fn build_digest_from(inputs: &BuildKeyInputs<'_>) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash_bytes(&mut hash, BUILD_KEY_DOMAIN);
    hash_bytes(&mut hash, &inputs.sources_digest);
    hash_settings(&mut hash, &inputs.settings);
    *hash.finalize().as_bytes()
}

fn with_current_settings<R>(f: impl FnOnce(&SettingsKeyInputs<'_>) -> R) -> R {
    let loop_limit = xiaohu_shader::emit::loop_limit();
    // So are the view heap's null slot (it differs by host GPU) and the
    // null slot that ends the title's slots there (it follows from the
    // host's own regions, `descriptor/host.rs`): a translation cached
    // with another clamp must not be served.
    crate::descriptor::host::probe_view_limit();
    let extra_switches =
        collect_extra_switches(xiaohu_shader::SWITCHES, |name| std::env::var_os(name));
    let quads = xiaohu_shader::emit::amd_no_live_quads_key();
    let table_atomics_scope = xiaohu_shader::emit::table_atomics_scope_key();
    let dxil_opt = xiaohu_shader::emit::dxil_opt_key();
    // The process's answer, not `user_data_dense()`: that one is off while a
    // console-layout translation runs (`host_shader_console_layout`), and a key
    // first made there would be the default key with dense translations under it.
    let (user_data_dense, user_table_words) = xiaohu_shader::emit::user_data_layout();
    let settings = SettingsKeyInputs {
        loop_limit,
        view_heap_limit: xiaohu_shader::emit::view_heap_limit(),
        view_title_limit: xiaohu_shader::emit::view_title_limit(),
        host_uses_wave32: xiaohu_shader::emit::host_uses_wave32(),
        host_float_bits: xiaohu_shader::emit::host_float_bits(),
        nvidia_user_zero: xiaohu_shader::emit::nvidia_user_zero(),
        hw_rt: xiaohu_shader::emit::hw_rt(),
        hw_rt_lift: normalized_bool("XIAOHU_HW_RT_LIFT", "VICTORY_HW_RT_LIFT", true),
        hwrt_min_t: normalized_bool("XIAOHU_HWRT_MIN_T", "VICTORY_HWRT_MIN_T", true),
        bvh_miss: normalized_bool("XIAOHU_BVH_MISS", "VICTORY_BVH_MISS", true),
        amd_heap_index_split: xiaohu_shader::emit::amd_heap_index_split(),
        amd_heap_first_lane: xiaohu_shader::emit::amd_heap_first_lane(),
        amd_coherent_views: xiaohu_shader::emit::amd_coherent_views(),
        amd_bvh_fences: xiaohu_shader::emit::amd_bvh_fences(),
        amd_wave32_fallback: xiaohu_shader::emit::amd_wave32_fallback(),
        amd_wave32_lane_mask: xiaohu_shader::emit::amd_wave32_lane_mask(),
        amd_loop_exit: xiaohu_shader::emit::amd_loop_exit(),
        amd_join_edges: xiaohu_shader::emit::amd_join_edges(),
        amd_scalar_clamp: xiaohu_shader::emit::amd_scalar_clamp(),
        amd_rq_lane_guard: xiaohu_shader::emit::amd_rq_lane_guard(),
        shader_cfg_simplify: xiaohu_shader::emit::shader_cfg_simplify(),
        shader_float_bitcast_opt: xiaohu_shader::emit::shader_float_bitcast_opt(),
        shader_known_bits: xiaohu_shader::emit::shader_known_bits(),
        shader_fp_clean: xiaohu_shader::emit::shader_fp_clean(),
        shader_fp_class: xiaohu_shader::emit::shader_fp_class(),
        shader_wave_mem_opt: xiaohu_shader::emit::shader_wave_mem_opt(),
        shader_wave_uniform: xiaohu_shader::emit::shader_wave_uniform(),
        shader_plain_branch: xiaohu_shader::emit::shader_plain_branch(),
        defer_pixel_discards: xiaohu_shader::emit::defer_pixel_discards(),
        amd_no_live_quads: quads.as_deref(),
        intel_forms: xiaohu_shader::emit::intel_forms(),
        table_atomics_scope: table_atomics_scope.as_deref(),
        shader_opt: xiaohu_shader::emit::shader_opt(),
        shader_d2: xiaohu_shader::emit::shader_d2(),
        loop_report: xiaohu_shader::emit::loop_report(),
        mesh_edge_flags: xiaohu_shader::emit::mesh_edge_flags(),
        ps_keep_waterfall_enabled: xiaohu_shader::emit::ps_keep_waterfall_enabled(),
        native_f16: xiaohu_shader::emit::native_f16(),
        host_f32tof16: xiaohu_shader::emit::host_f32tof16(),
        barycentrics_emulated: xiaohu_shader::emit::barycentrics_emulated(),
        early_depth_recover: xiaohu_shader::emit::early_depth_recover(),
        extra_shader_fixes: xiaohu_shader::emit::extra_shader_fixes(),
        sun_tile_pack: xiaohu_shader::emit::sun_tile_pack(),
        direct_bindings: xiaohu_shader::emit::startup_direct_bindings().as_u8(),
        dxil_opt: dxil_opt.as_deref(),
        sampler_sec_bias: crate::sampler::sec_bias_mode().cache_key(),
        user_data_dense,
        user_table_words,
        shift_words: xiaohu_shader::emit::shift_words_asked(),
        user_table_hot: xiaohu_shader::emit::user_table_hot(),
        nvidia_promoted_zero: xiaohu_shader::emit::nvidia_promoted_zero(),
        quad_mask_zero: xiaohu_shader::emit::quad_mask_zero(),
        deriv_lanes: xiaohu_shader::emit::deriv_lanes(),
        road_sample_grad: xiaohu_shader::emit::road_sample_grad(),
        mesh_fold: xiaohu_shader::emit::mesh_fold_asked(),
        mesh_flat: xiaohu_shader::emit::mesh_flat_asked(),
        extra_switches: &extra_switches,
    };
    f(&settings)
}

/// Canonical digest of the current effective translation settings (without
/// [`sources_digest`]), shared with [`crate::pipeline::blobs`].
pub(crate) fn settings_digest() -> [u8; 32] {
    with_current_settings(settings_digest_from)
}

/// Whether `value` of the switch `name` asks for what the translator does with
/// the switch unset, so both belong to one manifest profile. Only the switch the
/// launcher always sets is listed: any other set value keeps a profile of its own.
pub fn switch_value_is_default(name: &str, value: &[u8]) -> bool {
    matches!(name, "XIAOHU_NAN_SCRUB" | "VICTORY_NAN_SCRUB") && value == b"1"
}

/// [`settings_digest`] for the manifest's profiles: a switch set to its own
/// default counts as unset. The launcher sets `VICTORY_NAN_SCRUB=1` on every PC,
/// which the keys on disk hash as text; without this no PC would match a list
/// made without the launcher. Those keys stay as they are.
pub(crate) fn profile_settings_digest() -> [u8; 32] {
    with_current_settings(profile_settings_digest_from)
}

fn profile_settings_digest_from(settings: &SettingsKeyInputs<'_>) -> [u8; 32] {
    let mut extra = settings.extra_switches.clone();
    // `XIAOHU_` wins over `VICTORY_`: with any other value in either, both stay.
    if extra
        .iter()
        .filter(|(name, _)| name.ends_with("_NAN_SCRUB"))
        .all(|(name, value)| switch_value_is_default(name, value))
    {
        extra.retain(|name, _| !name.ends_with("_NAN_SCRUB"));
    }
    settings_digest_from(&SettingsKeyInputs {
        extra_switches: &extra,
        ..*settings
    })
}

/// Public crate-internal accessor for the deterministic translator build digest
/// (used by the pipeline warm-skip manifest).
pub(crate) fn build_digest() -> &'static [u8; 32] {
    build()
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`xiaohu_shader::sources`: the rules by hash are not among them, each
/// program's key takes its own, [`cached`]), of the entry format tag,
/// and of the canonicalized effective translation settings.
fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        with_current_settings(|settings| {
            let limit = settings.loop_limit;
            if limit != xiaohu_shader::emit::DEFAULT_LOOP_LIMIT {
                tracing::info!(
                    limit,
                    "XIAOHU_SHADER_LOOP_LIMIT: translated loops stop sooner"
                );
            }
            build_digest_from(&BuildKeyInputs {
                sources_digest: sources_digest(),
                settings: *settings,
            })
        })
    })
}

fn log_amd_translator_guards_once() {
    if xiaohu_shader::emit::amd_scalar_clamp() {
        let (mem_sites, buf_sites) = xiaohu_shader::emit::amd_scalar_clamp_counts();
        if mem_sites + buf_sites > 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::info!(
                    mem_sites,
                    buf_sites,
                    "XIAOHU_AMD_SCALAR_CLAMP=1: clamped translated scalar memory/buffer addresses"
                );
            });
        }
    }
    if xiaohu_shader::emit::amd_rq_lane_guard() {
        let (rq_attrs, lds_fences) = xiaohu_shader::emit::amd_rq_lane_guard_counts();
        if rq_attrs + lds_fences > 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::info!(
                    rq_attrs,
                    lds_fences,
                    "XIAOHU_AMD_RQ_LANE_GUARD=1: guarded RayQuery attribute loads and Wave32 cross-lane LDS sync"
                );
            });
        }
    }
    if xiaohu_shader::emit::user_table_hot() {
        let swaps = xiaohu_shader::emit::user_table_swaps();
        if swaps > 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::info!(swaps, "XIAOHU_USER_TABLE_HOT=1: fixed list words exchanged so far in translation");
            });
        }
    }
    if xiaohu_shader::emit::nvidia_promoted_zero() {
        let sites = xiaohu_shader::emit::nvidia_promoted_zero_count();
        if sites > 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::info!(
                    sites,
                    "XIAOHU_NVIDIA_PROMOTED_ZERO=1: dynamically indexed promoted graphics CBV rows via USER_ZERO"
                );
            });
        }
    }
    if xiaohu_shader::emit::deriv_lanes() {
        let sites = xiaohu_shader::emit::deriv_lanes_count();
        if sites > 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::info!(
                    sites,
                    "XIAOHU_DERIV_LANES=1: kept DXIL screen-space derivatives lane-dependent"
                );
            });
        }
    }
    if xiaohu_shader::emit::road_sample_grad() {
        let rewrites = xiaohu_shader::emit::road_sample_grad_count();
        if rewrites > 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::info!(
                    rewrites,
                    "XIAOHU_ROAD_SAMPLE_GRAD=1: rewrote translated road normal reads to SampleGrad"
                );
            });
        }
    }
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| {
        let res = xiaohu_shader::emit::translate(c).map_err(|e| e.to_string());
        if res.is_ok() {
            log_amd_translator_guards_once();
        }
        res
    };
    // Reflect the live thread-local `hw_rt_lift()` state in the per-call cache id
    // (because `build()` hashes the startup env switch once in a `OnceLock`), so
    // an active replacement translating under `with_hw_rt_lift(false, ...)` never
    // receives or poisons a lifted `HostShader` entry, while default un-overridden
    // keys remain identical to existing cache entries on disk.
    let lean = xiaohu_shader::emit::direct_bindings() != xiaohu_shader::emit::startup_direct_bindings();
    let id = match (xiaohu_shader::emit::hw_rt_lift(), lean) {
        (true, false) => "shader.dxil",
        (false, false) => "shader-unlifted.dxil",
        (true, true) => "shader-lean.dxil",
        (false, true) => "shader-unlifted-lean.dxil",
    };
    translation(container, id, translate)
}

/// The quad mask variant of a pixel program's translation
/// (`xiaohu_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| xiaohu_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    let lean = xiaohu_shader::emit::direct_bindings() != xiaohu_shader::emit::startup_direct_bindings();
    let id = match (xiaohu_shader::emit::hw_rt_lift(), lean) {
        (true, false) => "shader-quad-mask.dxil",
        (false, false) => "shader-quad-mask-unlifted.dxil",
        (true, true) => "shader-quad-mask-lean.dxil",
        (false, true) => "shader-quad-mask-unlifted-lean.dxil",
    };
    translation(container, id, translate)
}

/// The translation of a program whose code is replaced by our own
/// (`crate::shader_replace`), with its user data at the console layout's
/// places (`xiaohu_shader::emit::with_console_layout`), from the cache when
/// there is one: an entry of its own, so the dense translation of the same
/// container is never taken for it. Needed only while a switch makes the two differ
/// (`xiaohu_shader::emit::moves_user_data`); otherwise this is the program's translation.
pub(crate) fn host_shader_console_layout(container: &[u8]) -> Result<HostShader, String> {
    if !xiaohu_shader::emit::moves_user_data() {
        return host_shader(container);
    }
    let translate = |c: &[u8]| {
        xiaohu_shader::emit::with_console_layout(|| xiaohu_shader::emit::translate(c))
            .map_err(|e| e.to_string())
    };
    let lean = xiaohu_shader::emit::direct_bindings() != xiaohu_shader::emit::startup_direct_bindings();
    let id = match (xiaohu_shader::emit::hw_rt_lift(), lean) {
        (true, false) => "shader-console-layout.dxil",
        (false, false) => "shader-console-layout-unlifted.dxil",
        (true, true) => "shader-console-layout-lean.dxil",
        (false, true) => "shader-console-layout-unlifted-lean.dxil",
    };
    translation(container, id, translate)
}

/// The translation of one of the heavy programs with dense user data and list words
/// (`xiaohu_shader::emit::with_list_words`) in a process whose other programs keep the console
/// layout, from the cache when there is one: an entry of its own, so that the settings digest, and
/// with it every other program's entry, stays what it was.
pub(crate) fn host_shader_list_words(container: &[u8]) -> Result<HostShader, String> {
    if xiaohu_shader::emit::user_table_words() {
        return host_shader(container);
    }
    let translate = |c: &[u8]| {
        xiaohu_shader::emit::with_list_words(|| xiaohu_shader::emit::translate(c)).map_err(|e| e.to_string())
    };
    let lean = xiaohu_shader::emit::direct_bindings() != xiaohu_shader::emit::startup_direct_bindings();
    let hot = xiaohu_shader::emit::with_list_words(xiaohu_shader::emit::user_table_hot);
    let id = match (xiaohu_shader::emit::hw_rt_lift(), lean, hot) {
        (true, false, false) => "shader-list-words.dxil",
        (false, false, false) => "shader-list-words-unlifted.dxil",
        (true, true, false) => "shader-list-words-lean.dxil",
        (false, true, false) => "shader-list-words-unlifted-lean.dxil",
        (true, false, true) => "shader-list-words-hot.dxil",
        (false, false, true) => "shader-list-words-unlifted-hot.dxil",
        (true, true, true) => "shader-list-words-lean-hot.dxil",
        (false, true, true) => "shader-list-words-unlifted-lean-hot.dxil",
    };
    translation(container, id, translate)
}

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    match CACHE.get() {
        Some(cache) => cached_by(
            cache,
            id,
            build(),
            xiaohu_shader::emit::host_uses_wave32(),
            xiaohu_shader::emit::differs_by_diagnostics(container),
            &|| xiaohu_shader::emit::rules_for(container),
            container,
            translate,
        ),
        None => translate(container),
    }
}

/// Converter version for shader cache entries (v2 distinguishes 32-lane hosts).
const SHADER_CACHE_VERSION: u32 = 2;
/// Converter version for output-digest shader cache entries (`XIAOHU_SHADER_DIGEST_KEEP=1`).
const SHADER_DIGEST_CACHE_VERSION: u32 = 3;
/// Domain tag for pure output-content-addressed v3 keys (excludes `rules_for`
/// source hashes and profile settings so edits to `scoped_sources()` or
/// unrelated switches keep every byte-identical `VSH1` warm on disk).
const SHADER_DIGEST_KEY_DOMAIN: &[u8] = b"xiaohu-shader-digest-v2";

/// Sidecar recording recent `sources_digest()` hashes under `<cache>/shaders/`
/// (written only when `XIAOHU_SHADER_DIGEST_KEEP=1`) so v2 entries from prior
/// builds can be verified and promoted into v3 in O(1) without directory scans.
const RECENT_SOURCES_FILE: &str = "recent-sources.bin";
const RECENT_SOURCES_MAGIC: &[u8; 8] = b"XHUSRC1\0";
const MAX_RECENT_SOURCES: usize = 8;
const MAX_PREV_BUILDS: usize = 4;
/// Older releases whose files are removed when an entry is promoted
/// ([`dead_builds_for_manifest`]).
const MAX_DEAD_BUILDS: usize = 8;

fn read_recent_sources(root: &Path) -> Vec<[u8; 32]> {
    let Ok(bytes) = std::fs::read(root.join(RECENT_SOURCES_FILE)) else {
        return Vec::new();
    };
    if bytes.len() < RECENT_SOURCES_MAGIC.len() || &bytes[..8] != RECENT_SOURCES_MAGIC {
        return Vec::new();
    }
    let mut out = Vec::new();
    for chunk in bytes[8..].chunks_exact(32).take(MAX_RECENT_SOURCES) {
        let mut d = [0u8; 32];
        d.copy_from_slice(chunk);
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

fn record_recent_source(root: &Path, current: [u8; 32]) {
    let mut list = read_recent_sources(root);
    if list.first() == Some(&current) {
        return;
    }
    list.retain(|d| *d != current);
    list.insert(0, current);
    list.truncate(MAX_RECENT_SOURCES);
    let mut buf = Vec::with_capacity(RECENT_SOURCES_MAGIC.len() + list.len() * 32);
    buf.extend_from_slice(RECENT_SOURCES_MAGIC);
    for d in &list {
        buf.extend_from_slice(d);
    }
    if !crate::cache_space::allow_write(root, buf.len() as u64) {
        return;
    }
    let path = root.join(RECENT_SOURCES_FILE);
    let tmp = root.join(format!("{RECENT_SOURCES_FILE}.tmp-{}", std::process::id()));
    if std::fs::write(&tmp, &buf).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn parse_env_prev_sources() -> Vec<[u8; 32]> {
    let raw = std::env::var("XIAOHU_SHADER_PREV_SOURCES")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("VICTORY_SHADER_PREV_SOURCES")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    let Some(raw) = raw else {
        return Vec::new();
    };
    raw.split([',', ';', ' ', '\t', '\r', '\n'])
        .filter(|tok| !tok.is_empty())
        .filter_map(|tok| digest_manifest::parse_hex32(tok).ok())
        .collect()
}

fn collect_prev_builds(
    manifest_prev: &[[u8; 32]],
    env_prev: &[[u8; 32]],
    recent_prev: &[[u8; 32]],
    current_sources: &[u8; 32],
    settings: &SettingsKeyInputs<'_>,
) -> Vec<[u8; 32]> {
    let mut unique_sources: Vec<[u8; 32]> = Vec::new();
    for &src in manifest_prev
        .iter()
        .chain(env_prev.iter())
        .chain(recent_prev.iter())
    {
        if &src == current_sources || unique_sources.contains(&src) {
            continue;
        }
        unique_sources.push(src);
        if unique_sources.len() >= MAX_PREV_BUILDS {
            break;
        }
    }
    unique_sources
        .into_iter()
        .map(|src| {
            build_digest_from(&BuildKeyInputs {
                sources_digest: src,
                settings: *settings,
            })
        })
        .collect()
}

fn prev_builds_for_manifest(
    cache: &Cache,
    active: Option<&digest_manifest::ActiveDigestProfile>,
) -> &'static [[u8; 32]] {
    let Some(active) = active else {
        return &[];
    };
    static PREV_BUILDS: OnceLock<Vec<[u8; 32]>> = OnceLock::new();
    PREV_BUILDS
        .get_or_init(|| {
            let env_prev = parse_env_prev_sources();
            let recent_prev = read_recent_sources(cache.root());
            let current_sources = sources_digest();
            with_current_settings(|settings| {
                collect_prev_builds(
                    &active.prev_sources,
                    &env_prev,
                    &recent_prev,
                    &current_sources,
                    settings,
                )
            })
        })
        .as_slice()
}

/// The builds whose files a promoted entry replaces (`XIAOHU_SHADER_OLD_CLEAN`):
/// only older releases the manifest itself names. Builds this PC merely ran
/// (`recent-sources.bin`) or a variable names are not among them: they may be
/// another version still in use beside this one.
fn dead_builds_for_manifest(
    active: Option<&digest_manifest::ActiveDigestProfile>,
) -> &'static [[u8; 32]] {
    let Some(active) = active else {
        return &[];
    };
    if !crate::perf_flags::shader_old_clean() || PRELOAD_READ_ONLY.load(Ordering::Relaxed) {
        return &[];
    }
    static DEAD: OnceLock<Vec<[u8; 32]>> = OnceLock::new();
    DEAD.get_or_init(|| {
        let current = sources_digest();
        with_current_settings(|settings| {
            active
                .prev_sources
                .iter()
                .filter(|src| **src != current)
                .take(MAX_DEAD_BUILDS)
                .map(|&src| {
                    build_digest_from(&BuildKeyInputs {
                        sources_digest: src,
                        settings: *settings,
                    })
                })
                .collect()
        })
    })
}

fn digest_cache_key(id: &'static str, expected_digest: &[u8; 16]) -> CacheKey {
    CacheKey::from_parts(
        id,
        SHADER_DIGEST_CACHE_VERSION,
        &[
            SHADER_DIGEST_KEY_DOMAIN,
            SHADER_CACHE_FORMAT_TAG,
            &expected_digest[..],
        ],
    )
}

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`xiaohu_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`xiaohu_shader::emit::rules_for`). Asked only where a
/// key made from the sources is needed: it unpacks and scans the program, which
/// an entry kept by its output does without.
#[allow(clippy::too_many_arguments)]
fn cached_by(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &dyn Fn() -> [u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let active = digest_manifest::active_profile();
    let prev_builds = prev_builds_for_manifest(cache, active);
    let dead_builds = dead_builds_for_manifest(active);
    cached_replacing(
        cache,
        id,
        build,
        wave32,
        diagnostics,
        rules,
        container,
        active,
        prev_builds,
        dead_builds,
        |(hash, len)| {
            !PRELOAD_READ_ONLY.load(Ordering::Relaxed) && digest_manifest::claim_canary_spot_check(&hash, len)
        },
        digest_manifest::trip_canary,
        translate,
    )
}

/// [`cached_by`] with the rules' digest at hand.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    cached_by(cache, id, build, wave32, diagnostics, &|| *rules, container, translate)
}

/// [`cached_replacing`] that leaves every older file where it is.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn cached_with_manifest(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    active: Option<&digest_manifest::ActiveDigestProfile>,
    prev_builds: &[[u8; 32]],
    should_spot_check: impl FnMut(([u8; 32], usize)) -> bool,
    on_canary_mismatch: impl FnOnce(&[u8; 32], &[u8; 16], &[u8; 16]),
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    cached_replacing(
        cache,
        id,
        build,
        wave32,
        diagnostics,
        &|| *rules,
        container,
        active,
        prev_builds,
        &[],
        should_spot_check,
        on_canary_mismatch,
        translate,
    )
}

/// `dead_builds`: builds whose entry for this container goes once the
/// container's output-keyed entry is on disk. `should_spot_check` is given the
/// container's hash and length.
#[allow(clippy::too_many_arguments)]
fn cached_replacing(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &dyn Fn() -> [u8; 32],
    container: &[u8],
    active: Option<&digest_manifest::ActiveDigestProfile>,
    prev_builds: &[[u8; 32]],
    dead_builds: &[[u8; 32]],
    mut should_spot_check: impl FnMut(([u8; 32], usize)) -> bool,
    on_canary_mismatch: impl FnOnce(&[u8; 32], &[u8; 16], &[u8; 16]),
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let wave_b = [u8::from(wave32)];
    let diag_b = [u8::from(diagnostics)];
    let digest_lookup = if let Some(active) = active {
        if let Some(variant) = digest_manifest::DigestVariant::from_cache_id(id) {
            let container_hash = *blake3::hash(container).as_bytes();
            match active.profile.lookup(&container_hash, variant) {
                Some(expected) => Some((container_hash, expected)),
                None => {
                    digest_manifest::note_digest_fallback();
                    None
                }
            }
        } else {
            digest_manifest::note_digest_fallback();
            None
        }
    } else {
        None
    };

    let rules_once = std::cell::OnceCell::new();
    let source_key_for = |build_id: &[u8; 32]| {
        let rules: &[u8; 32] = rules_once.get_or_init(rules);
        CacheKey::from_parts(
            id,
            SHADER_CACHE_VERSION,
            &[&build_id[..], &wave_b, &diag_b, &rules[..], container],
        )
    };
    let source_key = || source_key_for(build);
    let key = {
        let _zone = xiaohu_tracy::zone!("shader cache: key");
        match digest_lookup {
            Some((_, expected)) => digest_cache_key(id, &expected),
            None => source_key(),
        }
    };
    let verify_digest = |bytes: &[u8]| -> bool {
        match digest_lookup {
            Some((_, expected)) => digest_manifest::output_digest_of(bytes) == expected,
            None => true,
        }
    };
    // Single-syscall hit path: read directly without a redundant `is_file()` stat.
    let gen_before = cache.write_generation(&key);
    let first = {
        let _zone = xiaohu_tracy::zone!("shader cache: read");
        cache.read_bytes_checked(&key)
    };
    let first_unusable = match first {
        ReadResult::Hit(bytes) => {
            if verify_digest(&bytes) {
                if let Some(shader) = decode(&bytes) {
                    if let Some((container_hash, expected)) = digest_lookup
                        && should_spot_check((container_hash, container.len()))
                    {
                        let fresh = match translate(container) {
                            Ok(fresh) => fresh,
                            Err(e) => {
                                // The list says this program translates: refused as any other difference.
                                on_canary_mismatch(&container_hash, &expected, &[0; 16]);
                                return Err(e);
                            }
                        };
                        let fresh_bytes = encode(&fresh);
                        let actual = digest_manifest::output_digest_of(&fresh_bytes);
                        if actual == expected {
                            digest_manifest::note_canary_verified();
                            HITS.fetch_add(1, Ordering::Relaxed);
                            digest_manifest::note_digest_hit();
                            return Ok(fresh);
                        }
                        on_canary_mismatch(&container_hash, &expected, &actual);
                        if !PRELOAD_READ_ONLY.load(Ordering::Relaxed) {
                            enqueue_write(cache, source_key(), fresh_bytes, true);
                        }
                        MISSES.fetch_add(1, Ordering::Relaxed);
                        return Ok(fresh);
                    }
                    HITS.fetch_add(1, Ordering::Relaxed);
                    if digest_lookup.is_some() {
                        digest_manifest::note_digest_hit();
                    }
                    tracing::trace!(key = %key.to_hex(), "shader cache: from the cache");
                    return Ok(shader);
                }
                tracing::debug!(key = %key.to_hex(), "shader cache: entry unreadable, translated again");
            } else {
                digest_manifest::note_digest_corrupt_rejected();
                tracing::debug!(
                    key = %key.to_hex(),
                    "shader cache: output-digest entry failed self-verification, translating again"
                );
            }
            if !PRELOAD_READ_ONLY.load(Ordering::Relaxed) {
                cache.remove(&key);
            }
            Some(true)
        }
        ReadResult::Corrupt => Some(false),
        ReadResult::Missing => None,
    };
    if PRELOAD_READ_ONLY.load(Ordering::Relaxed) {
        if let Some((_, expected)) = digest_lookup {
            for prev_build in prev_builds {
                let v2_key = source_key_for(prev_build);
                if let ReadResult::Hit(bytes) = cache.read_bytes_checked(&v2_key)
                    && digest_manifest::output_digest_of(&bytes) == expected
                    && let Some(shader) = decode(&bytes)
                {
                    HITS.fetch_add(1, Ordering::Relaxed);
                    digest_manifest::note_digest_hit();
                    digest_manifest::note_digest_promoted_v2();
                    return Ok(shader);
                }
            }
        }
        return translate(container);
    }
    // Miss path: coalesce concurrent misses for the same shader cache path so
    // only one thread translates and enqueues the background write; waiters
    // decode the shared encoded bytes directly without blocking on NTFS writes.
    let path = cache.path_for(&key);
    let flight = ShaderFlight::new(&path);
    let mut slot = flight.slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(bytes) = slot.as_deref()
        && verify_digest(bytes)
        && let Some(shader) = decode(bytes)
    {
        HITS.fetch_add(1, Ordering::Relaxed);
        if digest_lookup.is_some() {
            digest_manifest::note_digest_hit();
        }
        tracing::trace!(key = %key.to_hex(), "shader cache: coalesced miss");
        return Ok(shader);
    }
    let gen_after = cache.write_generation(&key);
    let replace = if gen_before == gen_after {
        match first_unusable {
            Some(true) => true,
            Some(false) => {
                cache.note_corrupt_read(&key);
                true
            }
            None => false,
        }
    } else {
        match cache.read_bytes_checked(&key) {
            ReadResult::Hit(bytes) => {
                if verify_digest(&bytes)
                    && let Some(shader) = decode(&bytes)
                {
                    *slot = Some(bytes);
                    HITS.fetch_add(1, Ordering::Relaxed);
                    if digest_lookup.is_some() {
                        digest_manifest::note_digest_hit();
                    }
                    tracing::trace!(key = %key.to_hex(), "shader cache: from the cache");
                    return Ok(shader);
                }
                if !verify_digest(&bytes) {
                    digest_manifest::note_digest_corrupt_rejected();
                }
                true
            }
            ReadResult::Corrupt => {
                cache.note_corrupt_read(&key);
                true
            }
            ReadResult::Missing => false,
        }
    };
    // O(1) verified `v2 -> v3` promotion bridge: when a player upgrades from a
    // prior release whose `v2` entry is already on disk, probe up to
    // `MAX_PREV_BUILDS` exact `v2` keys and promote ONLY if `blake3(vsh1)[..16]`
    // matches the manifest's `expected` digest bit-for-bit.
    let old_keys = || dead_builds.iter().map(&source_key_for).collect::<Vec<_>>();
    let mut has_old_entry = false;
    if let Some((container_hash, expected)) = digest_lookup {
        for prev_build in prev_builds {
            let v2_key = source_key_for(prev_build);
            let read = cache.read_bytes_checked(&v2_key);
            has_old_entry |= !matches!(read, ReadResult::Missing);
            if let ReadResult::Hit(bytes) = read
                && digest_manifest::output_digest_of(&bytes) == expected
                && let Some(shader) = decode(&bytes)
            {
                if should_spot_check((container_hash, container.len())) {
                    let fresh = match translate(container) {
                        Ok(fresh) => fresh,
                        Err(e) => {
                            on_canary_mismatch(&container_hash, &expected, &[0; 16]);
                            return Err(e);
                        }
                    };
                    let fresh_bytes = encode(&fresh);
                    let actual = digest_manifest::output_digest_of(&fresh_bytes);
                    if actual != expected {
                        on_canary_mismatch(&container_hash, &expected, &actual);
                        enqueue_write(cache, source_key(), fresh_bytes, true);
                        MISSES.fetch_add(1, Ordering::Relaxed);
                        return Ok(fresh);
                    }
                    digest_manifest::note_canary_verified();
                }
                *slot = Some(bytes.clone());
                enqueue_write_over(cache, key, bytes, replace, old_keys());
                HITS.fetch_add(1, Ordering::Relaxed);
                digest_manifest::note_digest_hit();
                digest_manifest::note_digest_promoted_v2();
                tracing::trace!(
                    from = %v2_key.to_hex(),
                    to = %key.to_hex(),
                    "shader cache: promoted verified v2 entry to output-digest v3 key"
                );
                return Ok(shader);
            }
        }
    }
    let shader = translate(container)?;
    let encoded = {
        let _zone = xiaohu_tracy::zone!("shader cache: encode");
        encode(&shader)
    };
    let mut old = Vec::new();
    let (write_key, write_replace) = match digest_lookup {
        Some((container_hash, expected)) => {
            let actual = digest_manifest::output_digest_of(&encoded);
            if actual == expected {
                digest_manifest::note_digest_miss();
                if has_old_entry {
                    old = old_keys();
                }
                (key, replace)
            } else {
                on_canary_mismatch(&container_hash, &expected, &actual);
                (source_key(), true)
            }
        }
        None => (key, replace),
    };
    *slot = Some(encoded.clone());
    enqueue_write_over(cache, write_key, encoded, write_replace, old);
    MISSES.fetch_add(1, Ordering::Relaxed);
    tracing::trace!(key = %write_key.to_hex(), "shader cache: translated and cached");
    Ok(shader)
}

type ShaderFlightMap = HashMap<PathBuf, Arc<Mutex<Option<Vec<u8>>>>>;

fn shader_flights() -> &'static Mutex<ShaderFlightMap> {
    static FLIGHTS: OnceLock<Mutex<ShaderFlightMap>> = OnceLock::new();
    FLIGHTS.get_or_init(Mutex::default)
}

struct ShaderFlight<'a> {
    path: &'a Path,
    slot: Option<Arc<Mutex<Option<Vec<u8>>>>>,
}

impl<'a> ShaderFlight<'a> {
    fn new(path: &'a Path) -> Self {
        let mut active = shader_flights().lock().unwrap_or_else(|e| e.into_inner());
        let slot = match active.get(path) {
            Some(slot) => Arc::clone(slot),
            None => Arc::clone(active.entry(path.to_path_buf()).or_default()),
        };
        Self {
            path,
            slot: Some(slot),
        }
    }

    fn slot(&self) -> &Mutex<Option<Vec<u8>>> {
        self.slot.as_deref().expect("live shader flight")
    }
}

impl Drop for ShaderFlight<'_> {
    fn drop(&mut self) {
        let mut active = shader_flights().lock().unwrap_or_else(|e| e.into_inner());
        drop(self.slot.take());
        if active
            .get(self.path)
            .is_some_and(|slot| Arc::strong_count(slot) == 1)
        {
            active.remove(self.path);
        }
    }
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        64 + s.dxil.len()
            + s.user_data.len() * 16
            + s.samplers.len() * 16
            + s.static_samplers.len() * 40,
    );
    out.extend_from_slice(MAGIC);
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    word(&mut out, u32::from(s.packed_shifts));
    word(&mut out, s.promoted_cbvs.len() as u32);
    for cbv in &s.promoted_cbvs {
        word(&mut out, u32::from(cbv.reg));
        word(&mut out, u32::from(cbv.table_slot));
        word(&mut out, cbv.table_dword);
    }
    word(&mut out, s.promoted_srvs.len() as u32);
    for srv in &s.promoted_srvs {
        word(&mut out, u32::from(srv.reg));
        word(&mut out, u32::from(srv.table_slot));
        word(&mut out, srv.table_dword);
        word(&mut out, u32::from(srv.dxil_kind));
        word(&mut out, u32::from(srv.elem_type));
        word(&mut out, u32::from(srv.shift_slot));
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let packed_shifts = match r.word()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let n = r.word()? as usize;
    let mut promoted_cbvs = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        promoted_cbvs.push(PromotedCbv {
            reg: u8::try_from(r.word()?).ok()?,
            table_slot: u8::try_from(r.word()?).ok()?,
            table_dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut promoted_srvs = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        promoted_srvs.push(PromotedSrv {
            reg: u8::try_from(r.word()?).ok()?,
            table_slot: u8::try_from(r.word()?).ok()?,
            table_dword: r.word()?,
            dxil_kind: u8::try_from(r.word()?).ok()?,
            elem_type: u8::try_from(r.word()?).ok()?,
            shift_slot: u8::try_from(r.word()?).ok()?,
        });
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
        packed_shifts,
        promoted_cbvs,
        promoted_srvs,
    })
}
#[cfg(test)]
pub(crate) mod tests;
